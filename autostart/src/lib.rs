//! Corral 开机自启：Explorer Shell Service Object 优先，登录时计划任务兜底。
//!
//! Windows 11 会把 `HKCU\...\Run` 里的启动项排进 Explorer 的延迟队列（本机实测晚 113 秒才拉起），
//! 登录时计划任务虽能提前拉起独立进程，但仍有冷启动与桌面连接的空窗。
//! 注册 `HKLM\...\Explorer\ShellServiceObjects` 后，Explorer 进程出生时就加载
//! `corral_sso.dll`，预装绘制钩子并拉起主程序，与桌面视图同帧生效。
//!
//! 写 HKLM 需要管理员权限：安装器安装时申请一次 UAC 完成注册；普通权限下操作自启开关
//! 也会提权执行同一次注册/注销。若用户拒绝授权，回退到当前用户的登录时计划任务
//! （Task Scheduler COM，不经过 `schtasks.exe`），保证自启不会凭空消失。
//! 读写时一并清理旧版 `HKCU\...\Run` 的 `Corral` 项，避免重复拉起或关闭后仍自启。

use std::path::Path;
use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_SET_VALUE};
use windows::Win32::Foundation::VARIANT_BOOL;
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CLSCTX_INPROC_SERVER, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::TaskScheduler::{
    IActionCollection, IExecAction, ILogonTrigger, IPrincipal, ITaskService, ITaskSettings,
    ITriggerCollection, TaskScheduler, TASK_ACTION_EXEC, TASK_CREATE_OR_UPDATE,
    TASK_INSTANCES_IGNORE_NEW, TASK_LOGON_INTERACTIVE_TOKEN, TASK_RUNLEVEL_LUA, TASK_TRIGGER_LOGON,
};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{BSTR, Interface};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "Corral";

/// 计划任务名：与用户可能手动建过的同名任务复用，不产生重复入口
pub const TASK_NAME: &str = "Corral Startup";

struct ComInit(bool);

impl ComInit {
    fn new() -> Self {
        Self(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() })
    }
}

impl Drop for ComInit {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// 当前用户标识（DOMAIN\USER），用于登录触发器与 principal
fn current_user() -> String {
    let domain = std::env::var("USERDOMAIN").unwrap_or_default();
    let user = std::env::var("USERNAME").unwrap_or_default();
    if !domain.is_empty() && !user.is_empty() {
        format!("{domain}\\{user}")
    } else {
        user
    }
}

fn legacy_run_value() -> Option<String> {
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(RUN_KEY)
        .ok()
        .and_then(|k| k.get_value::<String, _>(RUN_VALUE).ok())
        .filter(|v| !v.trim().is_empty())
}

fn clear_legacy_run() {
    if let Ok(k) = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(RUN_KEY, KEY_SET_VALUE) {
        let _ = k.delete_value(RUN_VALUE);
    }
}

/// 打开任务计划服务与根文件夹
unsafe fn open_folder() -> Result<(ITaskService, windows::Win32::System::TaskScheduler::ITaskFolder), String> {
    let svc: ITaskService = unsafe {
        CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("连接任务计划服务失败: {e}"))?
    };
    unsafe {
        svc.Connect(
            &VARIANT::default(),
            &VARIANT::default(),
            &VARIANT::default(),
            &VARIANT::default(),
        )
        .map_err(|e| format!("连接本地任务计划服务失败: {e}"))?;
        let folder = svc
            .GetFolder(&BSTR::from("\\"))
            .map_err(|e| format!("打开任务根目录失败: {e}"))?;
        Ok((svc, folder))
    }
}

fn enable_task(exe: &Path, cfg: &Path) -> Result<(), String> {
    let user = current_user();
    let args = format!("--config \"{}\"", cfg.display());
    let _com = ComInit::new();
    unsafe {
        let (svc, folder) = open_folder()?;
        let def = svc.NewTask(0).map_err(|e| format!("创建任务定义失败: {e}"))?;

        let settings: ITaskSettings = def.Settings().map_err(|e| format!("读取任务设置失败: {e}"))?;
        settings
            .SetEnabled(VARIANT_BOOL(-1))
            .map_err(|e| format!("启用任务失败: {e}"))?;
        settings
            .SetExecutionTimeLimit(&BSTR::from("PT0S"))
            .map_err(|e| format!("设置运行时限失败: {e}"))?;
        settings
            .SetDisallowStartIfOnBatteries(VARIANT_BOOL(0))
            .map_err(|e| format!("设置电池启动策略失败: {e}"))?;
        settings
            .SetStopIfGoingOnBatteries(VARIANT_BOOL(0))
            .map_err(|e| format!("设置电池停止策略失败: {e}"))?;
        settings
            .SetMultipleInstances(TASK_INSTANCES_IGNORE_NEW)
            .map_err(|e| format!("设置多实例策略失败: {e}"))?;
        // 开机瞬间磁盘与 CPU 争抢最激烈，略高于默认的 7 让 Corral 先拿到加载带宽（0~10，10 最高）
        settings
            .SetPriority(8)
            .map_err(|e| format!("设置任务优先级失败: {e}"))?;

        let principal: IPrincipal = def.Principal().map_err(|e| format!("读取任务主体失败: {e}"))?;
        if !user.is_empty() {
            principal
                .SetUserId(&BSTR::from(&user))
                .map_err(|e| format!("设置任务用户失败: {e}"))?;
        }
        principal
            .SetLogonType(TASK_LOGON_INTERACTIVE_TOKEN)
            .map_err(|e| format!("设置登录类型失败: {e}"))?;
        principal
            .SetRunLevel(TASK_RUNLEVEL_LUA)
            .map_err(|e| format!("设置运行级别失败: {e}"))?;

        let triggers: ITriggerCollection = def.Triggers().map_err(|e| format!("读取触发器失败: {e}"))?;
        let trigger = triggers
            .Create(TASK_TRIGGER_LOGON)
            .map_err(|e| format!("创建登录触发器失败: {e}"))?;
        let logon: ILogonTrigger = trigger
            .cast()
            .map_err(|e| format!("获取登录触发器接口失败: {e}"))?;
        if !user.is_empty() {
            logon
                .SetUserId(&BSTR::from(&user))
                .map_err(|e| format!("设置触发器用户失败: {e}"))?;
        }

        let actions: IActionCollection = def.Actions().map_err(|e| format!("读取动作列表失败: {e}"))?;
        let action = actions
            .Create(TASK_ACTION_EXEC)
            .map_err(|e| format!("创建启动动作失败: {e}"))?;
        let exec: IExecAction = action
            .cast()
            .map_err(|e| format!("获取启动动作接口失败: {e}"))?;
        exec.SetPath(&BSTR::from(exe.display().to_string()))
            .map_err(|e| format!("设置启动程序失败: {e}"))?;
        exec.SetArguments(&BSTR::from(args))
            .map_err(|e| format!("设置启动参数失败: {e}"))?;

        folder
            .RegisterTaskDefinition(
                &BSTR::from(TASK_NAME),
                &def,
                TASK_CREATE_OR_UPDATE.0,
                &VARIANT::default(),
                &VARIANT::default(),
                TASK_LOGON_INTERACTIVE_TOKEN,
                &VARIANT::default(),
            )
            .map_err(|e| format!("注册登录时计划任务失败: {e}"))?;
    }
    clear_legacy_run();
    Ok(())
}

/// 自启是否开启：Explorer SSO / 登录时计划任务 / 尚未迁移的旧 Run 键三者任一生效即为开启
pub fn is_enabled() -> bool {
    if legacy_run_value().is_some() || sso_registered() {
        return true;
    }
    task_enabled()
}

fn task_enabled() -> bool {
    let _com = ComInit::new();
    unsafe {
        let Ok((_, folder)) = open_folder() else { return false };
        let Ok(task) = folder.GetTask(&BSTR::from(TASK_NAME)) else { return false };
        task.Enabled().map(|v| v.0 != 0).unwrap_or(false)
    }
}

fn delete_task() -> Result<(), String> {
    let _com = ComInit::new();
    unsafe {
        let Ok((_, folder)) = open_folder() else {
            return Ok(());
        };
        if let Err(e) = folder.DeleteTask(&BSTR::from(TASK_NAME), 0) {
            // 任务不存在时返回 0x80070002，视作已关闭
            if e.code().0 != 0x8007_0002u32 as i32 {
                return Err(format!("删除登录时计划任务失败: {e}"));
            }
        }
    }
    Ok(())
}

/// SSO 的 COM 注册是否指向指定安装目录的引导库
pub fn sso_points_to(dir: &Path) -> bool {
    let expected = dir.join(SSO_DLL).display().to_string().to_lowercase();
    RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(format!("{SSO_CLSID_KEY}\\InprocServer32"))
        .ok()
        .and_then(|k| k.get_value::<String, _>("").ok())
        .is_some_and(|v| v.trim().trim_matches('"').to_lowercase() == expected)
}

/// 开启：优先注册 Explorer 启动加载项（同帧生效）；无管理员授权时回退登录时计划任务。
/// 两者互斥，避免 Explorer 与计划任务各拉起一次 Corral。
pub fn enable(exe: &Path, cfg: &Path) -> Result<(), String> {
    let dir = exe.parent().unwrap_or_else(|| Path::new("."));
    let sso_ok = if sso_registered() && sso_points_to(dir) {
        true
    } else {
        match register_sso_elevated(dir) {
            Ok(()) => true,
            Err(e) => {
                // 用户拒绝 UAC 或系统限制 HKLM：回退计划任务，不让自启凭空消失
                eprintln!("[corral-autostart] SSO 注册失败，回退登录时计划任务: {e}");
                false
            }
        }
    };
    if sso_ok {
        let _ = delete_task();
        clear_legacy_run();
        Ok(())
    } else {
        enable_task(exe, cfg)
    }
}

/// 关闭（托盘 / 设置页调用）：必要时弹一次 UAC 注销 Explorer 启动加载项，
/// 同时删除登录时计划任务与旧 Run 键。
pub fn disable() -> Result<(), String> {
    // 即使 SSO 注销被用户拒绝，也要把计划任务与旧 Run 键清干净，避免自启关不掉
    let sso_err = if sso_registered() {
        unregister_sso_elevated().err()
    } else {
        None
    };
    delete_task()?;
    clear_legacy_run();
    match sso_err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// 卸载器专用：尽力清理（不额外弹 UAC），机器级残留交给卸载流程合并提权处理。
pub fn disable_best_effort() {
    let _ = unregister_sso();
    let _ = delete_task();
    clear_legacy_run();
}

/// 已安装旧版本的启动迁移：把 `HKCU\...\Run` 换成当前自启机制。
/// 注册失败时保留 Run 键，避免自启丢失；返回是否发生了迁移。
pub fn migrate_legacy_run(exe: &Path, cfg: &Path) -> Result<bool, String> {
    if legacy_run_value().is_none() {
        return Ok(false);
    }
    enable(exe, cfg)?;
    Ok(true)
}

// ---------------------------------------------------------------- Explorer Shell Service Object

/// 与 `corral_sso.dll` 的 `CLSID_CORRAL_SSO` 一致
pub const SSO_CLSID: &str = "{7E3C9A5F-2B41-4D68-9F03-5A8B6C4E1D72}";
pub const SSO_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\ShellServiceObjects\{7E3C9A5F-2B41-4D68-9F03-5A8B6C4E1D72}";
pub const SSO_CLSID_KEY: &str = r"SOFTWARE\Classes\CLSID\{7E3C9A5F-2B41-4D68-9F03-5A8B6C4E1D72}";
const SSO_DLL: &str = "corral_sso.dll";

pub fn sso_registered() -> bool {
    let hk = RegKey::predef(HKEY_LOCAL_MACHINE);
    hk.open_subkey(SSO_KEY).is_ok()
        && hk.open_subkey(format!("{SSO_CLSID_KEY}\\InprocServer32")).is_ok()
}

/// 直接写 HKLM 注册 SSO（需管理员权限；安装器 / 已提权进程调用）
pub fn register_sso(dir: &Path) -> Result<(), String> {
    let dll = dir.join(SSO_DLL);
    if !dll.exists() {
        return Err(format!("缺少引导库 {}", dll.display()));
    }
    let hk = RegKey::predef(HKEY_LOCAL_MACHINE);
    let inproc_path = format!("{SSO_CLSID_KEY}\\InprocServer32");
    let (inproc, _) = hk
        .create_subkey(&inproc_path)
        .map_err(|e| format!("写入 COM 类注册失败: {e}"))?;
    inproc
        .set_value("", &dll.display().to_string())
        .map_err(|e| format!("写入引导库路径失败: {e}"))?;
    inproc
        .set_value("ThreadingModel", &"Apartment")
        .map_err(|e| format!("写入线程模型失败: {e}"))?;
    let (sso, _) = hk
        .create_subkey(SSO_KEY)
        .map_err(|e| format!("写入 Explorer 启动加载项失败: {e}"))?;
    sso.set_value("AutoStart", &"")
        .map_err(|e| format!("写入 AutoStart 失败: {e}"))?;
    Ok(())
}

/// 直接删 HKLM 的 SSO 注册（需管理员权限）
pub fn unregister_sso() -> Result<(), String> {
    let hk = RegKey::predef(HKEY_LOCAL_MACHINE);
    let _ = hk.delete_subkey_all(SSO_KEY);
    let _ = hk.delete_subkey_all(SSO_CLSID_KEY);
    if sso_registered() {
        return Err("注销 Explorer 启动加载项需要管理员权限".to_string());
    }
    Ok(())
}

/// 提权执行一段 PowerShell 脚本（复用安装器的 UAC 路径）
fn run_elevated_ps(script: &str) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let tmp = std::env::temp_dir().join(format!("corral-sso-{}.ps1", std::process::id()));
    std::fs::write(&tmp, script).map_err(|e| format!("写入临时提权脚本失败: {e}"))?;
    let tmp_s = tmp.display().to_string();
    let escaped = tmp_s.replace('\'', "''");
    let elevate = format!(
        "$p = Start-Process -FilePath 'powershell.exe' -Verb RunAs -Wait -PassThru -WindowStyle Hidden \
         -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File','{escaped}'; exit $p.ExitCode"
    );
    let status = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-WindowStyle", "Hidden", "-Command", &elevate])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .status();
    let _ = std::fs::remove_file(&tmp);
    match status {
        Ok(s) if s.success() => Ok(()),
        other => Err(format!("管理员授权未完成: {other:?}")),
    }
}

fn register_sso_elevated(dir: &Path) -> Result<(), String> {
    if register_sso(dir).is_ok() {
        return Ok(());
    }
    let dll = dir.join(SSO_DLL).display().to_string().replace('\'', "''");
    let ps = format!(
        "$ErrorActionPreference='Stop'\n\
         $clsid='{SSO_CLSID}'\n\
         $inproc=\"Registry::HKEY_LOCAL_MACHINE\\{SSO_CLSID_KEY}\\InprocServer32\"\n\
         New-Item -Path $inproc -Force | Out-Null\n\
         Set-Item -Path $inproc -Value '{dll}'\n\
         Set-ItemProperty -Path $inproc -Name 'ThreadingModel' -Value 'Apartment'\n\
         $sso=\"Registry::HKEY_LOCAL_MACHINE\\{SSO_KEY}\"\n\
         New-Item -Path $sso -Force | Out-Null\n\
         New-ItemProperty -Path $sso -Name 'AutoStart' -Value '' -PropertyType String -Force | Out-Null\n"
    );
    run_elevated_ps(&ps)?;
    if sso_registered() {
        Ok(())
    } else {
        Err("注册 Explorer 启动加载项失败（可能取消了管理员授权）".to_string())
    }
}

fn unregister_sso_elevated() -> Result<(), String> {
    if unregister_sso().is_ok() {
        return Ok(());
    }
    let ps = format!(
        "$ErrorActionPreference='SilentlyContinue'\n\
         Remove-Item -LiteralPath \"Registry::HKEY_LOCAL_MACHINE\\{SSO_KEY}\" -Recurse -Force\n\
         Remove-Item -LiteralPath \"Registry::HKEY_LOCAL_MACHINE\\{SSO_CLSID_KEY}\" -Recurse -Force\n"
    );
    run_elevated_ps(&ps)?;
    if !sso_registered() {
        Ok(())
    } else {
        Err("注销 Explorer 启动加载项失败（可能取消了管理员授权）".to_string())
    }
}
