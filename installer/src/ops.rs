//! 安装 / 卸载的实际操作：复制程序、生成快捷方式、写注册表、清理环境。

use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_SET_VALUE};

use windows::Win32::Storage::FileSystem::{MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, IPersistFile,
};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::FindWindowW;
use windows::core::{Interface, PCWSTR, w};

/// 安装器显示与卸载注册表写入的版本：来自根目录 VERSION 文件（build.rs 注入）
pub const VERSION: &str = env!("CORRAL_VERSION");
pub const APP_NAME: &str = "Corral";
pub const DISPLAY_NAME: &str = "Corral";

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Corral";

/// 内嵌的 Corral 主程序（由 package.ps1 先构建并放到 installer/payload/corral.exe）
static CORRAL_EXE: &[u8] = include_bytes!("../payload/corral.exe");
/// 内嵌的 Explorer 绘制钩子（与主程序同目录部署；缺少它图标会退回慢半拍的 region 裁剪）
static CORRAL_DOCK_DLL: &[u8] = include_bytes!("../payload/corral_dock.dll");
/// 内嵌的 Explorer 启动引导库（Shell Service Object：Explorer 启动时预装绘制钩子并拉起主程序）
static CORRAL_SSO_DLL: &[u8] = include_bytes!("../payload/corral_sso.dll");
/// 内嵌的桌面右键菜单扩展（稀疏 MSIX 包的 COM 服务器 DLL，与主程序同目录）
static CORRAL_DESKTOP_MENU_DLL: &[u8] = include_bytes!("../payload/corral_desktop_menu.dll");
/// 内嵌的桌面右键菜单稀疏 MSIX 包（注册时外部位置指向安装目录）
static CORRAL_DESKTOP_MENU_MSIX: &[u8] = include_bytes!("../payload/corral_desktopmenu.msix");
/// 内嵌的代码签名公钥证书（MSIX 部署要求根证书在机器级受信存储里）
static CORRAL_CODESIGN_CER: &[u8] = include_bytes!("../payload/corral-codesign.cer");

const DESKTOP_MENU_PACKAGE: &str = "Corral.DesktopMenu";
const DESKTOP_MENU_DLL_NAME: &str = "corral_desktop_menu.dll";
const DESKTOP_MENU_MSIX_NAME: &str = "corral_desktopmenu.msix";
/// 打包时生成的自签名代码签名证书主题（package.ps1 里同名）
const CERT_SUBJECT: &str = "CN=Corral Code Signing";
/// 与 dock 的 `WM_CORRAL_UNLOAD` 一致：请 explorer 里的绘制钩子 DLL 自我卸载并释放文件
const WM_CORRAL_UNLOAD: u32 = 0x8000 + 0x0D;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Install,
    Uninstall,
}

#[derive(Clone)]
pub struct InstallOpts {
    pub dir: PathBuf,
    pub desktop: bool,
    pub autostart: bool,
    pub run: bool,
}

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().chain(std::iter::once(0)).collect()
}

pub(crate) fn wide_str(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn window_exists(class: &str) -> bool {
    let w = wide_str(class);
    unsafe { FindWindowW(PCWSTR(w.as_ptr()), PCWSTR::null()).is_ok() }
}

/// 未指定安装目录时的默认位置：%LOCALAPPDATA%\Programs\Corral（当前用户安装，无需管理员权限）
pub fn default_install_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("Programs").join(APP_NAME)
}

pub fn current_install_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(default_install_dir)
}

/// 运行数据目录：安装目录下的 `data`（配置 / 日志 / 注入缓存 / 更新下载），
/// 跟着安装盘走；主程序 `paths` 模块按同一约定解析
pub fn data_dir_for(install_dir: &Path) -> PathBuf {
    install_dir.join("data")
}

/// 升级时沿用已安装位置（卸载注册表里的 InstallLocation）；全新安装返回 None 用默认位置。
/// 一键更新 / 静默安装不传 --dir 时靠这个装回原目录，而不是强行装到默认路径。
pub fn existing_install_dir() -> Option<PathBuf> {
    let hk = RegKey::predef(HKEY_CURRENT_USER);
    let key = hk.open_subkey(UNINSTALL_KEY).ok()?;
    let loc: String = key.get_value("InstallLocation").ok()?;
    let loc = loc.trim();
    (!loc.is_empty()).then(|| PathBuf::from(loc))
}

fn expand_env(input: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '%' {
            if let Some(end) = chars[i + 1..].iter().position(|&c| c == '%') {
                let name: String = chars[i + 1..i + 1 + end].iter().collect();
                if !name.is_empty() {
                    if let Ok(v) = std::env::var(&name) {
                        out.push_str(&v);
                        i += end + 2;
                        continue;
                    }
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// 读取用户 Shell 文件夹（支持 OneDrive 重定向），失败时退回默认路径
fn shell_folder(value_name: &str, fallback: PathBuf) -> PathBuf {
    let hk = RegKey::predef(HKEY_CURRENT_USER);
    if let Ok(key) = hk.open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders") {
        if let Ok(raw) = key.get_value::<String, _>(value_name) {
            let expanded = expand_env(raw.trim());
            if !expanded.is_empty() {
                return PathBuf::from(expanded);
            }
        }
    }
    fallback
}

fn desktop_dir() -> PathBuf {
    let fallback = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Desktop");
    shell_folder("Desktop", fallback)
}

fn start_menu_programs() -> PathBuf {
    let fallback = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(r"Microsoft\Windows\Start Menu\Programs");
    shell_folder("Programs", fallback)
}

fn create_shortcut(lnk: &Path, target: &Path, args: &str, desc: &str) -> Result<(), String> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("创建快捷方式对象失败: {e}"))?;
        let t = wide(target.as_os_str());
        link.SetPath(PCWSTR(t.as_ptr()))
            .map_err(|e| format!("设置快捷方式目标失败: {e}"))?;
        if !args.is_empty() {
            let a = wide_str(args);
            let _ = link.SetArguments(PCWSTR(a.as_ptr()));
        }
        let d = wide_str(desc);
        let _ = link.SetDescription(PCWSTR(d.as_ptr()));
        if let Some(parent) = target.parent() {
            let w = wide(parent.as_os_str());
            let _ = link.SetWorkingDirectory(PCWSTR(w.as_ptr()));
        }
        if let Some(parent) = lnk.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建快捷方式目录失败: {e}"))?;
        }
        let pf: IPersistFile = link.cast().map_err(|e| format!("获取 IPersistFile 失败: {e}"))?;
        let l = wide(lnk.as_os_str());
        pf.Save(PCWSTR(l.as_ptr()), true)
            .map_err(|e| format!("写入快捷方式失败 ({}): {e}", lnk.display()))?;
    }
    Ok(())
}

/// 快捷方式左下角小箭头由 HKLM\SOFTWARE\Classes 下这三类文件类型的 `IsShortcut` 值触发。
/// 删掉后资源管理器不再给 .lnk / .pif / .url 叠快捷方式箭头，且重启后依然生效。
/// 卸载时有意不恢复（卸载后也不要箭头）；覆盖更新时值已删掉直接跳过，不再弹 UAC。
const SHORTCUT_ARROW_KEYS: [&str; 3] = [
    r"SOFTWARE\Classes\lnkfile",
    r"SOFTWARE\Classes\piffile",
    r"SOFTWARE\Classes\InternetShortcut",
];

fn shortcut_arrow_values_present() -> bool {
    let hk = RegKey::predef(HKEY_LOCAL_MACHINE);
    SHORTCUT_ARROW_KEYS.iter().any(|sub| {
        hk.open_subkey(sub)
            .ok()
            .is_some_and(|key| key.get_raw_value("IsShortcut").is_ok())
    })
}

fn try_remove_arrow_values() -> bool {
    let hk = RegKey::predef(HKEY_LOCAL_MACHINE);
    for sub in SHORTCUT_ARROW_KEYS {
        if let Ok(key) = hk.open_subkey_with_flags(sub, KEY_SET_VALUE) {
            let _ = key.delete_value("IsShortcut");
        }
    }
    !shortcut_arrow_values_present()
}

fn refresh_shell_icons() {
    use windows::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
    unsafe {
        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
    }
}

fn elevate_hide_shortcut_arrows() -> Result<(), String> {
    let mut ps = String::from("$ErrorActionPreference='SilentlyContinue'\n");
    for sub in SHORTCUT_ARROW_KEYS {
        ps.push_str(&format!(
            "Remove-ItemProperty -LiteralPath 'Registry::HKEY_LOCAL_MACHINE\\{sub}' -Name 'IsShortcut' -ErrorAction SilentlyContinue\n"
        ));
    }
    let ps1 = write_setup_temp("hide-shortcut-arrows.ps1", ps.as_bytes())
        .ok_or_else(|| "无法写入临时脚本".to_string())?;
    let ps1_s = ps1.display().to_string();
    let elevate = format!(
        "$p = Start-Process -FilePath 'powershell.exe' -Verb RunAs -Wait -PassThru -WindowStyle Hidden -ArgumentList \
         '-NoProfile','-ExecutionPolicy','Bypass','-File',{}; exit $p.ExitCode",
        ps_quote(&ps1_s),
    );
    powershell(&elevate)?;
    if shortcut_arrow_values_present() {
        Err("隐藏快捷方式箭头未完成（可能取消了管理员授权）".to_string())
    } else {
        Ok(())
    }
}

/// 系统级永久隐藏快捷方式左下角小箭头（安装 / 覆盖更新都保证生效；卸载不恢复）。
/// 普通权限可直接写 HKLM 时立即生效；否则弹一次 UAC，值删掉后后续更新不再弹。
fn hide_shortcut_arrows() -> Result<(), String> {
    if !shortcut_arrow_values_present() {
        return Ok(());
    }
    if !try_remove_arrow_values() {
        elevate_hide_shortcut_arrows()?;
    }
    refresh_shell_icons();
    Ok(())
}

fn register_uninstall(dir: &Path) -> Result<(), String> {
    let hk = RegKey::predef(HKEY_CURRENT_USER);
    let _ = hk.delete_subkey_all(UNINSTALL_KEY);
    let (key, _) = hk
        .create_subkey(UNINSTALL_KEY)
        .map_err(|e| format!("写入卸载注册表失败: {e}"))?;
    let exe = dir.join("corral.exe");
    let uninst = dir.join("uninstall.exe");
    let icon = exe.display().to_string();
    let uninstall_cmd = format!("\"{}\" --uninstall", uninst.display());
    let quiet_cmd = format!("\"{}\" --uninstall --silent", uninst.display());
    key.set_value("DisplayName", &DISPLAY_NAME).map_err(|e| e.to_string())?;
    key.set_value("DisplayVersion", &VERSION).map_err(|e| e.to_string())?;
    key.set_value("Publisher", &"Corral").map_err(|e| e.to_string())?;
    key.set_value("InstallLocation", &dir.display().to_string()).map_err(|e| e.to_string())?;
    key.set_value("DisplayIcon", &icon).map_err(|e| e.to_string())?;
    key.set_value("UninstallString", &uninstall_cmd).map_err(|e| e.to_string())?;
    key.set_value("QuietUninstallString", &quiet_cmd).map_err(|e| e.to_string())?;
    key.set_value("NoModify", &1u32).map_err(|e| e.to_string())?;
    key.set_value("NoRepair", &1u32).map_err(|e| e.to_string())?;
    let kb = (((CORRAL_EXE.len() + CORRAL_DOCK_DLL.len() + CORRAL_SSO_DLL.len()) as u64) / 1024).max(1) as u32;
    let _ = key.set_value("EstimatedSize", &kb);
    Ok(())
}

fn set_autostart(exe: &Path, cfg: &Path, on: bool) -> Result<(), String> {
    if on {
        corral_autostart::enable(exe, cfg).map_err(|e| format!("写入开机自启失败: {e}"))
    } else {
        corral_autostart::disable().map_err(|e| format!("关闭开机自启失败: {e}"))
    }
}

fn powershell(script: &str) -> Result<(), String> {
    let status = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_err(|e| format!("无法启动 PowerShell: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("PowerShell 返回错误码 {:?}", status.code()))
    }
}

/// 执行脚本并返回退出码（用于「证书还在不在」这类用 exit code 传递结果的检测脚本）
fn powershell_code(script: &str) -> Result<i32, String> {
    let status = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_err(|e| format!("无法启动 PowerShell: {e}"))?;
    Ok(status.code().unwrap_or(-1))
}

/// 单引号包裹路径（PowerShell 字符串字面量里单引号写两遍转义）
fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// 普通权限注册（证书已受信时直接成功）：先移除旧包再注册，保证升级 / 改安装目录后外部位置正确
fn try_register_desktop_menu(dir: &Path) -> Result<(), String> {
    let msix = dir.join(DESKTOP_MENU_MSIX_NAME);
    let script = format!(
        "$ErrorActionPreference='Stop'; Get-AppxPackage -Name {} -ErrorAction SilentlyContinue | Remove-AppxPackage -ErrorAction SilentlyContinue; Add-AppxPackage -Path {} -ExternalLocation {}",
        ps_quote(DESKTOP_MENU_PACKAGE),
        ps_quote(&msix.display().to_string()),
        ps_quote(&dir.display().to_string()),
    );
    powershell(&script)
}

fn write_setup_temp(name: &str, bytes: &[u8]) -> Option<PathBuf> {
    let dir = std::env::temp_dir().join("corral-setup");
    fs::create_dir_all(&dir).ok()?;
    let p = dir.join(name);
    fs::write(&p, bytes).ok()?;
    Some(p)
}

/// 首次安装回退：自签名证书还没进机器级受信存储时，弹一次 UAC 导入证书并注册稀疏包
/// （Add-AppxPackage 只认 LocalMachine\Root / TrustedPeople 里的根证书）。之后升级不再需要提权。
fn elevate_register_desktop_menu(dir: &Path) -> Result<(), String> {
    let cer_s = write_setup_temp("corral-codesign.cer", CORRAL_CODESIGN_CER)
        .ok_or_else(|| "无法写入临时证书文件".to_string())?
        .display()
        .to_string();
    let msix_s = dir.join(DESKTOP_MENU_MSIX_NAME).display().to_string();
    let dir_s = dir.display().to_string();
    let script = format!(
        "$ErrorActionPreference='Stop'\nImport-Certificate -FilePath {cer} -CertStoreLocation 'Cert:\\LocalMachine\\Root' | Out-Null\nImport-Certificate -FilePath {cer} -CertStoreLocation 'Cert:\\LocalMachine\\TrustedPeople' | Out-Null\nGet-AppxPackage -Name {pkg} -ErrorAction SilentlyContinue | Remove-AppxPackage -ErrorAction SilentlyContinue\nAdd-AppxPackage -Path {msix} -ExternalLocation {dir}",
        cer = ps_quote(&cer_s),
        pkg = ps_quote(DESKTOP_MENU_PACKAGE),
        msix = ps_quote(&msix_s),
        dir = ps_quote(&dir_s),
    );
    let ps1 = write_setup_temp("register-desktop-menu.ps1", script.as_bytes())
        .ok_or_else(|| "无法写入临时注册脚本".to_string())?
        .display()
        .to_string();
    let elevate = format!(
        "$p = Start-Process -FilePath 'powershell.exe' -Verb RunAs -Wait -PassThru -WindowStyle Hidden -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File',{}; exit $p.ExitCode",
        ps_quote(&ps1),
    );
    powershell(&elevate)?;
    let check = format!(
        "if (Get-AppxPackage -Name {}) {{ exit 0 }} else {{ exit 1 }}",
        ps_quote(DESKTOP_MENU_PACKAGE)
    );
    powershell(&check).map_err(|_| "桌面右键菜单注册未完成（可能取消了管理员授权）".to_string())
}

/// 注册桌面右键菜单稀疏包（Win11 原生菜单里的「配置 Corral」）。失败只影响这个入口，不阻断安装。
fn register_desktop_menu(dir: &Path) -> Result<(), String> {
    if try_register_desktop_menu(dir).is_ok() {
        return Ok(());
    }
    elevate_register_desktop_menu(dir)
}

fn unregister_desktop_menu() {
    let script = format!(
        "$ErrorActionPreference='SilentlyContinue'; \
         Get-AppxPackage -Name {pkg} | Remove-AppxPackage; \
         Get-ChildItem (Join-Path $env:LOCALAPPDATA 'Packages') -Filter {pattern} | Remove-Item -Recurse -Force -Confirm:$false; \
         exit 0",
        pkg = ps_quote(DESKTOP_MENU_PACKAGE),
        pattern = ps_quote(&format!("{DESKTOP_MENU_PACKAGE}*")),
    );
    let _ = powershell(&script);
}

/// 让 explorer 里加载的 corral 绘制钩子 DLL 自我卸载（释放 data\dock\corral_dock_*.dll 上的文件锁）。
/// 通过枚举 HWND_MESSAGE 下的消息窗口找类名以 `CorralDockWnd` 开头的那些（按 DLL 文件名推导）；
/// 老版本 DLL 不认识这条消息会忽略，它们的文件由重启后延迟删除兜底。
fn request_dock_unload() {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetClassNameW, HWND_MESSAGE, PostMessageW};
    unsafe {
        let mut after = None;
        loop {
            let Ok(h) = FindWindowExW(Some(HWND_MESSAGE), after, None, None) else {
                break;
            };
            if h.0.is_null() {
                break;
            }
            after = Some(h);
            let mut buf = [0u16; 128];
            let n = GetClassNameW(h, &mut buf);
            if n > 0 {
                let name = String::from_utf16_lossy(&buf[..n as usize]);
                if name.starts_with("CorralDockWnd") {
                    let _ = PostMessageW(Some(h), WM_CORRAL_UNLOAD, WPARAM(0), LPARAM(0));
                }
            }
        }
    }
}

/// 温和清理自签证书（当前用户存储不需要管理员权限）
fn remove_user_certs() {
    let script = format!(
        "Get-ChildItem Cert:\\CurrentUser\\Root, Cert:\\CurrentUser\\TrustedPeople, Cert:\\CurrentUser\\My -ErrorAction SilentlyContinue | \
         Where-Object {{ $_.Subject -eq {subject} }} | Remove-Item -Force -Confirm:$false -ErrorAction SilentlyContinue",
        subject = ps_quote(CERT_SUBJECT),
    );
    let _ = powershell(&script);
}

/// 机器级受信存储里是否还留着 Corral 的自签证书（删除需要管理员权限）
fn local_machine_certs_present() -> bool {
    let script = format!(
        "if (Get-ChildItem Cert:\\LocalMachine\\Root, Cert:\\LocalMachine\\TrustedPeople -ErrorAction SilentlyContinue | \
         Where-Object {{ $_.Subject -eq {subject} }}) {{ exit 0 }} else {{ exit 1 }}",
        subject = ps_quote(CERT_SUBJECT),
    );
    matches!(powershell_code(&script), Ok(0))
}

fn remove_temp_setup() {
    let _ = fs::remove_dir_all(std::env::temp_dir().join("corral-setup"));
}

/// 提权收尾：删除机器级受信存储里的自签证书；把暂时删不掉的残留（被 explorer 占用的旧 DLL、
/// 删不掉的目录）登记到重启后删除（PendingFileRenameOperations）。只在确实需要时调用，
/// 普通权限卸载不会弹 UAC。
fn elevate_cleanup(leftovers: &[PathBuf]) {
    let mut ps = String::new();
    ps.push_str("$ErrorActionPreference='SilentlyContinue'\n");
    ps.push_str(&format!(
        "Get-ChildItem Cert:\\LocalMachine\\Root, Cert:\\LocalMachine\\TrustedPeople | \
         Where-Object {{ $_.Subject -eq {} }} | Remove-Item -Force -Confirm:$false\n",
        ps_quote(CERT_SUBJECT),
    ));
    // Explorer 启动加载项同样在 HKLM：并入这一次提权清理，避免二次 UAC
    ps.push_str(&format!(
        "Remove-Item -LiteralPath \"Registry::HKEY_LOCAL_MACHINE\\{}\" -Recurse -Force\n\
         Remove-Item -LiteralPath \"Registry::HKEY_LOCAL_MACHINE\\{}\" -Recurse -Force\n",
        corral_autostart::SSO_KEY,
        corral_autostart::SSO_CLSID_KEY,
    ));
    if !leftovers.is_empty() {
        ps.push_str(
            "Add-Type -Namespace CorralClean -Name Native -MemberDefinition \
             '[DllImport(\"kernel32.dll\", SetLastError=true, CharSet=CharSet.Unicode)] \
             public static extern bool MoveFileExW(string lpExistingFileName, string lpNewFileName, int dwFlags);'\n",
        );
        ps.push_str("$items = @(");
        for p in leftovers {
            ps.push_str(&ps_quote(&p.display().to_string()));
            ps.push(',');
        }
        ps.push_str(")\n");
        // 文件在前、目录在后：重启后先删文件，再删已空的目录
        ps.push_str(
            "foreach ($p in $items) { if (Test-Path -LiteralPath $p) { \
             [CorralClean.Native]::MoveFileExW($p, $null, 4) | Out-Null } }\n",
        );
    }
    let Some(ps1) = write_setup_temp("uninstall-cleanup.ps1", ps.as_bytes()) else {
        return;
    };
    let ps1_s = ps1.display().to_string();
    let elevate = format!(
        "$p = Start-Process -FilePath 'powershell.exe' -Verb RunAs -Wait -PassThru -WindowStyle Hidden -ArgumentList \
         '-NoProfile','-ExecutionPolicy','Bypass','-File',{}; exit $p.ExitCode",
        ps_quote(&ps1_s),
    );
    let _ = powershell(&elevate);
    remove_temp_setup();
}

const STILL_ACTIVE: u32 = 259;

/// 枚举当前所有 `corral.exe` 进程的句柄。覆盖更新时不能只看托盘窗口：
/// 窗口销毁后进程仍要跑一段退出清理，可执行文件映像句柄没释放前写入会报 os error 32。
fn corral_process_handles() -> Vec<windows::Win32::Foundation::HANDLE> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    };
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return Vec::new();
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut handles = Vec::new();
        let mut ok = Process32FirstW(snap, &mut entry).is_ok();
        while ok {
            let len = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            if name.eq_ignore_ascii_case("corral.exe")
                && let Ok(h) = OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                    false,
                    entry.th32ProcessID,
                )
            {
                handles.push(h);
            }
            ok = Process32NextW(snap, &mut entry).is_ok();
        }
        let _ = CloseHandle(snap);
        handles
    }
}

fn alive_processes(handles: &[windows::Win32::Foundation::HANDLE]) -> usize {
    use windows::Win32::System::Threading::GetExitCodeProcess;
    handles
        .iter()
        .filter(|h| unsafe {
            let mut code = 0u32;
            GetExitCodeProcess(**h, &mut code).is_ok() && code == STILL_ACTIVE
        })
        .count()
}

fn wait_corral_exit(
    handles: &[windows::Win32::Foundation::HANDLE],
    timeout: Duration,
) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if alive_processes(handles) == 0 && !window_exists("CorralTrayWindow") {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(80));
    }
}

/// 如果目标位置有 Corral 在运行，先优雅退出并等待进程句柄真正释放。
/// 直接向托盘窗口投递 WM_CLOSE（不依赖 exe 路径：开发版 / 旧安装目录 / 自定义目录都能停掉），
/// 超时后再按 exe --quit 兜底；绝不强杀，否则会留下桌面图标裁剪 region。
fn stop_corral(exe: &Path) -> Result<(), String> {
    use windows::Win32::Foundation::{CloseHandle, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
    let handles = corral_process_handles();
    unsafe {
        if let Ok(tray) = FindWindowW(w!("CorralTrayWindow"), None) {
            let _ = PostMessageW(Some(tray), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    if !wait_corral_exit(&handles, Duration::from_millis(4000)) && exe.exists() {
        let _ = Command::new(exe)
            .arg("--quit")
            .creation_flags(CREATE_NO_WINDOW)
            .status();
        let _ = wait_corral_exit(&handles, Duration::from_millis(3000));
    }
    let alive = alive_processes(&handles);
    for h in &handles {
        unsafe {
            let _ = CloseHandle(*h);
        }
    }
    if alive > 0 || window_exists("CorralTrayWindow") {
        return Err("检测到 Corral 仍在运行，请先从托盘菜单退出 Corral 后再安装/卸载。".to_string());
    }
    Ok(())
}

/// 写入程序文件；Windows 上刚退出的进程/杀毒扫描可能短暂占用文件，重试几轮再报失败。
fn write_file_retry(path: &Path, data: &[u8]) -> Result<(), String> {
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    for i in 0..15 {
        match fs::write(path, data) {
            Ok(()) => return Ok(()),
            Err(e) if e.raw_os_error() == Some(32) && i < 14 => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(format!("写入 {name} 失败: {e}")),
        }
    }
    unreachable!()
}

/// 执行安装。progress 用于向 UI 汇报百分比与阶段文案；静默安装传 None。
pub fn perform_install(opts: &InstallOpts, progress: Option<&dyn Fn(u32, &str)>) -> Result<(), String> {
    let report = |pct, stage: &str| {
        if let Some(f) = progress {
            f(pct, stage);
        }
    };
    let dir = opts.dir.clone();
    if dir.as_os_str().is_empty() {
        return Err("安装目录不能为空".to_string());
    }
    let exe_dst = dir.join("corral.exe");
    let uninst_dst = dir.join("uninstall.exe");

    report(5, "正在检查运行中的 Corral…");
    stop_corral(&exe_dst)?;

    report(15, "正在创建安装目录…");
    fs::create_dir_all(&dir).map_err(|e| format!("创建安装目录失败 ({}): {e}", dir.display()))?;
    report(22, "正在释放主程序…");
    write_file_retry(&exe_dst, CORRAL_EXE)?;
    report(32, "正在释放桌面绘制组件…");
    write_file_retry(&dir.join("corral_dock.dll"), CORRAL_DOCK_DLL)?;
    write_file_retry(&dir.join("corral_sso.dll"), CORRAL_SSO_DLL)?;
    write_file_retry(&dir.join(DESKTOP_MENU_DLL_NAME), CORRAL_DESKTOP_MENU_DLL)?;
    write_file_retry(&dir.join(DESKTOP_MENU_MSIX_NAME), CORRAL_DESKTOP_MENU_MSIX)?;

    report(42, "正在写入卸载程序…");
    let self_exe = std::env::current_exe().map_err(|e| format!("获取安装程序路径失败: {e}"))?;
    if self_exe != uninst_dst {
        fs::copy(&self_exe, &uninst_dst).map_err(|e| format!("写入 uninstall.exe 失败: {e}"))?;
    }

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    report(52, "正在创建快捷方式…");
    if opts.desktop {
        create_shortcut(&desktop_dir().join("Corral.lnk"), &exe_dst, "--settings", "Corral")?;
    }
    let prog = start_menu_programs();
    create_shortcut(&prog.join("Corral.lnk"), &exe_dst, "--settings", "Corral")?;
    create_shortcut(&prog.join("Corral 设置.lnk"), &exe_dst, "--settings", "Corral 设置")?;

    report(60, "正在写入卸载与自启配置…");
    register_uninstall(&dir)?;
    set_autostart(&exe_dst, &data_dir_for(&dir).join("config.json"), opts.autostart)?;
    // 系统级隐藏快捷方式左下角箭头（首次可能需要一次管理员授权；之后更新 / 卸载都保持无箭头）
    report(64, "正在隐藏快捷方式箭头…");
    if let Err(e) = hide_shortcut_arrows() {
        eprintln!("[corral-setup] hide shortcut arrows failed: {e}");
    }
    // 桌面右键菜单项（稀疏 MSIX 包）：首次注册可能需要一次系统授权；失败只影响这个入口，不阻断安装
    report(70, "正在注册桌面右键菜单（首次可能需要系统授权）…");
    if let Err(e) = register_desktop_menu(&dir) {
        eprintln!("[corral-setup] desktop menu registration failed: {e}");
    }
    report(95, "正在清理临时文件…");
    cleanup_update_cache(&self_exe, &dir);
    // 临时注册脚本 / 证书副本用完即删
    remove_temp_setup();
    report(100, "安装完成");
    Ok(())
}

/// 更新下载缓存目录：安装目录下的 `data\updates`；旧版在 `%LOCALAPPDATA%\Corral\updates`，
/// 升级后一并清理。一键更新下载的安装包会落在这里，安装 / 卸载后应清掉，不在用户磁盘上留垃圾
fn update_cache_dirs(install_dir: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![data_dir_for(install_dir).join("updates")];
    if let Some(base) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        dirs.push(PathBuf::from(base).join("Corral").join("updates"));
    }
    dirs
}

/// 清理更新缓存目录里旧的安装包 / 残留 .part 文件。
/// - 正在运行的安装器自己若就在缓存目录里（静默更新），登记重启后删除（运行中无法直接删）；
/// - 其余本程序命名的安装包（`Corral-Setup-*.exe` / `*.part`）直接删除；
/// - 用户自己放进去的其它文件不碰。
fn cleanup_update_cache(running_exe: &Path, install_dir: &Path) {
    for dir in update_cache_dirs(install_dir) {
        cleanup_update_cache_dir(&dir, running_exe);
    }
}

fn cleanup_update_cache_dir(dir: &Path, running_exe: &Path) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let running = fs::canonicalize(running_exe).unwrap_or_else(|_| running_exe.to_path_buf());
    for ent in rd.flatten() {
        let path = ent.path();
        let Ok(meta) = ent.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let name = ent.file_name().to_string_lossy().to_ascii_lowercase();
        let is_ours = (name.starts_with("corral-setup-") && name.ends_with(".exe") && name.len() > 16)
            || name.ends_with(".exe.part")
            || name.ends_with(".part");
        if !is_ours {
            continue;
        }
        let same = fs::canonicalize(&path).map(|p| p == running).unwrap_or(false);
        if same {
            schedule_delete(&path);
        } else {
            let _ = fs::remove_file(&path);
        }
    }
    // 目录空了就一并删掉（还留着正在运行的安装器时不强求）
    let _ = fs::remove_dir(dir);
}

fn remove_file_quiet(path: &Path) {
    let _ = fs::remove_file(path);
}

fn schedule_delete(path: &Path) {
    let w = wide(path.as_os_str());
    unsafe {
        let _ = MoveFileExW(
            PCWSTR(w.as_ptr()),
            PCWSTR::null(),
            MOVEFILE_DELAY_UNTIL_REBOOT,
        );
    }
}

/// 删文件；被 explorer 占用时重试几次（等它卸载完钩子 DLL 释放文件锁），仍失败返回 false
fn try_remove_file(path: &Path) -> bool {
    for i in 0..8 {
        if fs::remove_file(path).is_ok() || !path.exists() {
            return true;
        }
        if i < 7 {
            std::thread::sleep(Duration::from_millis(60));
        }
    }
    false
}

/// 递归删除目录：个别文件被占用不中止，删不掉的路径按「文件在前、目录在后」记入 leftovers
fn remove_tree(path: &Path, leftovers: &mut Vec<PathBuf>) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if !meta.is_dir() {
        if !try_remove_file(path) {
            leftovers.push(path.to_path_buf());
        }
        return;
    }
    if let Ok(rd) = fs::read_dir(path) {
        for ent in rd.flatten() {
            let p = ent.path();
            let is_dir = ent.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if is_dir {
                remove_tree(&p, leftovers);
            } else if !try_remove_file(&p) {
                leftovers.push(p);
            }
        }
    }
    if fs::remove_dir(path).is_err() && path.exists() {
        leftovers.push(path.to_path_buf());
    }
}

/// 卸载：程序文件、快捷方式、注册表、桌面右键菜单、配置数据、旧版数据目录、临时文件、
/// 自签证书全部清除，不留任何用户数据与设置。
///
/// 少数被 explorer 等进程占用的残留（老版本钩子 DLL 不会响应卸载消息）以及机器级存储里的
/// 证书需要管理员权限：这时提权一次（UAC）删除证书并把残留登记到重启后删除；普通情况不需要。
pub fn perform_uninstall(progress: Option<&dyn Fn(u32, &str)>) -> Result<(), String> {
    let report = |pct, stage: &str| {
        if let Some(f) = progress {
            f(pct, stage);
        }
    };
    let exe = std::env::current_exe().map_err(|e| format!("获取卸载程序路径失败: {e}"))?;
    let dir = exe.parent().map(|p| p.to_path_buf()).unwrap_or_else(current_install_dir);
    let corral = dir.join("corral.exe");
    let data_dir = data_dir_for(&dir);

    report(5, "正在检查运行中的 Corral…");
    stop_corral(&corral)?;

    // 先让 explorer 里的绘制钩子 DLL 自我卸载，释放 data\dock\corral_dock_*.dll 上的文件锁
    report(15, "正在释放桌面绘制组件…");
    request_dock_unload();
    std::thread::sleep(Duration::from_millis(150));

    // 反注册桌面右键菜单稀疏包（同时清理可能残留的包数据目录）
    report(28, "正在注销桌面右键菜单扩展…");
    unregister_desktop_menu();

    // 快捷方式
    report(42, "正在移除快捷方式与注册表项…");
    remove_file_quiet(&desktop_dir().join("Corral.lnk"));
    let prog = start_menu_programs();
    remove_file_quiet(&prog.join("Corral.lnk"));
    remove_file_quiet(&prog.join("Corral 设置.lnk"));

    // 注册表：卸载项；开机自启计划任务与旧 Run 键一并清理
    let hk = RegKey::predef(HKEY_CURRENT_USER);
    let _ = hk.delete_subkey_all(UNINSTALL_KEY);
    corral_autostart::disable_best_effort();

    // 彻底删除数据：新版 data\，旧版 %LOCALAPPDATA%\Corral / %APPDATA%\Corral（含更新缓存），临时注册文件
    report(55, "正在删除配置与围栏数据…");
    let mut leftovers: Vec<PathBuf> = Vec::new();
    remove_tree(&data_dir, &mut leftovers);
    if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        remove_tree(&PathBuf::from(local).join("Corral"), &mut leftovers);
    }
    if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
        remove_tree(&PathBuf::from(appdata).join("Corral"), &mut leftovers);
    }
    remove_temp_setup();

    // 确认这确实是 Corral 安装目录（里面原本有主程序、注入/菜单 DLL 或数据目录）：
    // 卸载器只是被拷到桌面 / 下载目录等别处运行时，绝不能把所在整个目录递归删掉
    let install_dir_like = corral.exists()
        || dir.join("corral_dock.dll").exists()
        || dir.join(DESKTOP_MENU_DLL_NAME).exists()
        || dir.join(DESKTOP_MENU_MSIX_NAME).exists()
        || data_dir.exists();
    // 主程序直接删除；卸载程序自身与安装目录安排在退出后清理
    report(75, "正在清理程序文件…");
    for name in [
        "corral.exe",
        "corral_dock.dll",
        "corral_sso.dll",
        DESKTOP_MENU_DLL_NAME,
        DESKTOP_MENU_MSIX_NAME,
    ] {
        let p = dir.join(name);
        if p.exists() && !try_remove_file(&p) {
            leftovers.push(p);
        }
    }
    schedule_delete(&exe);
    // 程序文件没删干净：把安装目录放在最后登记，重启后等文件删掉再删目录
    if install_dir_like && !leftovers.is_empty() {
        leftovers.push(dir.clone());
    }

    // 再启动一个隐藏 cmd：等本进程退出后删除安装目录（包括正在运行的 uninstall.exe）
    // 仅当目录确实是安装目录、不是盘符根目录、且路径不含 cmd 会特殊解释的字符时才执行：
    // - % 会被 cmd 展开成环境变量，可能把 rmdir 指向别的目录
    // - 根目录（C:\ 等）不能递归删除
    let dir_str = dir.display().to_string();
    let trimmed = dir_str.trim_end_matches(['\\', '/']);
    let is_drive_root = trimmed.len() <= 3 && trimmed.ends_with(':');
    let cmd_safe = !dir_str.is_empty()
        && !dir_str.contains(['%', '"', '\r', '\n'])
        && Path::new(&dir_str).parent().is_some()
        && !is_drive_root;
    if install_dir_like && cmd_safe {
        let script = format!("ping 127.0.0.1 -n 2 >nul & rmdir /s /q \"{}\"", trimmed);
        // /D 禁用 AutoRun（HKCU\...\Command Processor\AutoRun），避免用户注册表里的自动命令被顺带执行
        let _ = Command::new("cmd.exe")
            .args(["/D", "/C"])
            .raw_arg(script)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }

    // 证书：当前用户的直接删；机器级存储里的证书和删不掉的残留需要一次管理员授权
    report(90, "正在清理代码签名证书（首次可能需要系统授权）…");
    remove_user_certs();
    let lm_certs = local_machine_certs_present();
    let sso_left = corral_autostart::sso_registered();
    if lm_certs || sso_left || !leftovers.is_empty() {
        elevate_cleanup(&leftovers);
    }

    report(100, "卸载完成");
    Ok(())
}

/// 启动已安装的 Corral；open_settings 用于交互安装完成后拉起欢迎/设置面板
pub fn launch_corral(dir: &Path, open_settings: bool) {
    let exe = dir.join("corral.exe");
    let mut cmd = Command::new(exe);
    if open_settings {
        cmd.arg("--settings");
    }
    let _ = cmd.spawn();
}

