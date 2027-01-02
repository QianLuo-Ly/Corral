//! Corral 开机自启：Explorer Shell Service Object 快路径 + 登录时计划任务兜底，两者同时注册。
//!
//! Windows 11 会把 `HKCU\...\Run` 里的启动项排进 Explorer 的延迟队列（本机实测晚 113 秒才拉起），
//! 登录时计划任务能把拉起时间压到与 Explorer 几乎同时，但独立进程仍有冷启动空窗。
//! 注册 `HKLM\...\Explorer\ShellServiceObjects` 后，Explorer 进程出生时就加载
//! `corral_sso.dll`，预装绘制钩子并拉起主程序，与桌面视图同帧生效。
//!
//! SSO 依赖 Explorer 的加载器行为，可能被系统更新 / 安全策略拦掉（表现为登录后完全不自启），
//! 所以登录时计划任务始终保留作兜底；两条路同时拉起时由主程序的命名互斥量保证只留一个实例。
//!
//! 写 HKLM 需要管理员权限：安装器本身声明 requireAdministrator（启动即弹一次 UAC），
//! 整个安装在提权进程里完成注册；运行期普通权限下切换自启开关时，以管理员身份重启当前程序
//! （UAC 弹窗是 Corral 自身，不再是 Windows PowerShell）执行同一次注册/注销。若用户拒绝授权，
//! 仅靠计划任务，自启不会凭空消失。读写时一并清理旧版 `HKCU\...\Run` 的 `Corral` 项，避免重复拉起或关闭后仍自启。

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
        // 优先级取值 0~10 是「越小越高」：4 = NORMAL_PRIORITY_CLASS / IoPriorityNormal
        // （默认 7 是 BELOW_NORMAL，8 更是低于默认、I/O 优先级 Low，开机磁盘争抢时反而最慢）
        settings
            .SetPriority(4)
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

/// 开启：注册 Explorer 启动加载项（SSO 快路径，同帧生效）并同时保留登录时计划任务兜底。
/// 两者同时启用不会重复起两个实例 —— 主程序用命名互斥量保证只有一个实例继续初始化；
/// SSO 被系统拦截或注册失败（如拒绝 UAC）时，计划任务仍能保证登录后自启。
pub fn enable(exe: &Path, cfg: &Path) -> Result<(), String> {
    let dir = exe.parent().unwrap_or_else(|| Path::new("."));
    let sso_ok = if sso_registered() && sso_points_to(dir) {
        true
    } else {
        match register_sso_elevated(dir) {
            Ok(()) => true,
            Err(e) => {
                eprintln!("[corral-autostart] SSO 注册失败，仅使用登录时计划任务: {e}");
                false
            }
        }
    };
    let task_res = enable_task(exe, cfg);
    match (sso_ok, task_res) {
        (_, Ok(())) => {
            clear_legacy_run();
            Ok(())
        }
        (true, Err(e)) => {
            // 计划任务建不起来（极少见）但 SSO 已就位，仍算开启成功
            eprintln!("[corral-autostart] 登录时计划任务注册失败: {e}");
            clear_legacy_run();
            Ok(())
        }
        (false, Err(e)) => Err(e),
    }
}

/// 只建登录时计划任务并清理旧 Run 键（不碰 HKLM 的 SSO 注册，不需要管理员权限）。
/// 安装器把 SSO 注册并入自己的提权助手，普通权限阶段用这个保证兜底自启已就位。
pub fn enable_task_only(exe: &Path, cfg: &Path) -> Result<(), String> {
    enable_task(exe, cfg)?;
    clear_legacy_run();
    Ok(())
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

/// 按 Windows 命令行规则转义单个参数（始终加引号，兼容空格与中文路径）
fn quote_arg(s: &str) -> String {
    let mut out = String::from("\"");
    let mut backslashes = 0usize;
    for ch in s.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            other => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(other);
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// 以管理员身份重新启动当前程序并等待退出（UAC 授权对话框显示的是 Corral 自身，
/// 不是 Windows PowerShell）。`args` 为传给提权进程的参数（不含程序路径），
/// 提权进程需在入口处处理这些参数并尽快退出；返回其退出码。
pub fn elevate_current_exe(args: &[String]) -> Result<i32, String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::PCWSTR;

    let exe = std::env::current_exe().map_err(|e| format!("获取当前程序路径失败: {e}"))?;
    let exe_w: Vec<u16> = exe.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let params = args.iter().map(|a| quote_arg(a)).collect::<Vec<_>>().join(" ");
    let params_w: Vec<u16> = params.encode_utf16().chain(std::iter::once(0)).collect();
    let verb_w: Vec<u16> = "runas".encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: PCWSTR(verb_w.as_ptr()),
            lpFile: PCWSTR(exe_w.as_ptr()),
            lpParameters: if params.is_empty() {
                PCWSTR::null()
            } else {
                PCWSTR(params_w.as_ptr())
            },
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        if let Err(e) = ShellExecuteExW(&mut info) {
            if com.is_ok() {
                CoUninitialize();
            }
            return Err(format!("管理员授权未完成（可能已取消 UAC）: {e}"));
        }
        if info.hProcess.is_invalid() {
            if com.is_ok() {
                CoUninitialize();
            }
            return Err("未能启动提权进程".to_string());
        }
        let _ = WaitForSingleObject(info.hProcess, INFINITE);
        let mut code = 0u32;
        let _ = GetExitCodeProcess(info.hProcess, &mut code);
        let _ = CloseHandle(info.hProcess);
        if com.is_ok() {
            CoUninitialize();
        }
        Ok(code as i32)
    }
}

/// 提权助手入口：处理 `--corral-elevated-sso register <dir>` / `unregister`。
/// 由主程序与安装器在入口最前面调用；返回 Some(exit_code) 表示已处理、应直接退出。
pub fn handle_elevated_cli(args: &[String]) -> Option<i32> {
    if args.first().map(String::as_str) != Some("--corral-elevated-sso") {
        return None;
    }
    let ok = match args.get(1).map(String::as_str) {
        Some("register") => args
            .get(2)
            .is_some_and(|dir| register_sso(Path::new(dir)).is_ok()),
        Some("unregister") => unregister_sso().is_ok(),
        _ => false,
    };
    Some(if ok { 0 } else { 1 })
}

fn register_sso_elevated(dir: &Path) -> Result<(), String> {
    if register_sso(dir).is_ok() {
        return Ok(());
    }
    let code = elevate_current_exe(&[
        "--corral-elevated-sso".to_string(),
        "register".to_string(),
        dir.display().to_string(),
    ])?;
    if code == 0 && sso_registered() {
        Ok(())
    } else {
        Err("注册 Explorer 启动加载项失败（可能取消了管理员授权）".to_string())
    }
}

fn unregister_sso_elevated() -> Result<(), String> {
    if unregister_sso().is_ok() {
        return Ok(());
    }
    let code = elevate_current_exe(&[
        "--corral-elevated-sso".to_string(),
        "unregister".to_string(),
    ])?;
    if code == 0 && !sso_registered() {
        Ok(())
    } else {
        Err("注销 Explorer 启动加载项失败（可能取消了管理员授权）".to_string())
    }
}
