//! 安装 / 卸载的实际操作：复制程序、生成快捷方式、写注册表、清理环境。

use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE};

use windows::Win32::Storage::FileSystem::{MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, IPersistFile,
};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::FindWindowW;
use windows::core::{Interface, PCWSTR, w};

/// 卸载信息里显示的版本：package.ps1 把根 Cargo.toml 的版本经 CORRAL_VERSION 传进来，
/// 单独构建安装器时退回安装器自己的版本
pub const VERSION: &str = match option_env!("CORRAL_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};
pub const APP_NAME: &str = "Corral";
pub const DISPLAY_NAME: &str = "Corral 围栏";

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Corral";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// 内嵌的 Corral 主程序（由 package.ps1 先构建并放到 installer/payload/corral.exe）
static CORRAL_EXE: &[u8] = include_bytes!("../payload/corral.exe");
/// 内嵌的 Explorer 绘制钩子（与主程序同目录部署；缺少它图标会退回慢半拍的 region 裁剪）
static CORRAL_DOCK_DLL: &[u8] = include_bytes!("../payload/corral_dock.dll");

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
    let kb = (((CORRAL_EXE.len() + CORRAL_DOCK_DLL.len()) as u64) / 1024).max(1) as u32;
    let _ = key.set_value("EstimatedSize", &kb);
    Ok(())
}

fn set_autostart(exe: &Path, on: bool) -> Result<(), String> {
    let hk = RegKey::predef(HKEY_CURRENT_USER);
    if on {
        let (key, _) = hk.create_subkey(RUN_KEY).map_err(|e| format!("写入开机自启失败: {e}"))?;
        let cmd = format!("\"{}\"", exe.display());
        key.set_value("Corral", &cmd).map_err(|e| format!("写入开机自启失败: {e}"))?;
    } else if let Ok(key) = hk.open_subkey_with_flags(RUN_KEY, KEY_SET_VALUE) {
        let _ = key.delete_value("Corral");
    }
    Ok(())
}

/// 如果目标位置有 Corral 在运行，先优雅退出（等待托盘窗口消失，最多 3 秒）。
/// 直接向托盘窗口投递 WM_CLOSE（不依赖 exe 路径：开发版 / 旧安装目录 / 自定义目录都能停掉），
/// 超时后再按 exe --quit 兜底。
fn stop_corral(exe: &Path) {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
    unsafe {
        if let Ok(tray) = FindWindowW(w!("CorralTrayWindow"), None) {
            let _ = PostMessageW(Some(tray), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    let wait_rounds = if exe.exists() { 10 } else { 30 };
    for _ in 0..wait_rounds {
        if !window_exists("CorralTrayWindow") {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if window_exists("CorralTrayWindow") && exe.exists() {
        let _ = Command::new(exe)
            .arg("--quit")
            .creation_flags(CREATE_NO_WINDOW)
            .status();
        for _ in 0..30 {
            if !window_exists("CorralTrayWindow") {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

pub fn perform_install(opts: &InstallOpts) -> Result<(), String> {
    let dir = opts.dir.clone();
    if dir.as_os_str().is_empty() {
        return Err("安装目录不能为空".to_string());
    }
    let exe_dst = dir.join("corral.exe");
    let uninst_dst = dir.join("uninstall.exe");

    stop_corral(&exe_dst);
    if window_exists("CorralTrayWindow") {
        return Err("检测到 Corral 正在运行，请先从托盘菜单退出 Corral 后再安装。".to_string());
    }

    fs::create_dir_all(&dir).map_err(|e| format!("创建安装目录失败 ({}): {e}", dir.display()))?;
    fs::write(&exe_dst, CORRAL_EXE).map_err(|e| format!("写入 corral.exe 失败: {e}"))?;
    fs::write(dir.join("corral_dock.dll"), CORRAL_DOCK_DLL)
        .map_err(|e| format!("写入 corral_dock.dll 失败: {e}"))?;

    let self_exe = std::env::current_exe().map_err(|e| format!("获取安装程序路径失败: {e}"))?;
    if self_exe != uninst_dst {
        fs::copy(&self_exe, &uninst_dst).map_err(|e| format!("写入 uninstall.exe 失败: {e}"))?;
    }

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    if opts.desktop {
        create_shortcut(&desktop_dir().join("Corral.lnk"), &exe_dst, "", "Corral 桌面围栏")?;
    }
    let prog = start_menu_programs();
    create_shortcut(&prog.join("Corral.lnk"), &exe_dst, "", "Corral 桌面围栏")?;
    create_shortcut(&prog.join("Corral 设置.lnk"), &exe_dst, "--settings", "Corral 设置")?;

    register_uninstall(&dir)?;
    set_autostart(&exe_dst, opts.autostart)?;
    cleanup_update_cache(&self_exe);
    Ok(())
}

/// Corral 自己的更新下载缓存目录（`%LOCALAPPDATA%\Corral\updates`）：
/// 一键更新下载的安装包会落在这里，安装 / 卸载后应清掉，不在用户磁盘上留垃圾
fn update_cache_dir() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    if base.is_empty() {
        return None;
    }
    Some(PathBuf::from(base).join("Corral").join("updates"))
}

/// 清理更新缓存目录里旧的安装包 / 残留 .part 文件。
/// - 正在运行的安装器自己若就在缓存目录里（静默更新），登记重启后删除（运行中无法直接删）；
/// - 其余本程序命名的安装包（`Corral-Setup-*.exe` / `*.part`）直接删除；
/// - 用户自己放进去的其它文件不碰。
fn cleanup_update_cache(running_exe: &Path) {
    let Some(dir) = update_cache_dir() else { return };
    let Ok(rd) = fs::read_dir(&dir) else { return };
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
    let _ = fs::remove_dir(&dir);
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

pub fn perform_uninstall(purge_config: bool) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("获取卸载程序路径失败: {e}"))?;
    let dir = exe.parent().map(|p| p.to_path_buf()).unwrap_or_else(current_install_dir);
    let corral = dir.join("corral.exe");

    stop_corral(&corral);
    if corral.exists() && window_exists("CorralTrayWindow") {
        return Err("Corral 仍在运行，请先从托盘菜单退出后再卸载。".to_string());
    }

    // 快捷方式
    remove_file_quiet(&desktop_dir().join("Corral.lnk"));
    let prog = start_menu_programs();
    remove_file_quiet(&prog.join("Corral.lnk"));
    remove_file_quiet(&prog.join("Corral 设置.lnk"));

    // 注册表：卸载项、开机自启
    let hk = RegKey::predef(HKEY_CURRENT_USER);
    let _ = hk.delete_subkey_all(UNINSTALL_KEY);
    if let Ok(key) = hk.open_subkey_with_flags(RUN_KEY, KEY_SET_VALUE) {
        let _ = key.delete_value("Corral");
    }

    // 可选：删除用户配置与围栏数据；更新缓存（下载的安装包）无论是否保留配置都应清掉
    if let Some(local) = std::env::var_os("LOCALAPPDATA")
        && !local.is_empty()
    {
        let local_corral = PathBuf::from(local).join("Corral");
        let _ = fs::remove_dir_all(local_corral.join("updates"));
        if purge_config {
            let _ = fs::remove_dir_all(&local_corral);
        }
    }
    if purge_config {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            let _ = fs::remove_dir_all(PathBuf::from(appdata).join("Corral"));
        }
    }

    // 确认这确实是 Corral 安装目录（里面原本有 corral.exe 或 corral_dock.dll）：
    // 卸载器只是被拷到桌面 / 下载目录等别处运行时，绝不能把所在整个目录递归删掉
    let install_dir_like = corral.exists() || dir.join("corral_dock.dll").exists();
    // 主程序直接删除；卸载程序自身与安装目录安排在退出后清理
    if corral.exists() {
        fs::remove_file(&corral).map_err(|e| format!("删除 corral.exe 失败: {e}"))?;
    }
    let _ = fs::remove_file(dir.join("corral_dock.dll"));
    schedule_delete(&exe);
    if install_dir_like {
        schedule_delete(&dir);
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
        let script = format!(
            "ping 127.0.0.1 -n 2 >nul & rmdir /s /q \"{}\"",
            trimmed
        );
        // /D 禁用 AutoRun（HKCU\...\Command Processor\AutoRun），避免用户注册表里的自动命令被顺带执行
        let _ = Command::new("cmd.exe")
            .args(["/D", "/C"])
            .raw_arg(script)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }

    Ok(())
}

/// 启动已安装的 Corral
pub fn launch_corral(dir: &Path) {
    let exe = dir.join("corral.exe");
    let _ = Command::new(exe).spawn();
}

