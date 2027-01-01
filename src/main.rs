#![windows_subsystem = "windows"]

#[macro_use]
mod log;
mod app;
mod config;
mod desktop;
mod diag;
mod dock;
mod monitors;
mod net;
mod paint;
mod paths;
mod platform;
mod text;
mod wallpaper;

use anyhow::Result;
use config::Config;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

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
    /// 调试：模拟鼠标悬停在围栏标题栏上（0 = 移开），用于验证标题栏悬停控件显示 / 隐藏
    hover_title: Option<u32>,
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
        hover_title: None,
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
            "--hover-title" => {
                args.hover_title = num(argv.get(i + 1)).map(|v| v as u32);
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
    startup_mark("main 入口");
    // 提权助手入口（自启开关等）：在初始化日志 / 单实例 / GUI 之前直接处理并退出
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = corral_autostart::handle_elevated_cli(&argv) {
        std::process::exit(code);
    }
    attach_parent_console();
    log::init();
    startup_mark("日志就绪");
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
        "Corral {} 启动（进程创建后 {}ms）参数={:?} 配置={}",
        env!("CORRAL_VERSION"),
        ms_since_process_start(),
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
        return diag::debug_info();
    }
    if let Some(id) = args.hover {
        return diag::debug_post(diag::WM_APP_DEBUG_HOVER, id as usize, 0);
    }
    if let Some(id) = args.hover_title {
        return diag::debug_post(diag::WM_APP_DEBUG_HOVER_TITLE, id as usize, 0);
    }
    if let Some((id, dx, dy, ms)) = args.nudge {
        return diag::debug_post(
            diag::WM_APP_DEBUG_NUDGE,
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
        diag::render_shot(&cfg, out)?;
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
        diag::warn_if_conflict_app_running();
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
            // 快路径：这里只接管窗口句柄与坐标，Shell 视图接口由后台 desk-io 线程建立，
            // 不阻塞主线程（登录早期 explorer 的 COM 激活可能卡十几秒）
            log_info!(
                "桌面图标层已连接（进程创建后 {}ms）：host_origin={:?} lv_origin={:?} spacing={:?}",
                ms_since_process_start(),
                d.host_origin, d.lv_origin, d.spacing
            );
            startup_mark("桌面连接");
            Some(d)
        }
        Err(e) => {
            log_warn!("未连接桌面图标层（{e:#}），以纯窗口模式运行");
            None
        }
    };

    // 壁纸按虚拟屏在后台线程解码（所有显示器并集，含副屏负原点）：开机冷启动读图 + 大图缩放
    // 可能要几百毫秒甚至更久，不能挡主线程；完成后经 WM_APP_WALLPAPER_READY 交回主线程装进 App
    if desk.is_some() {
        let (vx, vy, vw, vh) = platform::virtual_screen();
        wallpaper::load_async(vx, vy, vw.max(1) as usize, vh.max(1) as usize);
    }
    startup_mark("壁纸派发");
    let env = platform::capture_screen_env();
    let mut app = app::App::new(cfg, cfg_path, desk, None, env);
    startup_mark("状态就绪");
    // 平台层注入动画定时器与异步桌面 I/O 回调，App 不直接依赖 platform
    app.on_need_anim_timer = Some(platform::request_anim_timer);
    app.on_apply_moves = Some(platform::apply_moves_async);
    app.on_clear_pin_group = Some(platform::clear_pin_group_settled);
    app::init(app);
    // 首次接管（分配归属、备份原始布局、把图标排进围栏）不在主线程同步做：
    // 由 `platform::run` 建好窗口 / 共享内存 / 后台 desk-io 线程后异步发起，
    // 主线程不再卡在 explorer 的跨进程读写上。
    let r = platform::run();
    if let Err(e) = &r {
        log_error!("主循环异常退出: {e:#}");
    }
    log_info!("Corral 退出");
    r
}

/// 启动各阶段的时间戳（自进程创建起的毫秒数）：主流程进入消息循环前拼成一行日志，
/// 下次开机看这一行就知道慢在哪一步（loader / 桌面连接 / 壁纸 / 面板 …）。
static START_STAGES: Mutex<Vec<(&'static str, u64)>> = Mutex::new(Vec::new());
static START_STAGES_LOGGED: AtomicBool = AtomicBool::new(false);

/// 记录一个启动阶段（可在日志初始化之前调用：只写内存）
pub(crate) fn startup_mark(label: &'static str) {
    if let Ok(mut v) = START_STAGES.lock() {
        v.push((label, ms_since_process_start()));
    }
}

/// 把已记录的阶段拼成一行「标签 累计ms(+增量)」输出（只打一次）
pub(crate) fn startup_stages_log() {
    if START_STAGES_LOGGED.swap(true, Ordering::AcqRel) {
        return;
    }
    let Ok(mut v) = START_STAGES.lock() else { return };
    if v.is_empty() {
        return;
    }
    let mut text = String::new();
    let mut prev = 0u64;
    for (label, t) in v.drain(..) {
        let delta = t.saturating_sub(prev);
        prev = t;
        if !text.is_empty() {
            text.push_str(" → ");
        }
        text.push_str(&format!("{label} {t}ms(+{delta})"));
    }
    log_info!("启动阶段（自进程创建起）：{text}");
}

/// 进程创建至今的毫秒数（FILETIME 同为 UTC 100ns 刻度，直接相减）。
/// 只用于启动日志：开机时从进程创建到第一行日志 / 桌面接通各花了多久一眼可见。
fn ms_since_process_start() -> u64 {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    unsafe {
        let (mut c, mut e, mut k, mut u) = Default::default();
        let _ = GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u);
        let now = GetSystemTimeAsFileTime();
        let to_u64 = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
        to_u64(now).saturating_sub(to_u64(c)) / 10_000
    }
}

/// 启动时桌面图标层偶发未就绪（开机自启 / 登出重登早于 Explorer 桌面视图创建）：以 100ms 粒度重试约 3 秒；
/// 仍失败则进入纯窗口模式，由主循环里的延迟接入重试定时器在 Explorer 就绪后自动接管。
/// 走 `open_lazy` 快路径：只拿窗口句柄 / 坐标，不在主线程做 Shell COM 激活。
fn open_desktop_with_retry() -> Result<desktop::Desktop> {
    let mut last_err = None;
    for attempt in 0..30 {
        match desktop::Desktop::open_lazy() {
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
