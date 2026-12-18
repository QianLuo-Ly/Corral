//! 与注入 explorer.exe 的 `corral_dock.dll` 对接：注入、共享裁剪状态、重绘请求与回执。
//!
//! 这是 Fences 式 DrawHooks 的 Corral 侧：面板每推进一帧，把「图标应该被面板盖住的区域」
//! 与「钉住的图标位置」写进命名共享内存并通知 explorer 里的钩子，由它在图标的绘制回调里
//! 逐项裁剪。图标位置在拖动期间完全不动，出现/消失与面板动画逐帧同步。
//!
//! 协议（详见 `corral_dock_protocol::SharedState`）：
//! - 共享状态在 `version`（seqlock：奇数 = 写入中，偶数 = 稳定）保护下整体写入；
//! - `request_redraw` 把脏区累积进待画列表、写进共享内存并 `PostMessage(msg, 0)`；
//! - 钩子画完把「实际画完的版本」回执给托盘窗口（`ack_msg`），这里据此清掉已确认的脏区、
//!   并放行等到该版本的「延后面板几何」（见 `platform::render::apply_deferred`）。
//! - 钩子画完回执之前，后续帧的新脏区继续累积（最多 `MAX_DIRTY` 块，超了整屏重画）；
//!   即使版本没变、只是脏区变了，也会重新通知，绝不吞请求。

use anyhow::{Context, Result, anyhow};
use corral_dock_protocol::{
    IMG_BASE, MAGIC, MAX_DIRTY, MAX_KEEP, MAX_PANELS, MAX_PINS, MAX_RECTS, PanelDraw, SharedState, names_for, wide,
};
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::time::Instant;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM, RECT, WPARAM};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE,
    MapViewOfFile, VirtualAllocEx, VirtualFreeEx,
};
use windows::Win32::System::Diagnostics::Debug::WriteProcessMemory;
use windows::Win32::System::Threading::{
    CreateRemoteThread, GetCurrentProcessId, GetExitCodeThread, OpenProcess, WaitForSingleObject,
    PROCESS_CREATE_THREAD, PROCESS_QUERY_INFORMATION, PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetWindowThreadProcessId, HWND_MESSAGE, IsWindow, PostMessageW,
    RegisterWindowMessageW,
};

/// 每个围栏面板在共享图像区里的固定槽位大小
const SLOT_BYTES: usize = corral_dock_protocol::IMG_REGION_BYTES / MAX_PANELS;
/// 每个槽位等长缓冲数：2 个壁纸背景缓冲 + 3 个面板帧缓冲（三缓冲环形）
const BUF_COUNT: usize = 5;
/// 面板帧缓冲个数：环形轮换，绝不覆盖最近两帧用过的缓冲
const IMG_BUFS: usize = 3;
const BUF_CAP: usize = SLOT_BYTES / BUF_COUNT;

/// 一个围栏面板在共享内存里的发布状态（按槽位下标排列，`id == 0` 表示空闲）
#[derive(Clone, Copy)]
struct PanelSlot {
    id: u32,
    /// 面板帧写入计数（奇偶决定写哪个帧缓冲，交替写入避免正在绘制的帧被覆盖）
    seq: u32,
    bg_seq: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    vis_h: i32,
    bg_off: u32,
    img_off: u32,
    drawn: bool,
}

impl PanelSlot {
    const EMPTY: PanelSlot = PanelSlot {
        id: 0,
        seq: 0,
        bg_seq: 0,
        x: 0,
        y: 0,
        w: 0,
        h: 0,
        vis_h: 0,
        bg_off: 0,
        img_off: 0,
        drawn: false,
    };
}

struct Dock {
    shared: *mut SharedState,
    /// 共享内存版本号（偶数；每次整体写入 +2）
    version: u32,
    msg: u32,
    /// 上次注入尝试时刻（explorer 重启后按需重注，限频）
    last_inject: Option<Instant>,
    /// 连续注入失败次数（指数退避，避免 explorer 不可注入时每 3 秒反复尝试）
    inject_fails: u32,
    /// 上次输出注入失败日志的时刻（同一错误最多每分钟一条，防止日志膨胀）
    last_fail_log: Option<Instant>,
    /// explorer 里的绘制钩子当前是否可用（不可用时 Corral 退回 region 裁剪老路径 / 窗口自绘面板）
    active: bool,
    /// 当前提交给钩子的隐藏矩形与钉住项（内容变化才整体重写）
    hidden: Vec<(i32, i32, i32, i32)>,
    pins: Vec<(i32, i32, i32)>,
    /// 归属图标项索引（允许画在面板之上的图标）
    keep: Vec<u32>,
    /// 围栏图标格子宽高（像素）：钩子用它把归属图标的长标签裁剪在格子内
    cell_w: i32,
    cell_h: i32,
    /// 上一次提交的钉子（重绘时把它们的旧位置一并算进脏矩形）
    prev_pins: Vec<(i32, i32, i32)>,
    /// 尚未被钩子确认画完的脏区（屏幕坐标，累积）
    pending_dirty: Vec<RECT>,
    /// 需要整张列表重画
    pending_full: bool,
    /// 自上次写入共享内存以来又有新的脏区需要通知钩子
    need_post: bool,
    /// 钩子最近一次回执「已画完」的版本号
    painted: u32,
    /// 「已重绘」回执消息 id
    ack: u32,
    /// 已发布图像、等待钩子画完的面板帧数量（用于避免覆盖正在绘制的双缓冲）
    panel_inflight: u32,
    /// 最近一次发布面板图像的时刻：钩子失联导致迟迟没有回执时，用它兜底解除 panel_busy
    last_panel_at: Option<Instant>,
    /// 最近一次面板帧发布预期对应的共享版本
    last_panel_ver: u32,
    panels: [PanelSlot; MAX_PANELS],
}

// SAFETY: 共享内存视图在进程存活期间始终有效；Dock 只在主线程访问
unsafe impl Send for Dock {}

static DOCK: Mutex<Option<Dock>> = Mutex::new(None);

/// 后台注入线程正在进行（避免主线程等待远程 LoadLibraryW / 重复起线程）
static INJECTING: AtomicBool = AtomicBool::new(false);
/// 绘制钩子刚刚从不可用变为可用：主循环需要把面板 / 裁剪 / 归属重新完整发布一次
static NEED_REPUBLISH: AtomicBool = AtomicBool::new(false);
/// 后台注入失败日志限频（同一错误最多每分钟一条）
static INJECT_FAIL_LOG: Mutex<Option<Instant>> = Mutex::new(None);

/// 桌面图标列表客户区原点缓存（App 正被借用时也能用）
static LAST_LV_ORIGIN: Mutex<(i32, i32)> = Mutex::new((0, 0));
/// 图标格子尺寸缓存（同上）
static LAST_CELL: Mutex<(i32, i32)> = Mutex::new((76, 100));

/// 源 DLL：默认是程序同目录的 `corral_dock.dll`；环境变量 `CORRAL_DOCK_DLL` 可指定别的文件
fn dll_source() -> Result<std::path::PathBuf> {
    if let Some(p) = std::env::var_os("CORRAL_DOCK_DLL").filter(|p| !p.is_empty()) {
        return Ok(std::path::PathBuf::from(p));
    }
    let exe = std::env::current_exe().context("取不到自身路径")?;
    let dir = exe.parent().ok_or_else(|| anyhow!("自身路径没有父目录"))?;
    Ok(dir.join("corral_dock.dll"))
}

/// explorer 对已经加载过的 DLL 路径会直接复用旧模块（`LoadLibraryW` 不会重新读文件），
/// 所以升级程序后如果还按固定文件名 `corral_dock.dll` 注入，新代码永远进不了正在运行的
/// explorer，直到用户重启 explorer 才生效。这里把源 DLL 按内容哈希复制到
/// `%LOCALAPPDATA%\Corral\dock\corral_dock_<hash>.dll` 再注入：每次构建文件名不同，
/// explorer 必然加载新模块；旧模块的共享内存心跳过期后自动变成惰性（不再裁剪/绘制）。
fn dll_path() -> Result<std::path::PathBuf> {
    static CACHED: std::sync::OnceLock<std::result::Result<std::path::PathBuf, String>> =
        std::sync::OnceLock::new();
    match CACHED.get_or_init(|| materialize_dll().map_err(|e| format!("{e:#}"))) {
        Ok(p) => Ok(p.clone()),
        Err(e) => Err(anyhow!("{e}")),
    }
}

fn materialize_dll() -> Result<std::path::PathBuf> {
    let src = dll_source()?;
    let bytes = std::fs::read(&src).with_context(|| format!("读取 {}", src.display()))?;
    // FNV-1a 64 内容指纹（不引入额外依赖）
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in &bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    let tag = format!("{:012x}", h & 0xffff_ffff_ffff);
    let base = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("CorralLocal"));
    let dir = base.join("Corral").join("dock");
    std::fs::create_dir_all(&dir).with_context(|| format!("创建 {}", dir.display()))?;
    let dst = dir.join(format!("corral_dock_{tag}.dll"));
    let same = std::fs::read(&dst).map(|b| b == bytes).unwrap_or(false);
    if !same {
        let tmp = dir.join(format!("corral_dock_{tag}.dll.tmp"));
        std::fs::write(&tmp, &bytes).with_context(|| format!("写入 {}", tmp.display()))?;
        if let Err(e) = std::fs::rename(&tmp, &dst) {
            let _ = std::fs::remove_file(&tmp);
            // 目标已存在但读不到（极少见）：直接退回源文件，至少行为正确
            if !dst.exists() {
                return Err(anyhow!("缓存绘制钩子失败（{e}）"));
            }
        }
    }
    // 清理旧缓存与遗留临时文件；正在被 explorer 加载的旧 DLL 删不掉，忽略错误（下次重启后会被清）
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p == dst {
                continue;
            }
            let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
            let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if ext == "dll" || (ext == "tmp" && name.starts_with("corral_dock_")) {
                let _ = std::fs::remove_file(&p);
            }
        }
    }
    Ok(dst)
}

/// 各类共享名字（与 DLL 内部按文件名推导的一致）
pub fn names() -> Option<corral_dock_protocol::Names> {
    let path = dll_path().ok()?;
    let stem = path.file_stem()?.to_string_lossy().to_string();
    Some(names_for(&stem))
}

/// explorer 里钩子 DLL 的消息窗口；不属于 explorer 进程的（不可能出现）不算
unsafe fn dll_window() -> Option<HWND> {
    unsafe {
        let h = FindWindowExW(Some(HWND_MESSAGE), None, PCWSTR(wide(&names()?.wnd).as_ptr()), None).ok()?;
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        let mut lvpid = 0u32;
        GetWindowThreadProcessId(explorer_listview()?, Some(&mut lvpid));
        (pid == lvpid).then_some(h)
    }
}

fn explorer_listview() -> Option<HWND> {
    if let Some(a) = crate::app::try_app() {
        if let Ok(a) = a.try_borrow() {
            if let Some(d) = a.desk.as_ref() {
                // Explorer 重启后旧桌面 ListView 已销毁：校验有效性，否则注入会一直拿失效句柄空转
                if unsafe { IsWindow(Some(d.lv)).as_bool() } {
                    return Some(d.lv);
                }
            }
        }
    }
    // 诊断进程（--dock-info）里没有 App：或者桌面已经换代，直接按窗口层级找
    unsafe {
        let pm = FindWindowExW(None, None, w!("Progman"), None).ok()?;
        let dv = FindWindowExW(Some(pm), None, w!("SHELLDLL_DefView"), None).ok()?;
        FindWindowExW(Some(dv), None, w!("SysListView32"), None).ok()
    }
}

/// Explorer 重启（旧 explorer 进程里的钩子随之消失）后重置对接状态：
/// 清掉旧裁剪 / 钉子 / 面板 / 脏区与注入退避，等新 explorer 加载 DLL 后按正常激活流程重新发布。
pub fn reset_after_explorer_restart() {
    if let Ok(mut guard) = DOCK.lock() {
        if let Some(d) = guard.as_mut() {
            d.active = false;
            d.hidden.clear();
            d.pins.clear();
            d.keep.clear();
            d.prev_pins.clear();
            d.pending_dirty.clear();
            d.pending_full = false;
            d.need_post = false;
            d.panel_inflight = 0;
            d.last_inject = None;
            d.inject_fails = 0;
            d.last_fail_log = None;
            d.painted = d.version;
            d.last_panel_ver = d.version;
            d.panels = [PanelSlot::EMPTY; MAX_PANELS];
            unsafe {
                if !d.shared.is_null() {
                    (*d.shared).owner_pid = GetCurrentProcessId();
                    (*d.shared).hidden_count = 0;
                    (*d.shared).pin_count = 0;
                    (*d.shared).keep_count = 0;
                    (*d.shared).panel_count = 0;
                    (*d.shared).dirty_count = 0;
                    (*d.shared).dirty_full = 0;
                    std::ptr::write_volatile(&mut (*d.shared).version, d.version);
                }
            }
        }
    }
    NEED_REPUBLISH.store(false, Ordering::Release);
}

/// 打开（没有就创建）共享内存并清零残留状态
pub fn init() {
    if DOCK.lock().ok().is_some_and(|g| g.is_some()) {
        return;
    }
    unsafe {
        let size = corral_dock_protocol::SHARED_TOTAL as u32;
        let Some(nm) = names() else { return };
        let shared_name = wide(&nm.shared);
        let map = match CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0, size, PCWSTR(shared_name.as_ptr())) {
            Ok(h) => h,
            Err(e) => {
                log_error!("绘制钩子共享内存创建失败: {e}");
                return;
            }
        };
        let p = MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, 0);
        if p.Value.is_null() {
            let _ = CloseHandle(map);
            log_error!("绘制钩子共享内存映射失败");
            return;
        }
        // 注意：map 句柄故意保留到进程退出（唯一一个），命名映射对象必须有句柄持有，
        // 否则 Corral 退出后新实例按同名重建可能拿到另一个映射，而 explorer 里的钩子还映射着旧对象
        let shared = p.Value as *mut SharedState;
        // 版本号接着上次的值往下数：Corral 重启后若从 0 重数，可能正好撞上钩子缓存的旧版本号
        let old_version = (*shared).magic == MAGIC;
        let mut version = if old_version { ((*shared).version / 2) * 2 + 2 } else { 2 };
        if version < 2 {
            version = 2;
        }
        // 上一个实例（崩溃/被强杀）可能留下裁剪 / 钉子 / 脏区 / 面板：新实例一开始就把头部整体清空
        // （只清头部，不清 1GB 图像区：那些页面按需提交，且没有描述符指向它们）
        std::ptr::write_bytes(shared as *mut u8, 0, std::mem::size_of::<SharedState>());
        (*shared).magic = MAGIC;
        // 记录写入方 PID：钩子据此在 Corral 被强杀/停止后自动清理残留（面板像素、裁剪、定格浮窗）
        (*shared).owner_pid = GetCurrentProcessId();
        // 记录可执行文件路径：被强杀/IDE 停止后钩子拉起 `corral --arrange` 自动整理桌面图标
        if let Ok(exe) = std::env::current_exe() {
            let w: Vec<u16> = exe
                .as_os_str()
                .to_string_lossy()
                .encode_utf16()
                .take(259)
                .collect();
            let dst = &mut (*shared).owner_exe;
            dst[..w.len()].copy_from_slice(&w);
        }
        std::ptr::write_volatile(&mut (*shared).version, version);
        let msg = RegisterWindowMessageW(PCWSTR(wide(&nm.msg).as_ptr()));
        let ack = RegisterWindowMessageW(PCWSTR(wide(&nm.ack).as_ptr()));
        // 缓存桌面图标层几何（之后在 App 被借用时也能算出正确的坐标 / 包围盒）
        if let Some(a) = crate::app::try_app() {
            if let Ok(a) = a.try_borrow() {
                if let Ok(mut c) = LAST_CELL.lock() {
                    *c = (
                        a.cell_w.max(a.fence_cell_w).max(1),
                        a.cell_h.max(a.fence_cell_h).max(1),
                    );
                }
                if let Some(d) = a.desk.as_ref() {
                    if let Ok(mut o) = LAST_LV_ORIGIN.lock() {
                        *o = d.lv_origin;
                    }
                }
            }
        }
        if let Ok(mut d) = DOCK.lock() {
            *d = Some(Dock {
                shared,
                version,
                msg,
                last_inject: None,
                inject_fails: 0,
                last_fail_log: None,
                active: false,
                hidden: Vec::new(),
                pins: Vec::new(),
                keep: Vec::new(),
                cell_w: 0,
                cell_h: 0,
                prev_pins: Vec::new(),
                pending_dirty: Vec::new(),
                pending_full: false,
                need_post: false,
                painted: version,
                ack,
                panel_inflight: 0,
                last_panel_at: None,
                last_panel_ver: version,
                panels: [PanelSlot::EMPTY; MAX_PANELS],
            });
        }
    }
}

/// 把 DLL 注入 explorer.exe（与 Fences 的 DesktopDock64.dll 同一手法：远程 LoadLibraryW）
unsafe fn inject(pid: u32) -> Result<()> {
    unsafe {
        let path = dll_path()?;
        if !path.exists() {
            return Err(anyhow!("找不到 {}", path.display()));
        }
        let wide: Vec<u16> = path
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let hproc = OpenProcess(
            PROCESS_CREATE_THREAD | PROCESS_VM_OPERATION | PROCESS_VM_WRITE | PROCESS_VM_READ | PROCESS_QUERY_INFORMATION,
            false,
            pid,
        )
        .map_err(|e| anyhow!("OpenProcess(explorer) 失败: {e}"))?;
        let result = inject_into(hproc, &wide);
        let _ = CloseHandle(hproc);
        result
    }
}

unsafe fn inject_into(hproc: HANDLE, wide: &[u16]) -> Result<()> {
    unsafe {
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::System::LibraryLoader::GetProcAddress;
        // kernel32 在同位数进程里地址一致：把本进程的 LoadLibraryW 地址交给 explorer 的远程线程调用
        let k32 = GetModuleHandleW(windows::core::w!("kernel32.dll"))?;
        let load = GetProcAddress(k32, windows::core::s!("LoadLibraryW"))
            .ok_or_else(|| anyhow!("找不到 LoadLibraryW"))?;
        let n = wide.len() * 2;
        let remote = VirtualAllocEx(hproc, None, n, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
        if remote.is_null() {
            return Err(anyhow!("VirtualAllocEx 失败"));
        }
        let r = WriteProcessMemory(hproc, remote, wide.as_ptr() as *const c_void, n, None);
        if let Err(e) = r {
            let _ = VirtualFreeEx(hproc, remote, 0, MEM_RELEASE);
            return Err(anyhow!("WriteProcessMemory 失败: {e}"));
        }
        let start: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(load);
        let Ok(thread) = CreateRemoteThread(
            hproc,
            None,
            0,
            Some(start),
            Some(remote as *const c_void),
            0,
            None,
        ) else {
            let _ = VirtualFreeEx(hproc, remote, 0, MEM_RELEASE);
            return Err(anyhow!("CreateRemoteThread 失败"));
        };
        let _ = WaitForSingleObject(thread, 3000);
        let mut code = 0u32;
        let _ = GetExitCodeThread(thread, &mut code);
        let _ = CloseHandle(thread);
        let _ = VirtualFreeEx(hproc, remote, 0, MEM_RELEASE);
        if code == 0 {
            return Err(anyhow!("远程 LoadLibraryW 返回 0"));
        }
        Ok(())
    }
}

unsafe fn inject_if_needed(d: &mut Dock) -> bool {
    unsafe {
        if dll_window().is_some() {
            if !d.active {
                d.active = true;
                NEED_REPUBLISH.store(true, Ordering::Release);
            }
            d.inject_fails = 0;
            d.last_fail_log = None;
            return true;
        }
        d.active = false;
        // 注入放到后台线程：explorer 首次加载新 DLL 可能被杀毒扫描拖慢几百毫秒甚至数秒，
        // 绝不能卡住主线程（否则启动阶段鼠标钩子/窗口创建被拖后，用户一开始操作就落在降级渲染上）
        if INJECTING.load(Ordering::Acquire) {
            return false;
        }
        let now = Instant::now();
        // 连续失败时指数退避（1/2/4/8s），不让注入失败拖慢主循环、也避免无意义地反复 OpenProcess
        let backoff_secs = match d.inject_fails {
            0 => 1,
            1 => 2,
            2 => 4,
            _ => 8,
        };
        if d.last_inject.is_some_and(|t| now.duration_since(t).as_secs() < backoff_secs) {
            return false;
        }
        d.last_inject = Some(now);
        let Some(lv) = explorer_listview() else { return false };
        let mut pid = 0u32;
        GetWindowThreadProcessId(lv, Some(&mut pid));
        if pid == 0 {
            return false;
        }
        d.inject_fails = d.inject_fails.saturating_add(1);
        INJECTING.store(true, Ordering::Release);
        std::thread::spawn(move || {
            let r = inject(pid);
            if let Err(e) = &r {
                let show = match INJECT_FAIL_LOG.lock() {
                    Ok(mut t) => {
                        let show = t.is_none_or(|x| x.elapsed().as_secs() >= 60);
                        if show {
                            *t = Some(Instant::now());
                        }
                        show
                    }
                    Err(_) => true,
                };
                if show {
                    log_error!("注入绘制钩子失败: {e:#}");
                }
            }
            INJECTING.store(false, Ordering::Release);
        });
        false
    }
}

/// 只看绘制钩子是否就绪（不触发注入、不阻塞）：由主循环看门狗每 200ms 调用。
/// 从降级（窗口自绘 / region 裁剪）切到钩子绘制时把 `NEED_REPUBLISH` 置位，由调用方补发全量面板。
pub fn check_ready() -> bool {
    let Ok(mut guard) = DOCK.lock() else { return false };
    let Some(d) = guard.as_mut() else { return false };
    unsafe {
        if dll_window().is_some() {
            if !d.active {
                d.active = true;
                d.inject_fails = 0;
                d.last_fail_log = None;
                NEED_REPUBLISH.store(true, Ordering::Release);
            }
            true
        } else {
            d.active = false;
            false
        }
    }
}

/// 是否刚刚从降级切到钩子绘制（取走标志）
pub fn take_activation() -> bool {
    NEED_REPUBLISH.swap(false, Ordering::AcqRel)
}

/// 把内存视图整体写进共享内存（seqlock：奇数 = 写入中，写完 +1 变偶数）
unsafe fn write_shared(d: &mut Dock) {
    unsafe {
        let s = d.shared;
        std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).version), d.version.wrapping_add(1));
        let hc = d.hidden.len().min(MAX_RECTS);
        std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).hidden_count), hc as u32);
        for i in 0..hc {
            (*s).hidden[i] = [d.hidden[i].0, d.hidden[i].1, d.hidden[i].2, d.hidden[i].3];
        }
        let pc = d.pins.len().min(MAX_PINS);
        std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).pin_count), pc as u32);
        for i in 0..pc {
            (*s).pins[i] = [d.pins[i].0, d.pins[i].1, d.pins[i].2];
        }
        // 脏区：屏幕坐标换算成 ListView 客户区坐标
        let (ox, oy) = lv_origin();
        let full = d.pending_full || d.pending_dirty.len() > MAX_DIRTY;
        let mut cnt = 0usize;
        if !full {
            for r in &d.pending_dirty {
                if r.right <= r.left || r.bottom <= r.top {
                    continue;
                }
                (*s).dirty[cnt] = [r.left - ox, r.top - oy, r.right - ox, r.bottom - oy];
                cnt += 1;
            }
        }
        std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).dirty_count), if full { 0 } else { cnt as u32 });
        std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).dirty_full), full as u32);
        // 面板描述符：和 hidden / pins / 脏区在同一次版本写入里提交，
        // DLL 的一帧绘制会同时看到同一份状态，面板与图标裁剪永远匹配
        let mut pn = 0usize;
        for slot in &d.panels {
            if slot.id == 0 || !slot.drawn || pn >= MAX_PANELS {
                continue;
            }
            (*s).panels[pn] = PanelDraw {
                id: slot.id,
                flags: 1,
                x: slot.x,
                y: slot.y,
                w: slot.w,
                h: slot.h,
                vis_h: slot.vis_h.clamp(0, slot.h),
                img_off: slot.img_off,
                bd_off: slot.bg_off,
            };
            pn += 1;
        }
        std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).panel_count), pn as u32);
        let kc = d.keep.len().min(MAX_KEEP);
        std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).keep_count), kc as u32);
        for i in 0..kc {
            (*s).keep[i] = d.keep[i];
        }
        (*s).keep_cell_w = d.cell_w;
        (*s).keep_cell_h = d.cell_h;
        (*s).ack_hwnd = ACK_HWND.load(Ordering::Relaxed);
        let nv = d.version.wrapping_add(2) & !1;
        std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).version), nv);
        d.version = nv;
    }
}

/// 往待画脏区里加一块（超过上限就升级为整屏重画）
fn rect_intersects(a: &RECT, b: &RECT) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

fn rect_union(a: RECT, b: RECT) -> RECT {
    RECT {
        left: a.left.min(b.left),
        top: a.top.min(b.top),
        right: a.right.max(b.right),
        bottom: a.bottom.max(b.bottom),
    }
}

fn push_dirty_rect(d: &mut Dock, r: RECT) {
    if r.right <= r.left || r.bottom <= r.top {
        return;
    }
    d.need_post = true;
    if d.pending_full {
        return;
    }
    // 去重 / 合并：和已有待画区域相交（含包含）就合并成并集，避免每帧叠好几块几乎重合的条带。
    // 拖动 / 卷帘每帧都会重复提交相近的条带，只追加不合并的话块数会被撑爆进而退化成整屏重画
    let mut r = r;
    loop {
        match d.pending_dirty.iter().position(|p| rect_intersects(p, &r)) {
            Some(i) => {
                let old = d.pending_dirty.remove(i);
                r = rect_union(old, r);
            }
            None => break,
        }
    }
    d.pending_dirty.push(r);
    if d.pending_dirty.len() > MAX_DIRTY {
        d.pending_full = true;
        d.pending_dirty.clear();
    }
}

fn hidden_rect(r: &(i32, i32, i32, i32)) -> RECT {
    // 稍微外扩几像素，确保被隐藏 / 重新露出的图标边缘都进重绘区
    RECT { left: r.0 - 4, top: r.1 - 4, right: r.0 + r.2 + 4, bottom: r.1 + r.3 + 4 }
}

/// a 减去 b（最多 4 块）
fn rect_sub(a: RECT, b: RECT) -> Vec<RECT> {
    if b.right <= a.left || b.left >= a.right || b.bottom <= a.top || b.top >= a.bottom {
        return vec![a];
    }
    let mut out = Vec::new();
    if b.top > a.top {
        out.push(RECT { left: a.left, top: a.top, right: a.right, bottom: b.top.min(a.bottom) });
    }
    if b.bottom < a.bottom {
        out.push(RECT { left: a.left, top: b.bottom.max(a.top), right: a.right, bottom: a.bottom });
    }
    let t = a.top.max(b.top);
    let bot = a.bottom.min(b.bottom);
    if t < bot {
        if b.left > a.left {
            out.push(RECT { left: a.left, top: t, right: b.left.min(a.right), bottom: bot });
        }
        if b.right < a.right {
            out.push(RECT { left: b.right.max(a.left), top: t, right: a.right, bottom: bot });
        }
    }
    out.into_iter().filter(|r| r.right > r.left && r.bottom > r.top).collect()
}

/// a 减去一组矩形
fn rect_diff(a: RECT, others: &[RECT]) -> Vec<RECT> {
    let mut cur = vec![a];
    for o in others {
        let mut next = Vec::new();
        for r in cur {
            next.extend(rect_sub(r, *o));
        }
        cur = next;
        if cur.is_empty() {
            break;
        }
    }
    cur
}

/// 更新「图标应被盖住的屏幕矩形」，并通知 explorer 里的钩子（红了多少就重画多少）
pub fn set_hidden(hidden: &[(i32, i32, i32, i32)]) {
    publish(Some(hidden), None, None);
}

/// 更新「钉住绘制位置」的图标：(ListView 项索引, 目标客户区 x, 目标客户区 y)。
///
/// 拖动/缩放围栏期间用：真实图标位置先不动，由钩子把它们画在目标位置上，
/// 面板拖到哪图标就跟到哪，不受 Explorer 图标移动补间的影响；松手后一次性提交真实位置
/// 并立刻清空 pins，提交补间期的擦空帧由钩子用拖动末帧截下的定格像素补上。
pub fn set_pins(pins: &[(i32, i32, i32)]) {
    publish(None, Some(pins), None);
}

/// 更新「归属图标」集合：(ListView 项索引) 与围栏格子尺寸（像素，用于把长文件名标签裁在格内）。
/// 面板会盖住不归属任何围栏的桌面图标，这些归属图标必须留在面板之上。
pub fn set_keep(keep: &[u32], cell_w: i32, cell_h: i32) {
    publish(None, None, Some((keep, cell_w, cell_h)));
}

/// 一帧要发布给 DLL 绘制的围栏面板（像素为 0xFFRRGGBB）
pub struct PanelFrame<'a> {
    pub id: u32,
    /// 围栏整块屏幕坐标与尺寸
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    /// 当前面板可见高度（<= h）
    pub vis_h: i32,
    /// 当前面板帧像素（w × vis_h），已合成模糊壁纸 + 半透明面板
    pub frame: &'a [u32],
    /// 面板下方露出的壁纸背景像素（w × h）；只在围栏几何 / 壁纸变化时给一次，其余帧复用上次写入的
    pub bg: Option<&'a [u32]>,
}

/// 把围栏面板帧写进共享图像区，并更新它的绘制描述（真正的共享状态提交由随后的
/// `request_redraw` / `flush` 在同一次版本里完成，保证面板像素、几何、图标裁剪同帧生效）。
/// 返回 false 表示钩子不可用或尺寸超出图像区容量：调用方退回由围栏窗口自己画。
pub fn set_panel(pf: PanelFrame) -> bool {
    let Ok(mut guard) = DOCK.lock() else { return false };
    let Some(d) = guard.as_mut() else { return false };
    unsafe {
        if !inject_if_needed(d) {
            return false;
        }
        let w = pf.w;
        let h = pf.h;
        let vis_h = pf.vis_h.clamp(0, h);
        if w <= 0 || h <= 0 {
            return false;
        }
        let (wu, hu, vu) = (w as usize, h as usize, vis_h as usize);
        if pf.frame.len() != wu * vu {
            return false;
        }
        if wu * hu > BUF_CAP / 4 {
            // 单块面板超过图像区槽位容量（极大围栏）：退回去由窗口自绘
            return false;
        }
        if let Some(bg) = pf.bg {
            if bg.len() != wu * hu {
                return false;
            }
        }
        // 找已有的槽位，没有就占一个空闲槽
        let idx = match d.panels.iter().position(|s| s.id == pf.id) {
            Some(i) => i,
            None => match d.panels.iter().position(|s| s.id == 0) {
                Some(i) => {
                    d.panels[i] = PanelSlot { id: pf.id, ..PanelSlot::EMPTY };
                    i
                }
                None => return false,
            },
        };
        let slot_base = IMG_BASE + idx * SLOT_BYTES;
        let shared_u8 = d.shared as *mut u8;
        let old = d.panels[idx];
        let img_seq = old.seq;
        // 三缓冲环形：即使 Explorer 里有一次非本协议触发的自发重绘（不经过 msg_proc，
        // 不参与回执计数）正拿着两帧前的快照在读像素，新发布的两帧也只会写另两个缓冲，
        // 不会覆盖它正在读的那一份。旧的 2 缓冲下这种自发重绘会读到「旧宽度描述符 +
        // 新宽度像素」，标题文字被斜切撕成一条白线在标题栏空白处闪一下。
        let img_off =
            slot_base + (2 + (img_seq as usize % IMG_BUFS)) * BUF_CAP;
        if vu > 0 {
            let bytes = wu * vu * 4;
            std::ptr::copy_nonoverlapping(pf.frame.as_ptr() as *const u8, shared_u8.add(img_off), bytes);
        }
        let mut bg_off = old.bg_off;
        let mut bg_seq = old.bg_seq;
        if let Some(bg) = pf.bg {
            let off = slot_base + (bg_seq as usize & 1) * BUF_CAP;
            let bytes = wu * hu * 4;
            std::ptr::copy_nonoverlapping(bg.as_ptr() as *const u8, shared_u8.add(off), bytes);
            bg_off = off as u32;
            bg_seq = bg_seq.wrapping_add(1);
        } else if bg_off == 0 {
            return false;
        }
        let slot = &mut d.panels[idx];
        slot.x = pf.x;
        slot.y = pf.y;
        slot.w = w;
        slot.h = h;
        slot.vis_h = vis_h;
        slot.img_off = img_off as u32;
        slot.bg_off = bg_off as u32;
        slot.bg_seq = bg_seq;
        slot.seq = img_seq.wrapping_add(1);
        slot.drawn = true;
        d.panel_inflight = d.panel_inflight.saturating_add(1);
        d.last_panel_at = Some(Instant::now());
        d.last_panel_ver = d.version.wrapping_add(2);
        true
    }
}

/// 移走一个围栏的面板（围栏被删除 / 退出）：把它原来占的区域并入待重绘
pub fn remove_panel(id: u32) {
    let Ok(mut guard) = DOCK.lock() else { return };
    let Some(d) = guard.as_mut() else { return };
    if let Some(i) = d.panels.iter().position(|s| s.id == id) {
        let s = d.panels[i];
        if s.w > 0 && s.h > 0 {
            push_dirty_rect(
                d,
                RECT { left: s.x, top: s.y, right: s.x + s.w, bottom: s.y + s.h },
            );
        }
        d.panels[i] = PanelSlot::EMPTY;
    }
}

/// 清空所有已发布的面板（退出 / 启动清理崩溃残留）
pub fn clear_panels() {
    let Ok(mut guard) = DOCK.lock() else { return };
    let Some(d) = guard.as_mut() else { return };
    for i in 0..MAX_PANELS {
        let s = d.panels[i];
        if s.id != 0 && s.w > 0 && s.h > 0 {
            push_dirty_rect(
                d,
                RECT { left: s.x, top: s.y, right: s.x + s.w, bottom: s.y + s.h },
            );
        }
        d.panels[i] = PanelSlot::EMPTY;
    }
    d.panel_inflight = 0;
}

/// 已发布但还没被钩子确认画完的面板帧数量：动画 / 拖拽每帧推进前据此避免连续覆盖双缓冲。
/// 超过 500ms 没有任何回执（explorer 重启 / 钩子失联）时按不忙处理，绝不能让刷新永久卡死。
pub fn panel_busy() -> bool {
    DOCK.lock()
        .ok()
        .and_then(|g| {
            g.as_ref().map(|d| {
                d.panel_inflight >= 2
                    && d.last_panel_at
                        .map(|t| t.elapsed().as_millis() < 500)
                        .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

/// 把 hidden / pins 写进共享内存（没传的那一项保持上次值）。变化部分自动进待重绘脏区；
/// 这里只更新内存状态，真正的共享写入与通知由随后的 `request_redraw` / `flush` 完成，
/// 这样一帧里的隐藏矩形、面板图像、面板几何总在同一次版本提交里生效。
fn publish(
    hidden: Option<&[(i32, i32, i32, i32)]>,
    pins: Option<&[(i32, i32, i32)]>,
    keep: Option<(&[u32], i32, i32)>,
) {
    let Ok(mut guard) = DOCK.lock() else { return };
    let Some(d) = guard.as_mut() else { return };
    if d.shared.is_null() {
        return;
    }
    let mut changed = false;
    if let Some(h) = hidden {
        if d.hidden != h {
            // 只重画隐藏区的变化部分（新旧矩形的对称差），卷帘每帧只多出 / 收回一条窄带，
            // 不能把整块隐藏区都丢给 explorer 重画——那样一帧就要几十毫秒，动画必卡
            let old: Vec<RECT> = d.hidden.iter().map(hidden_rect).collect();
            let new: Vec<RECT> = h.iter().map(hidden_rect).collect();
            let mut diffs: Vec<RECT> = Vec::new();
            for r in &old {
                diffs.extend(rect_diff(*r, &new));
            }
            for r in &new {
                diffs.extend(rect_diff(*r, &old));
            }
            for rc in diffs {
                push_dirty_rect(d, rc);
            }
            d.hidden = h.to_vec();
            changed = true;
        }
    }
    if let Some(p) = pins {
        if d.pins != *p {
            let old = std::mem::replace(&mut d.prev_pins, d.pins.clone());
            for set in [&old, &p[..]] {
                if let Some(r) = pins_bbox(set) {
                    let mut rr = r;
                    unsafe {
                        let _ = windows::Win32::Graphics::Gdi::InflateRect(&mut rr, 6, 6);
                    }
                    push_dirty_rect(d, rr);
                }
            }
            d.pins = p.to_vec();
            changed = true;
        }
    }
    if let Some((k, cw, ch)) = keep {
        if d.keep != k || d.cell_w != cw || d.cell_h != ch {
            d.keep = k.to_vec();
            d.cell_w = cw;
            d.cell_h = ch;
            changed = true;
            // 归属变化只需要重画「归属状态真正变了的那几个图标」，由调用方
            // （push_visual_clip）按变化的项提交精确脏矩形；这里绝不把整块面板标脏——
            // 否则拖入新图标时整面围栏（连同其它图标）都会被拖进 Explorer 的移动补间重绘里闪一遍。
        }
    }
    let _ = changed;
}

/// 需要重绘的范围
pub enum Dirty {
    /// 整个桌面图标列表（退出 / 清理时用）
    Full,
    /// 只重绘这几块屏幕矩形
    Rects(Vec<RECT>),
}

/// 请钩子重绘桌面图标列表（**异步**，不阻塞主线程）。
///
/// 返回 `Some(版本号)`：已把累积的脏区（连同 hidden / pins / 面板描述符）写进共享内存并通知钩子；
/// 返回 `None`：钩子不可用，或根本没有任何需要钩子重画的内容。
///
/// 面板像素与描述符都在 `set_panel` 里先写好，这里只做一次版本提交：
/// 钩子拿到的一帧里，面板图像、面板几何、图标隐藏矩形永远出自同一个版本 —— 面板与图标原子同帧。
/// 列表重绘耗时与面积成正比，所以只画必须画的部分（卷帘是标题条 + 让出/盖住的那条窄带，
/// 拖动是旧位置的让出条带 + 新面板整块）。脏区会一直累积到钩子确认画完为止。
pub fn request_redraw(dirty: Dirty) -> Option<u32> {
    let mut guard = DOCK.lock().ok()?;
    let d = guard.as_mut()?;
    unsafe {
        if !inject_if_needed(d) {
            return None;
        }
        match dirty {
            Dirty::Full => {
                d.pending_dirty.clear();
                d.pending_full = true;
                d.need_post = true;
            }
            Dirty::Rects(rects) => {
                for r in rects {
                    push_dirty_rect(d, r);
                }
            }
        }
        if !d.need_post {
            // 没有新脏区（例如只改了面板自身的悬停控件）：不需要钩子重画
            return None;
        }
        if d.pending_dirty.is_empty() && !d.pending_full {
            d.need_post = false;
            return None;
        }
        write_shared(d);
        let ver = d.version;
        d.need_post = false;
        if let Some(w) = dll_window() {
            let _ = PostMessageW(Some(w), d.msg, WPARAM(0), LPARAM(0));
        }
        Some(ver)
    }
}

/// 把之前 `publish` 累积下来但还没通知钩子重画的脏区发出去（不延后任何面板几何）
pub fn flush() {
    let Ok(mut guard) = DOCK.lock() else { return };
    let Some(d) = guard.as_mut() else { return };
    unsafe {
        if !d.need_post {
            return;
        }
        if d.pending_dirty.is_empty() && !d.pending_full {
            d.need_post = false;
            return;
        }
        if !inject_if_needed(d) {
            return;
        }
        write_shared(d);
        d.need_post = false;
        if let Some(w) = dll_window() {
            let _ = PostMessageW(Some(w), d.msg, WPARAM(0), LPARAM(0));
        }
    }
}

/// 最近一次写进共享内存的版本号（供动画等待 explorer 真正画完最终帧）
pub fn current_version() -> u32 {
    DOCK.lock().ok().and_then(|g| g.as_ref().map(|d| d.version)).unwrap_or(0)
}

/// 钩子已回执画完的最新版本号
pub fn painted_version() -> u32 {
    DOCK.lock().ok().and_then(|g| g.as_ref().map(|d| d.painted)).unwrap_or(0)
}

/// 钩子回执：列表已按 `version` 的共享状态画完
pub fn acked(version: u32) {
    if let Ok(mut guard) = DOCK.lock() {
        if let Some(d) = guard.as_mut() {
            if (version.wrapping_sub(d.painted) as i32) > 0 {
                d.painted = version;
            }
            // 这一版面最新的面板帧已经被画完：解除双缓冲的占用计数
            if (version.wrapping_sub(d.last_panel_ver) as i32) >= 0 {
                d.panel_inflight = 0;
            }
            // 回执的版本已经是当前最新版本：累积的脏区都画完了，可以清账
            if (d.version.wrapping_sub(d.painted) as i32) <= 0 {
                d.pending_dirty.clear();
                d.pending_full = false;
            }
        }
    }
}

/// 「已重绘」回执消息的 id（托盘窗口用它接收钩子的回执）
pub fn ack_msg() -> Option<u32> {
    DOCK.lock().ok().and_then(|g| g.as_ref().map(|d| d.ack))
}

/// 接收回执的托盘窗口（托盘窗口可能先于 Dock 初始化建好，所以先记在这里，请求重绘时再写进共享内存）
static ACK_HWND: AtomicIsize = AtomicIsize::new(0);

/// 登记接收回执的窗口（托盘窗口建好后调用）
pub fn set_ack_hwnd(h: isize) {
    ACK_HWND.store(h, Ordering::Relaxed);
    // Dock 已经初始化的话立刻同步过去
    if let Ok(mut guard) = DOCK.lock() {
        if let Some(d) = guard.as_mut() {
            unsafe { (*d.shared).ack_hwnd = h };
        }
    }
}

/// 面板从 `old` 挪到 `new` 后，桌面图标列表里必须重绘的条带：两块的对称差（最多 4 条）。
/// 让出来的部分要露出壁纸 / 抹掉旧图标，新盖住的部分里可能露出了图标。
pub fn xor_strips(old: RECT, new: RECT) -> Vec<RECT> {
    let mut v = Vec::new();
    // 左右两条（全高）
    if old.left < new.left {
        v.push(RECT { left: old.left, top: old.top, right: new.left.min(old.right), bottom: old.bottom });
    }
    if old.right > new.right {
        v.push(RECT { left: new.right.max(old.left), top: old.top, right: old.right, bottom: old.bottom });
    }
    // 上下两条（只取两者 x 方向的重叠段）
    let (l, r) = (old.left.max(new.left), old.right.min(new.right));
    if l < r {
        if old.top < new.top {
            v.push(RECT { left: l, top: old.top, right: r, bottom: new.top.min(old.bottom) });
        }
        if old.bottom > new.bottom {
            v.push(RECT { left: l, top: new.bottom.max(old.top), right: r, bottom: old.bottom });
        }
    }
    v.into_iter().filter(|r| r.right > r.left && r.bottom > r.top).collect()
}

/// 桌面图标列表的客户区原点（屏幕坐标）；App 正在被借用时退回缓存值
fn lv_origin() -> (i32, i32) {
    if let Some(a) = crate::app::try_app() {
        if let Ok(a) = a.try_borrow() {
            if let Some(d) = a.desk.as_ref() {
                if let Ok(mut o) = LAST_LV_ORIGIN.lock() {
                    *o = d.lv_origin;
                }
                return d.lv_origin;
            }
        }
    }
    LAST_LV_ORIGIN.lock().ok().map(|g| *g).unwrap_or((0, 0))
}

/// 把「图标钉住位置」集合的包围盒（图标 + 标签）并进脏矩形
pub fn pins_bbox(pins: &[(i32, i32, i32)]) -> Option<RECT> {
    let (cw, ch) = {
        let cached = match crate::app::try_app().and_then(|a| {
            a.try_borrow()
                .ok()
                .map(|a| (a.cell_w.max(a.fence_cell_w), a.cell_h.max(a.fence_cell_h)))
        }) {
            Some((w, h)) => {
                if let Ok(mut c) = LAST_CELL.lock() {
                    *c = (w.max(1), h.max(1));
                }
                (w.max(1), h.max(1))
            }
            None => LAST_CELL.lock().ok().map(|g| *g).unwrap_or((76, 100)),
        };
        cached
    };
    let (ox, oy) = lv_origin();
    let mut r: Option<RECT> = None;
    for (x, y) in pins.iter().map(|p| (p.1, p.2)) {
        let c = RECT { left: x + ox, top: y + oy, right: x + ox + cw, bottom: y + oy + ch };
        r = Some(match r {
            None => c,
            Some(mut u) => {
                u.left = u.left.min(c.left);
                u.top = u.top.min(c.top);
                u.right = u.right.max(c.right);
                u.bottom = u.bottom.max(c.bottom);
                u
            }
        });
    }
    r
}

/// 优雅退出已经自己整理过桌面：清掉共享内存里记录的可执行路径，
/// 钩子随后检测到进程结束时就不会再拉起 `corral --arrange` 重复整理一遍。
pub fn disable_owner_helper() {
    let Ok(mut guard) = DOCK.lock() else { return };
    let Some(d) = guard.as_mut() else { return };
    unsafe {
        if !d.shared.is_null() {
            (*d.shared).owner_exe[0] = 0;
        }
    }
}

/// 心跳：告诉钩子 Corral 还活着（wparam=1，只刷新时间戳、不重绘）。
/// 钩子超过几秒收不到心跳就自动忽略 pins / 隐藏区，Corral 被强杀时图标不会被挖掉或画歪。
pub fn heartbeat() {
    let Ok(mut guard) = DOCK.lock() else { return };
    let Some(d) = guard.as_mut() else { return };
    unsafe {
        if !inject_if_needed(d) {
            return;
        }
        if let Some(w) = dll_window() {
            let _ = PostMessageW(Some(w), d.msg, WPARAM(1), LPARAM(0));
        }
    }
}

/// explorer 里的绘制钩子是否可用：可用时图标裁剪与点击穿透全部由它负责，不再使用
/// 跨进程 `SetWindowRgn`（那条路重绘滞后且不可靠）。
pub fn active() -> bool {
    DOCK.lock().ok().and_then(|g| g.as_ref().map(|d| d.active)).unwrap_or(false)
}

/// 诊断：explorer 里的钩子是否存活
pub fn alive() -> bool {
    unsafe { dll_window().is_some() }
}

