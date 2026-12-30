#![windows_subsystem = "windows"]

#[macro_use]
mod log;
mod app;
mod config;
mod desktop;
mod dock;
mod monitors;
mod paint;
mod paths;
mod platform;
mod text;
mod wallpaper;

use anyhow::{Context, Result};
use config::{Config, SHADOW_PAD};
use std::path::PathBuf;

struct Args {
    config: Option<PathBuf>,
    shot: Option<PathBuf>,
    restore: bool,
    dump_icons: bool,
    quit: bool,
    /// 退出后整理：按桌面当前排序方式把所有图标自动重新排列回左侧后退出
    arrange: bool,
    settings: bool,
    help: bool,
    /// 调试：模拟鼠标悬停到贴顶围栏 id 上（0 = 移开），用于录屏验证卷帘动画
    hover: Option<u32>,
    /// 调试：模拟一次围栏拖动 (id, dx, dy, ms)，用于录屏验证图标跟随
    nudge: Option<(u32, i32, i32, u32)>,
    /// 调试：打印 explorer 绘制钩子的现场数据
    info: bool,
    /// 打印运行日志目录后退出
    log: bool,
}

fn parse_args() -> Args {
    let mut args = Args {
        config: None,
        shot: None,
        restore: false,
        dump_icons: false,
        quit: false,
        arrange: false,
        settings: false,
        help: false,
        hover: None,
        nudge: None,
        info: false,
        log: false,
    };
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    let num = |s: Option<&String>| -> Option<i32> { s.and_then(|v| v.parse().ok()) };
    while i < argv.len() {
        match argv[i].as_str() {
            "--hover" => {
                args.hover = num(argv.get(i + 1)).map(|v| v as u32);
                i += 1;
            }
            "--nudge" => {
                if let (Some(id), Some(dx), Some(dy), Some(ms)) = (
                    num(argv.get(i + 1)),
                    num(argv.get(i + 2)),
                    num(argv.get(i + 3)),
                    num(argv.get(i + 4)),
                ) {
                    args.nudge = Some((id as u32, dx, dy, ms as u32));
                }
                i += 4;
            }
            "--config" => {
                if let Some(v) = argv.get(i + 1) {
                    args.config = Some(PathBuf::from(v));
                    i += 1;
                }
            }
            "--shot" => {
                if let Some(v) = argv.get(i + 1) {
                    args.shot = Some(PathBuf::from(v));
                    i += 1;
                }
            }
            "--restore" => args.restore = true,
            "--dump-icons" => args.dump_icons = true,
            "--dock-info" => args.info = true,
            "--log" => args.log = true,
            "--quit" => args.quit = true,
            "--arrange" => args.arrange = true,
            "--settings" => args.settings = true,
            "-h" | "--help" => args.help = true,
            other => log_warn!("忽略未知参数: {other}"),
        }
        i += 1;
    }
    args
}

const WM_APP_DEBUG_HOVER: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 16;
const WM_APP_DEBUG_NUDGE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 17;

fn debug_info() -> Result<()> {
    // 共享内存由运行中的 Corral 创建；这里只读打开看一眼
    unsafe {
        use windows::Win32::System::Memory::{MapViewOfFile, FILE_MAP_READ, OpenFileMappingW};
        let Some(nm) = dock::names() else { return Ok(()) };
        if let Ok(h) = OpenFileMappingW(FILE_MAP_READ.0, false, windows::core::PCWSTR(corral_dock_protocol::wide(&nm.shared).as_ptr())) {
            let p = MapViewOfFile(h, FILE_MAP_READ, 0, 0, 0);
            if !p.Value.is_null() {
                let s = &*(p.Value as *const corral_dock_protocol::SharedState);
                let now = windows::Win32::System::SystemInformation::GetTickCount64();
                println!(
                    "version={} hidden_count={} pin_count={} painted_version={} \
                     last_msg={}ms ago last_clip={}ms ago dirty_count={} dirty_full={}",
                    s.version,
                    s.hidden_count,
                    s.pin_count,
                    s.painted_version,
                    now.saturating_sub(s.last_msg_tick),
                    now.saturating_sub(s.last_clip_tick),
                    s.dirty_count,
                    s.dirty_full
                );
                println!("hidden[0..count]={:?}", &s.hidden[..(s.hidden_count as usize).min(4)]);
                println!("last_passthrough={}ms ago", now.saturating_sub(s.last_passthrough_tick));
                println!("pins[0..4]={:?} alive={}", &s.pins[..(s.pin_count as usize).min(4)], dock::alive());
            }
        } else {
            println!("共享内存不存在（Corral 未运行或未初始化钩子）");
        }
    }
    Ok(())
}

fn debug_post(msg: u32, wparam: usize, lparam: isize) -> Result<()> {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW};
    use windows::core::w;
    unsafe {
        match FindWindowW(w!("CorralTrayWindow"), None) {
            Ok(h) => {
                let _ = PostMessageW(Some(h), msg, WPARAM(wparam), LPARAM(lparam));
                println!("已投递调试消息");
            }
            Err(_) => println!("当前没有正在运行的 Corral"),
        }
    }
    Ok(())
}

fn print_help() {
    println!(
        "Corral {} — 桌面图标分组工具\n\
         \n\
         用法: corral [选项]\n\
         \n\
         选项:\n\
           --config <path>   指定配置文件（默认 <程序目录>\\data\\config.json，不可写时回退 %APPDATA%\\Corral\\config.json）\n\
           --settings        打开设置窗口（已有实例运行时直接唤起它的设置页）\n\
           --shot <path>     不启动窗口，把当前配置渲染成 PNG 预览图\n\
           --restore         按配置里的快照还原桌面图标位置后退出\n\
           --dump-icons      只读打印桌面图标真实坐标与围栏归属后退出\n\
           --quit            请求正在运行的 Corral 优雅退出（清理裁剪区域）\n\
           --arrange         按桌面当前排序方式自动重新排列图标后排满左侧（不启动围栏）\n\
           --log             显示运行日志目录与当天日志文件后退出\n\
           -h, --help        显示帮助",
        env!("CORRAL_VERSION")
    );
}

/// 主程序按 GUI 子系统编译（从资源管理器 / 桌面右键菜单启动时不弹黑框控制台）。
/// 从终端（cmd / PowerShell / Git Bash）带参数调用时，把标准输出接回父控制台，
/// 保证 `--help` / `--dump-icons` / `--quit` 这类命令行输出仍然可见。
fn attach_parent_console() {
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, CreateFileW, OPEN_EXISTING,
    };
    use windows::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
        SetStdHandle,
    };
    use windows::core::w;
    unsafe {
        // 父进程已重定向 stdout/stderr（管道、文件）时，继承的句柄本来就有效，不要动它
        let out_ok = GetStdHandle(STD_OUTPUT_HANDLE).is_ok_and(|h| !h.is_invalid());
        let err_ok = GetStdHandle(STD_ERROR_HANDLE).is_ok_and(|h| !h.is_invalid());
        if out_ok && err_ok {
            return;
        }
        if AttachConsole(ATTACH_PARENT_PROCESS).is_err() {
            return;
        }
        if let Ok(h) = CreateFileW(
            w!("CONOUT$"),
            FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        ) {
            if !out_ok {
                let _ = SetStdHandle(STD_OUTPUT_HANDLE, h);
            }
            if !err_ok {
                let _ = SetStdHandle(STD_ERROR_HANDLE, h);
            }
        }
    }
}

fn main() {
    // 提权助手入口（自启开关等）：在初始化日志 / 单实例 / GUI 之前直接处理并退出
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = corral_autostart::handle_elevated_cli(&argv) {
        std::process::exit(code);
    }
    attach_parent_console();
    log::init();
    if let Err(e) = run_main() {
        log_error!("启动/运行失败: {e:#}");
        std::process::exit(1);
    }
}

fn run_main() -> Result<()> {
    let args = parse_args();
    if args.help {
        print_help();
        return Ok(());
    }
    if args.log {
        println!("日志目录: {}", log::log_dir().display());
        println!("当天日志: {}", log::current_log_path().display());
        return Ok(());
    }

    let cfg_path = args.config.clone().unwrap_or_else(Config::default_path);
    log_info!(
        "Corral {} 启动 参数={:?} 配置={}",
        env!("CORRAL_VERSION"),
        std::env::args().skip(1).collect::<Vec<_>>(),
        cfg_path.display()
    );

    // 只读诊断不受单实例限制，可以在 Corral 运行时直接查图标真实坐标
    if args.dump_icons {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
            );
        }
        let cfg = Config::load(&cfg_path);
        let desk = desktop::Desktop::open()?;
        for icon in desk.read_icons_with_lvm().unwrap_or_default() {
            let owner = cfg
                .fences
                .iter()
                .find(|f| f.icons.iter().any(|n| n == &icon.name))
                .map(|f| format!("fence#{}", f.id))
                .unwrap_or_else(|| "-".into());
            println!("{:>2}  {:>6},{:<6}  {:<12}  {}", icon.index, icon.x, icon.y, owner, icon.name);
            if let Some((lx, ly)) = icon.lvm {
                println!("   lvm=({lx},{ly}) diff=({},{})", lx - icon.x, ly - icon.y);
            }
        }
        return Ok(());
    }

    // 只按当前排序整理桌面图标（Corral 被强杀后由 explorer 里的绘制钩子拉起）
    if args.arrange {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
            );
        }
        let desk = desktop::Desktop::open()?;
        let ok = desk.arrange_icons();
        log_info!("--arrange 自动整理桌面图标: {}", if ok { "成功" } else { "跳过/失败" });
        return Ok(());
    }

    // 优雅退出正在运行的实例：让托盘窗口走正常退出流程（清裁剪 region、保存配置）。
    // 绝不能强杀进程 —— 那样会留下 SysListView32 的裁剪 region，桌面图标会被永久挖掉。
    if args.quit {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW, WM_CLOSE};
        use windows::core::w;
        unsafe {
            match FindWindowW(w!("CorralTrayWindow"), None) {
                Ok(h) => {
                    let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
                    println!("已请求 Corral 优雅退出");
                }
                Err(_) => println!("当前没有正在运行的 Corral"),
            }
        }
        return Ok(());
    }

    // 调试：让正在运行的实例模拟悬停 / 拖动（录屏验证用，不产生任何输入事件）
    if args.info {
        return debug_info();
    }
    if let Some(id) = args.hover {        return debug_post(WM_APP_DEBUG_HOVER, id as usize, 0);
    }
    if let Some((id, dx, dy, ms)) = args.nudge {
        return debug_post(
            WM_APP_DEBUG_NUDGE,
            id as usize,
            ((dx as u16 as isize) << 32) | ((dy as u16 as isize) << 16) | (ms as u16 as isize),
        );
    }

    // 单实例锁：开机自启同时挂了 SSO 快路径与登录计划任务兜底，可能同一瞬间各拉起一个进程；
    // 先抢命名互斥量，抢不到的直接退出（带 --settings 的仍唤起已运行实例的设置页）。
    // 锁句柄在进程生命周期内一直持有（故意不主动释放）。
    if args.shot.is_none() && !args.restore {
        use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
        use windows::Win32::System::Threading::CreateMutexW;
        use windows::core::w;
        // 句柄不 CloseHandle：进程存活期间一直持有互斥量
        let _lock = unsafe { CreateMutexW(None, true, w!("Local\\Corral.SingleInstance")) };
        let already = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        if already || another_instance_running() {
            if args.settings {
                if platform::request_open_settings() {
                    println!("已请求正在运行的 Corral 打开设置窗口");
                } else {
                    log_warn!("已经有另一个 Corral 在运行，但未能唤起它的设置窗口；请从托盘菜单打开");
                }
            } else {
                log_info!("已有另一个 Corral 正在启动或运行，本次重复启动直接退出");
            }
            return Ok(());
        }
    }
    if args.settings {
        platform::set_open_settings_on_start();
    }

    // 渲染预览图模式：不创建任何窗口
    if let Some(out) = &args.shot {
        let mut cfg = Config::load(&cfg_path);
        if cfg.fences.is_empty() {
            cfg = Config::first_run(1600, 900);
        }
        render_shot(&cfg, out)?;
        println!("已输出预览图: {}", out.display());
        return Ok(());
    }

    // 旧版自启写在 HKCU\...\Run，登录时会被 Windows 11 延迟队列拖慢（实测约 2 分钟）；
    // 已安装用户启动一次即自动迁移到新的自启机制，无需重装或手工执行命令。
    if let Ok(exe) = std::env::current_exe() {
        match corral_autostart::migrate_legacy_run(&exe, &cfg_path) {
            Ok(true) => log_info!("已将旧版开机自启迁移到 Explorer 启动加载项 / 登录时计划任务"),
            Ok(false) => {}
            Err(e) => log_warn!("迁移旧版开机自启失败，保留原启动项: {e}"),
        }
    }

    platform::set_dpi_awareness();
    // Shell 图标接口（IFolderView）要求 STA
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        );
    }
    // 兼容性冲突检测要遍历 explorer 进程的模块快照，开机瞬间可能拖慢桌面接管；
    // 它只写日志不弹窗，放到后台晚一拍跑，不占启动关键路径。
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(2));
        warn_if_conflict_app_running();
    });

    // 还原桌面图标模式：按快照写回位置后退出
    if args.restore {
        let cfg = Config::load(&cfg_path);
        let Some(backup) = cfg.desktop_backup.as_ref() else {
            log_warn!("配置里没有桌面图标快照，无需还原");
            return Ok(());
        };
        let desk = desktop::Desktop::open()?;
        let saved_flags = cfg.desktop_folder_flags.unwrap_or(0);
        // 自动排列 / 对齐网格开着时 Explorer 会忽略图标坐标，先关掉才能把图标摆回原位
        let (orig_flags, _) = desk.ensure_free_positioning(saved_flags);
        let actual = desk.read_icons().unwrap_or_default();
        let moves: Vec<(i32, i32, i32)> = backup
            .iter()
            .filter_map(|b| actual.iter().find(|i| i.name == b.name).map(|ic| (ic.index, b.x, b.y)))
            .collect();
        let n = moves.len();
        desk.apply_moves(&moves);
        // 还原桌面时把接管期间关掉的「自动排列 / 对齐网格」也还原回用户原设置
        let restored = desk.restore_folder_flags(orig_flags);
        let mut cfg2 = cfg.clone();
        for f in &mut cfg2.fences {
            f.icons.clear();
        }
        cfg2.desktop_folder_flags = if restored {
            None
        } else {
            (orig_flags != 0).then_some(orig_flags)
        };
        cfg2.save(&cfg_path)?;
        println!("已还原 {n} 个桌面图标到接管前的位置");
        return Ok(());
    }

    let (sw, sh) = platform::screen_size();

    let existed = cfg_path.exists();
    let mut cfg = Config::load(&cfg_path);
    if !existed {
        cfg = Config::first_run(sw, sh);
    }

    let desk = match open_desktop_with_retry() {
        Ok(d) => {
            log_info!(
                "桌面图标层已连接：host_origin={:?} lv_origin={:?} spacing={:?}",
                d.host_origin, d.lv_origin, d.spacing
            );
            // 桌面的「自动排列图标 / 将图标与网格对齐」必须关掉：
            // 否则 SelectAndPositionItems 照样返回成功但坐标被 Explorer 弹回网格，图标永远进不了围栏
            let saved_flags = cfg.desktop_folder_flags.unwrap_or(0);
            let (orig_flags, ok) = d.ensure_free_positioning(saved_flags);
            if orig_flags != saved_flags {
                cfg.desktop_folder_flags = (orig_flags != 0).then_some(orig_flags);
                if let Err(e) = cfg.save(&cfg_path) {
                    log_warn!("保存桌面视图标志失败: {e:#}");
                }
            }
            if !ok {
                log_warn!("未能关闭桌面自动排列 / 对齐网格，图标位置可能被 Explorer 重置");
            }
            Some(d)
        }
        Err(e) => {
            log_warn!("未连接桌面图标层（{e:#}），以纯窗口模式运行");
            None
        }
    };

    let wallpaper = if desk.is_some() {
        // 壁纸按虚拟屏生成（所有显示器并集，含副屏负原点）：副屏 / 不同分辨率的围栏都能采到正确背景
        let (vx, vy, vw, vh) = platform::virtual_screen();
        Some(wallpaper::Wallpaper::load(vx, vy, vw.max(1) as usize, vh.max(1) as usize))
    } else {
        None
    };
    let env = platform::capture_screen_env();
    let mut app = app::App::new(cfg, cfg_path, desk, wallpaper, env);
    // 平台层注入动画定时器与异步桌面 I/O 回调，App 不直接依赖 platform
    app.on_need_anim_timer = Some(platform::request_anim_timer);
    app.on_apply_moves = Some(platform::apply_moves_async);
    app.on_clear_pin_group = Some(platform::clear_pin_group_settled);
    app::init(app);
    {
        // 首次接管：分配归属、备份原始布局、把图标排进围栏
        let _ = app::app().borrow_mut().sync_icons(true, None);
    }
    let r = platform::run();
    if let Err(e) = &r {
        log_error!("主循环异常退出: {e:#}");
    }
    log_info!("Corral 退出");
    r
}

/// 启动时桌面图标层偶发未就绪（开机自启 / 登出重登早于 Explorer 桌面视图创建）：以 100ms 粒度重试约 3 秒；
/// 仍失败则进入纯窗口模式，由主循环里的延迟接入重试定时器在 Explorer 就绪后自动接管。
fn open_desktop_with_retry() -> Result<desktop::Desktop> {
    let mut last_err = None;
    for attempt in 0..30 {
        match desktop::Desktop::open() {
            Ok(d) => return Ok(d),
            Err(e) => {
                if attempt == 0 {
                    log_warn!("桌面图标层暂未就绪，等待 Explorer 准备桌面视图…（{e:#}）");
                }
                last_err = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("桌面图标层未就绪")))
}

/// 是否已有 Corral 实例在跑：挂载态下围栏窗口是 Progman 的子窗口，FindWindow 找不到，
/// 所以同时查顶层隐藏的托盘窗口类。
fn another_instance_running() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::FindWindowW;
    use windows::core::w;
    unsafe {
        FindWindowW(w!("CorralFenceWindow"), None).is_ok()
            || FindWindowW(w!("CorralTrayWindow"), None).is_ok()
    }
}

/// 检测是否有其他桌面分区软件正在接管桌面图标：两者都会接管图标位置，同时运行必然互相打架。
///
/// 这类软件不靠独立进程干活：它把 DLL 注入 explorer.exe，在 explorer 进程内部管理图标位置
/// （还会拦截其它程序的写入并立刻改回去）。所以只查同名进程不够，必须同时检查
/// explorer.exe 已加载的模块。
fn warn_if_conflict_app_running() -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW, Module32NextW, PROCESSENTRY32W,
        Process32FirstW, Process32NextW, TH32CS_SNAPMODULE, TH32CS_SNAPMODULE32, TH32CS_SNAPPROCESS,
    };
    // 仅用于兼容性检测的第三方软件进程 / 模块 / 注册表标识（发现冲突时提示用户退出即可）
    let mut fg_process = false;
    let mut injected = false;
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return false;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut explorers = Vec::new();
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                if name.eq_ignore_ascii_case("Fences.exe") {
                    fg_process = true;
                } else if name.eq_ignore_ascii_case("explorer.exe") {
                    explorers.push(entry.th32ProcessID);
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);

        for pid in explorers {
            let Ok(msnap) = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid) else {
                continue;
            };
            let mut me = MODULEENTRY32W {
                dwSize: std::mem::size_of::<MODULEENTRY32W>() as u32,
                ..Default::default()
            };
            if Module32FirstW(msnap, &mut me).is_ok() {
                loop {
                    let len = me.szModule.iter().position(|&c| c == 0).unwrap_or(0);
                    let mname = String::from_utf16_lossy(&me.szModule[..len]).to_ascii_lowercase();
                    if mname.contains("fences") || mname.starts_with("desktopdock") {
                        injected = true;
                        break;
                    }
                    if Module32NextW(msnap, &mut me).is_err() {
                        break;
                    }
                }
            }
            let _ = CloseHandle(msnap);
            if injected {
                break;
            }
        }
    }
    // 已被用户禁用时（其注册表开关写 Disabled=1）：
    // 这时它的 DLL 仍可能作为 shell 扩展留在 explorer 里，但不再接管桌面，不算冲突。
    if conflict_app_disabled() {
        return false;
    }
    if injected || fg_process {
        log_warn!(
            "检测到其他桌面分区软件正在接管桌面图标（{}）。两者不能同时生效，请先关闭或禁用该软件再使用 Corral。",
            if injected { "已注入 explorer.exe" } else { "桌面分区软件进程在运行" }
        );
    }
    injected || fg_process
}

/// 检查冲突软件是否处于停用状态（其注册表 Disabled 值 == 1）
fn conflict_app_disabled() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::w;
    unsafe {
        let mut v: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        let ok = RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Stardock\\Fences"),
            w!("Disabled"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut std::ffi::c_void),
            Some(&mut size),
        );
        ok.is_ok() && v == 1
    }
}

/// 把配置里的所有围栏合成到一张带渐变背景的画布上，用于验证渲染效果
fn render_shot(cfg: &Config, out: &PathBuf) -> Result<()> {
    let mut cw: usize = 860;
    let mut ch: usize = 560;
    for f in &cfg.fences {
        cw = cw.max((f.x + f.w + SHADOW_PAD + 40).max(0) as usize);
        ch = ch.max((f.y + f.display_h() + SHADOW_PAD + 40).max(0) as usize);
    }

    // 模拟桌面壁纸：深蓝 → 灰蓝 的斜向渐变
    let mut canvas = vec![0u32; cw * ch];
    for y in 0..ch {
        for x in 0..cw {
            let t = ((x as f32 / cw as f32) * 0.35 + (y as f32 / ch as f32) * 0.65).clamp(0.0, 1.0);
            let r = (22.0 + (60.0 - 22.0) * t) as u32;
            let g = (30.0 + (84.0 - 30.0) * t) as u32;
            let b = (48.0 + (116.0 - 48.0) * t) as u32;
            canvas[y * cw + x] = 0xFF00_0000 | (r << 16) | (g << 8) | b;
        }
    }

    for f in &cfg.fences {
        let frame = paint::render_fence(f, &cfg.settings);
        paint::blit_over(
            &mut canvas,
            cw,
            ch,
            &frame.data,
            frame.w,
            frame.h,
            f.x - SHADOW_PAD,
            f.y - SHADOW_PAD,
        );
    }

    let mut rgb = Vec::with_capacity(cw * ch * 3);
    for px in &canvas {
        rgb.push(((px >> 16) & 0xFF) as u8);
        rgb.push(((px >> 8) & 0xFF) as u8);
        rgb.push((px & 0xFF) as u8);
    }
    image::save_buffer(
        out,
        &rgb,
        cw as u32,
        ch as u32,
        image::ExtendedColorType::Rgb8,
    )
    .with_context(|| format!("保存预览图失败: {}", out.display()))?;
    Ok(())
}
