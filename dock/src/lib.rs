//! corral-dock —— 由 Corral 注入 explorer.exe 的桌面图标绘制钩子。
//!
//! 对标 Stardock Fences 的做法（`DesktopDock64.dll` 注入 explorer，`DrawHooks` 挂在桌面
//! `SysListView32` 的绘制上，按 `rcIconClipped` / `rcIconArea` 逐项裁剪图标）：
//!
//! - 桌面图标始终是 Explorer 的真实列表项，位置由 Corral 通过 `IFolderView2` 摆放；
//! - Corral 每推进一帧面板动画，就把「当前应该隐藏的屏幕矩形」写进共享内存并通知本 DLL；
//! - 本 DLL 在图标的同一次绘制里（`NM_CUSTOMDRAW`）把每个图标的绘制区与隐藏区求交裁剪，
//!   露出来的部分照常画、被面板盖住的部分不画 —— 图标与面板逐帧同步，不需要搬动图标，
//!   也不依赖跨进程 `SetWindowRgn` 那两三百毫秒的重绘延迟。
//!
//! 同步协议（共享内存 `SharedState`，seqlock：version 奇数 = Corral 正在写，偶数 = 稳定）：
//! - Corral 每次改动（hidden / pins / 待重绘脏区）都 `version += 2`；
//! - `PostMessage(msg, 0)`：请 DLL 按最新的脏区重绘；DLL 画完把「实际画完的版本」回执给托盘窗口；
//! - `PostMessage(msg, 1)`：心跳（只刷新时间戳，Corral 崩溃后 DLL 超时自动忽略裁剪 / 钉子）；
//! - `PostMessage(msg, 2)`：状态已更新，稍后会有带脏区的重绘请求（这里只刷新时间戳）。
//!
//! 进程内只做三件事：
//! 1. 一个消息窗口（接收 Corral 的通知，触发列表视图重绘并回执）；
//! 2. 子类化 `SHELLDLL_DefView`，拦截列表视图的 `NM_CUSTOMDRAW`；
//! 3. 子类化 `SysListView32`，隐藏区域的点击 / 命中穿透给下层窗口。
//!
//! DLL 一旦注入永不卸载（卸载时 explorer 的窗口过程还指向本 DLL 的代码，会直接崩溃）。

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HINSTANCE, HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BitBlt, ClientToScreen, CombineRgn, CreateCompatibleDC,
    CreateDIBSection, CreateRectRgn, DIB_RGB_COLORS, DeleteDC, DeleteObject,
    GetClipBox, GetDC, GetViewportOrgEx, HDC, InvalidateRgn, HGDIOBJ, HRGN, RGN_DIFF, RGN_OR, RDW_INVALIDATE, RDW_UPDATENOW, RedrawWindow, ReleaseDC, RestoreDC,
    SRCCOPY, SaveDC, ScreenToClient, SelectClipRgn, SelectObject, SetRectRgn, SetViewportOrgEx, StretchDIBits, UpdateWindow,
};

// 共享协议（共享内存布局 / 命名约定 / 容量常量）统一定义在独立 crate，主程序与 DLL 共用同一份 ABI 定义
pub use corral_dock_protocol::*;
/// 心跳超过这么久没来就当 Corral 已经死了：不再裁剪、不再钉住图标（否则图标会被永久挖掉 / 画歪）
const STALE_MS: u64 = 8000;

// ---------------------------------------------------------------- DLL 内部状态

/// 共享内存视图（`*mut SharedState`），0 = 尚未映射
static SHARED: AtomicIsize = AtomicIsize::new(0);
static MSG_ID: AtomicU32 = AtomicU32::new(0);
/// 「已重绘」回执消息（发给 Corral 的托盘窗口）
static ACK_MSG_ID: AtomicU32 = AtomicU32::new(0);
/// 桌面图标列表 SysListView32 的句柄（0 = 未定位）
static LV: AtomicIsize = AtomicIsize::new(0);
/// DefView / ListView 是否已在 shell 的 UI 线程上完成子类化
static INSTALLED: AtomicBool = AtomicBool::new(false);
/// 最近一次回调时 Corral 是否处于活跃心跳状态（用于从活跃转入休眠时做一次性清理）
static WAS_ACTIVE: AtomicBool = AtomicBool::new(false);
static HINST: AtomicIsize = AtomicIsize::new(0);
/// 钩子线程最近一次按哪个共享版本完整画完（用于判断是否有新状态待画）
static PAINTED_VER: AtomicU32 = AtomicU32::new(0);

// 以下仅由 explorer 的 shell UI 线程在绘制回调里访问
/// 当前这一帧绘制使用的快照（hidden 已转成 ListView 客户区坐标）。
/// 用 `Arc` 共享：逐项绘制回调（ITEMPREPAINT）每颗图标都会来取一次，
/// 克隆指针而不是整份复制几 KB 的数组 + 拿锁复制
static SNAP: Mutex<Option<Arc<Snap>>> = Mutex::new(None);
fn snap_shared() -> Option<Arc<Snap>> {
    SNAP.lock().ok().and_then(|g| g.clone())
}
/// 单个图标（钉子平移）SaveDC 的层级，该图标画完（ITEMPOSTPAINT）后恢复
static SAVED_DC: AtomicI32 = AtomicI32::new(0);
/// 当前是否有一项 Item 已经 SaveDC（ITEMPOSTPAINT 时据此配对 RestoreDC）
static CLIP_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Explorer 是否正对桌面列表视图关闭重绘（WM_SETREDRAW FALSE）。
/// 拖放收尾时 Explorer 会先关重绘、重排图标，再开重绘统一刷新。这期间绝不能从钩子线程
/// 强制 UpdateWindow：那会让列表在「半更新」的中间态里重入一次全窗口 WM_PAINT，屏幕上
/// 立刻闪成壁纸 / 面板只剩底色的空帧（图标全消失一百多毫秒），甚至把列表重绘状态搞乱。
static REDRAW_OFF: AtomicBool = AtomicBool::new(false);
/// 最近一次 Explorer 重新打开列表重绘（WM_SETREDRAW TRUE）的时刻；恢复后的短时间内
/// Explorer 自己还会做重排后的整面刷新，我们的补画要等它画完再做，避免重入打架
static REDRAW_ON_TICK: AtomicU64 = AtomicU64::new(0);
/// 因 REDRAW_OFF / 恢复稳定期被推迟的绘制请求；条件满足后补画
static PAINT_DEFERRED: AtomicBool = AtomicBool::new(false);
const PAINT_RETRY_TIMER_ID: usize = 0x5250;
const PAINT_RETRY_MS: u32 = 80;
/// 重绘恢复后的稳定期：期间一律不强行补画，交给 Explorer 自己把这一轮刷新画完
const REDRAW_SETTLE_MS: u64 = 150;

/// 一帧绘制用的裁剪 / 钉子快照（从共享内存一致读取，hidden 为 ListView 客户区坐标）
#[derive(Clone, Copy)]
struct Snap {
    version: u32,
    hidden_count: usize,
    hidden: [[i32; 4]; MAX_RECTS],
    pin_count: usize,
    pins: [[i32; 3]; MAX_PINS],
    panel_count: usize,
    panels: [PanelDraw; MAX_PANELS],
    keep_count: usize,
    keep: [u32; MAX_KEEP],
    /// 归属图标格子尺寸（像素，0 = 不裁剪标签）
    cell_w: i32,
    cell_h: i32,
    cover_count: usize,
    cover: [[i32; 4]; MAX_PANELS],
}

impl Snap {
    const EMPTY: Snap = Snap {
        version: 0,
        hidden_count: 0,
        hidden: [[0; 4]; MAX_RECTS],
        pin_count: 0,
        pins: [[0; 3]; MAX_PINS],
        panel_count: 0,
        panels: [PanelDraw::EMPTY; MAX_PANELS],
        keep_count: 0,
        keep: [0; MAX_KEEP],
        cell_w: 0,
        cell_h: 0,
        cover_count: 0,
        cover: [[0; 4]; MAX_PANELS],
    };

    fn pin_target(&self, index: usize) -> Option<(i32, i32)> {
        // pins 在 load_snap 里按项索引排好序：逐项绘制回调里每颗图标都会查，二分查找
        let key = index as i32;
        self.pins[..self.pin_count]
            .binary_search_by_key(&key, |p| p[0])
            .ok()
            .map(|i| {
                let p = self.pins[i];
                (p[1], p[2])
            })
    }

    /// 该项是否是某个围栏的归属图标（面板之上必须保持可见）
    fn is_kept(&self, index: usize) -> bool {
        self.keep[..self.keep_count].binary_search(&(index as u32)).is_ok()
    }

    /// 该项图标矩形是否完全落在某块面板可见区域里（非归属图标整项不画，由面板盖住）
    fn fully_covered(&self, r: &RECT) -> bool {
        for i in 0..self.cover_count {
            let c = self.cover[i];
            if r.left >= c[0] && r.top >= c[1] && r.right <= c[0] + c[2] && r.bottom <= c[1] + c[3] {
                return true;
            }
        }
        false
    }

    /// 该项矩形是否与任何面板可见区域有实际重叠
    fn intersects_cover(&self, r: &RECT) -> bool {
        for i in 0..self.cover_count {
            let c = self.cover[i];
            if r.left < c[0] + c[2] && r.right > c[0] && r.top < c[1] + c[3] && r.bottom > c[1] {
                return true;
            }
        }
        false
    }

    /// 该项图标矩形是否完全落在某一块隐藏矩形里（整项可以不画）
    fn fully_hidden(&self, r: &RECT) -> bool {
        for i in 0..self.hidden_count {
            let h = self.hidden[i];
            if r.left >= h[0] && r.top >= h[1] && r.right <= h[0] + h[2] && r.bottom <= h[1] + h[3] {
                return true;
            }
        }
        false
    }

    /// 该项矩形（图标 + 标签）是否有一部分落在隐藏区里：卷帘动画中途归属图标只允许画在
    /// 标题条上方的可见区，跨过裁剪线的部分必须按 hidden 做 DC 裁剪，不能整项照画也不能整项跳过
    fn intersects_hidden(&self, r: &RECT) -> bool {
        for i in 0..self.hidden_count {
            let h = self.hidden[i];
            if r.left < h[0] + h[2] && r.right > h[0] && r.top < h[1] + h[3] && r.bottom > h[1] {
                return true;
            }
        }
        false
    }
}

unsafe fn shared_ptr() -> *mut SharedState {
    unsafe {
        let p = SHARED.load(Ordering::Acquire) as *mut SharedState;
        if p.is_null() {
            return std::ptr::null_mut();
        }
        if std::ptr::read_volatile(std::ptr::addr_of!((*p).magic)) != MAGIC {
            return std::ptr::null_mut();
        }
        p
    }
}

/// 轻量心跳检查：Corral 是否仍在工作。
/// 只做一次 volatile 读 + 时间比较，不拷贝整个共享状态，也不拿任何锁；
/// Corral 没运行（或已退出超过 8 秒）时，子类化回调走这里直接返回，对 explorer 零额外开销。
unsafe fn shared_fresh() -> bool {
    unsafe {
        let p = SHARED.load(Ordering::Acquire) as *const SharedState;
        if p.is_null() {
            return false;
        }
        if std::ptr::read_volatile(std::ptr::addr_of!((*p).magic)) != MAGIC {
            return false;
        }
        let tick = std::ptr::read_volatile(std::ptr::addr_of!((*p).last_msg_tick));
        GetTickCount64().saturating_sub(tick) <= STALE_MS
    }
}

/// 从活跃转入休眠：清空缓存/定格浮窗/定时器并恢复 DC 状态，之后回调不再做任何事。
unsafe fn go_dormant() {
    unsafe {
        WAS_ACTIVE.store(false, Ordering::Release);
        CLIP_ACTIVE.store(false, Ordering::Relaxed);
        if let Ok(mut gs) = GHOSTS.lock() {
            gs.clear();
        }
        GHOST_ANY.store(false, Ordering::Relaxed);
        if let Ok(mut ft) = FRAME_TARGETS.lock() {
            ft.clear();
        }
        if let Ok(mut g) = SNAP.lock() {
            *g = None;
        }
        if let Ok(mut g) = SNAP_CACHE.lock() {
            *g = None;
        }
        capture_scratch_release();
        ghost_overlay_destroy_all();
        ghost_timer_kill();
    }
}

/// 轮询 Corral 主进程是否还活着：按共享内存里的 owner_pid 等进程句柄，
/// 进程退出/被强杀（IDE 停止运行、任务管理器结束）会在一个轮询周期内被发现。
/// 拿不到进程句柄时退回心跳时间戳判断。全程不阻塞、不拿锁。
unsafe fn owner_alive() -> bool {
    unsafe {
        use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
        let p = SHARED.load(Ordering::Acquire) as *const SharedState;
        if p.is_null() {
            return false;
        }
        if std::ptr::read_volatile(std::ptr::addr_of!((*p).magic)) != MAGIC {
            return false;
        }
        let pid = std::ptr::read_volatile(std::ptr::addr_of!((*p).owner_pid));
        if pid == 0 {
            return shared_fresh();
        }
        match OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            Ok(h) => {
                let r = WaitForSingleObject(h, 0);
                let _ = CloseHandle(h);
                r != WAIT_OBJECT_0
            }
            Err(_) => shared_fresh(),
        }
    }
}

const OWNER_TIMER_ID: usize = 0x434F;
const OWNER_POLL_MS: u32 = 250;
static OWNER_TIMER_ON: AtomicBool = AtomicBool::new(false);

/// 共享内存里记录的 Corral 可执行文件路径（UTF-16 → String）
unsafe fn owner_exe_path() -> Option<String> {
    unsafe {
        let p = shared_ptr();
        if p.is_null() {
            return None;
        }
        let arr = &(*p).owner_exe;
        let end = arr.iter().position(|&c| c == 0).unwrap_or(arr.len());
        if end == 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&arr[..end]))
    }
}

/// Corral 被强杀/IDE 停止后：拉起 `corral --arrange`，让桌面图标按当前排序
/// 自动整理回左侧（优雅退出已经自己整理过，会先把路径清空，不会再拉起）。
unsafe fn spawn_arrange_helper() {
    unsafe {
        use windows::core::PWSTR;
        use windows::Win32::System::Threading::{
            CREATE_NO_WINDOW, CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW,
        };
        let Some(exe) = owner_exe_path() else { return };
        if !std::path::Path::new(&exe).exists() {
            return;
        }
        let mut cmd: Vec<u16> = format!("\"{exe}\" --arrange")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let si = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        let r = CreateProcessW(
            PCWSTR::null(),
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NO_WINDOW,
            None,
            PCWSTR::null(),
            &si,
            &mut pi,
        );
        if r.is_ok() {
            let _ = CloseHandle(pi.hThread);
            let _ = CloseHandle(pi.hProcess);
        }
    }
}

/// 写入方进程死亡后的自动清理：清空所有钩子缓存/定格浮窗，并强刷桌面列表一次，
/// 把上一次画进 ListView 表面的面板像素擦掉、让图标按正常桌面方式重画。
/// 不论 Corral 是正常退出还是被强杀（IDE 点停止），桌面都不会留下围栏残影。
unsafe fn owner_watch_tick(hwnd: HWND) {
    unsafe {
        if owner_alive() {
            return;
        }
        let _ = KillTimer(Some(hwnd), OWNER_TIMER_ID);
        OWNER_TIMER_ON.store(false, Ordering::Release);
        let _ = KillTimer(Some(hwnd), PAINT_RETRY_TIMER_ID);
        PAINT_DEFERRED.store(false, Ordering::Release);
        // 把共享状态里的裁剪/钉子/面板/心跳整体清掉（seqlock 写一次）：
        // 否则随后的全量重绘仍会被 shared_fresh()/read_shared() 当成活跃状态，又照旧画回面板
        let p = shared_ptr();
        if !p.is_null() {
            let v = std::ptr::read_volatile(std::ptr::addr_of!((*p).version));
            let nv = (v & !1).wrapping_add(2);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).version), nv.wrapping_add(1));
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).owner_pid), 0);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).last_msg_tick), 0);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).hidden_count), 0);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).pin_count), 0);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).keep_count), 0);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).panel_count), 0);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).dirty_count), 0);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).dirty_full), 0);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).version), nv);
        }
        go_dormant();
        let lv_raw = LV.load(Ordering::Acquire);
        if lv_raw != 0 {
            let lv = HWND(lv_raw as *mut c_void);
            if IsWindow(Some(lv)).as_bool() {
                let _ = RedrawWindow(Some(lv), None, None, RDW_INVALIDATE | RDW_UPDATENOW);
            }
        }
        // 强杀 / IDE 停止运行：清完残留后把桌面图标按当前排序自动整理回左侧
        spawn_arrange_helper();
    }
}

unsafe fn arm_owner_watch(hwnd: HWND) {
    unsafe {
        if !OWNER_TIMER_ON.swap(true, Ordering::AcqRel) {
            let _ = SetTimer(Some(hwnd), OWNER_TIMER_ID, OWNER_POLL_MS, None);
        }
    }
}

/// seqlock 一致读取整份共享状态（version 奇数或前后不一致就重试）
unsafe fn read_shared() -> Option<SharedState> {
    unsafe {
        let p = shared_ptr();
        if p.is_null() {
            return None;
        }
        for _ in 0..64 {
            let v0 = std::ptr::read_volatile(std::ptr::addr_of!((*p).version));
            if v0 & 1 != 0 {
                std::thread::yield_now();
                continue;
            }
            let copy = std::ptr::read_volatile(p);
            let v1 = std::ptr::read_volatile(std::ptr::addr_of!((*p).version));
            if v0 == v1 && copy.magic == MAGIC {
                return Some(copy);
            }
        }
        // 写入方长期占用（不该发生）：宁可这一帧按无状态处理，也绝不读取可能撕裂的半截快照，
        // 更不卡住 explorer 的绘制
        None
    }
}

/// 最近一次构建的快照（按共享内存版本缓存）：同一版本内多个绘制回调 / 命中测试直接复用，
/// 不必每次都整块拷贝几 KB 的 `SharedState` 再重建 `Snap`
static SNAP_CACHE: Mutex<Option<(u32, Arc<Snap>)>> = Mutex::new(None);

fn empty_snap() -> Arc<Snap> {
    static EMPTY: OnceLock<Arc<Snap>> = OnceLock::new();
    EMPTY.get_or_init(|| Arc::new(Snap::EMPTY)).clone()
}

unsafe fn build_snap(lv: HWND, s: &SharedState) -> Snap {
    unsafe {
        let mut snap = Snap::EMPTY;
        snap.version = s.version;
        let hc = (s.hidden_count as usize).min(MAX_RECTS);
        for i in 0..hc {
            let r = s.hidden[i];
            if r[2] <= 0 || r[3] <= 0 {
                continue;
            }
            let mut a = POINT { x: r[0], y: r[1] };
            let mut b = POINT { x: r[0] + r[2], y: r[1] + r[3] };
            let _ = ScreenToClient(lv, &mut a);
            let _ = ScreenToClient(lv, &mut b);
            let n = snap.hidden_count;
            snap.hidden[n] = [a.x, a.y, b.x - a.x, b.y - a.y];
            snap.hidden_count = n + 1;
        }
        let pc = (s.pin_count as usize).min(MAX_PINS);
        snap.pins[..pc].copy_from_slice(&s.pins[..pc]);
        snap.pins[..pc].sort_unstable_by_key(|p| p[0]);
        snap.pin_count = pc;
        let pn = (s.panel_count as usize).min(MAX_PANELS);
        snap.panels[..pn].copy_from_slice(&s.panels[..pn]);
        snap.panel_count = pn;
        let kc = (s.keep_count as usize).min(MAX_KEEP);
        snap.keep[..kc].copy_from_slice(&s.keep[..kc]);
        snap.keep[..kc].sort_unstable();
        snap.keep_count = kc;
        snap.cell_w = s.keep_cell_w;
        snap.cell_h = s.keep_cell_h;
        // 面板可见区域（屏幕坐标 -> ListView 客户区坐标）：盖住不归属任何围栏的桌面图标
        let mut cc = 0usize;
        for i in 0..pn {
            let p = &s.panels[i];
            if p.flags & 1 == 0 || p.w <= 0 || p.vis_h <= 0 {
                continue;
            }
            let mut a = POINT { x: p.x, y: p.y };
            let mut b = POINT { x: p.x + p.w, y: p.y + p.vis_h.min(p.h) };
            let _ = ScreenToClient(lv, &mut a);
            let _ = ScreenToClient(lv, &mut b);
            if cc < MAX_PANELS {
                snap.cover[cc] = [a.x, a.y, b.x - a.x, b.y - a.y];
                cc += 1;
            }
        }
        snap.cover_count = cc;
        snap
    }
}

/// 读取一份绘制快照；心跳过期时隐藏 / 钉子一律视为空
unsafe fn load_snap(lv: HWND) -> Arc<Snap> {
    unsafe {
        if !shared_fresh() {
            if let Ok(mut g) = SNAP_CACHE.lock() {
                *g = None;
            }
            return empty_snap();
        }
        // 快路径：共享状态版本没变（且偶数=稳定）就复用上一份快照
        let raw = SHARED.load(Ordering::Acquire) as *const SharedState;
        if raw.is_null() {
            return empty_snap();
        }
        let v = std::ptr::read_volatile(std::ptr::addr_of!((*raw).version));
        if v & 1 == 0 {
            if let Ok(g) = SNAP_CACHE.lock() {
                if let Some((cv, ref arc)) = *g {
                    if cv == v {
                        return arc.clone();
                    }
                }
            }
        }
        let Some(s) = read_shared() else { return empty_snap() };
        let now = GetTickCount64();
        if now.saturating_sub(s.last_msg_tick) > STALE_MS {
            return empty_snap();
        }
        let arc = Arc::new(build_snap(lv, &s));
        if let Ok(mut g) = SNAP_CACHE.lock() {
            *g = Some((s.version, arc.clone()));
        }
        arc
    }
}

unsafe fn touch_msg_tick() {
    unsafe {
        let p = shared_ptr();
        if !p.is_null() {
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).last_msg_tick), GetTickCount64());
        }
    }
}

unsafe fn write_painted(painted: u32) {
    unsafe {
        let p = shared_ptr();
        if !p.is_null() {
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).painted_version), painted);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).seen_version), painted);
        }
    }
}

unsafe fn write_last_clip_tick() {
    unsafe {
        let p = shared_ptr();
        if !p.is_null() {
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).last_clip_tick), GetTickCount64());
        }
    }
}

/// 找到桌面图标列表：Progman / WorkerW -> SHELLDLL_DefView -> SysListView32
unsafe fn find_listview() -> Option<(HWND, HWND)> {
    unsafe {
        if let Ok(pm) = FindWindowExW(None, None, w!("Progman"), None) {
            if let Ok(dv) = FindWindowExW(Some(pm), None, w!("SHELLDLL_DefView"), None) {
                if let Ok(lv) = FindWindowExW(Some(dv), None, w!("SysListView32"), None) {
                    return Some((dv, lv));
                }
            }
        }
        let mut prev: Option<HWND> = None;
        while let Ok(ww) = FindWindowExW(None, prev, w!("WorkerW"), None) {
            if let Ok(dv) = FindWindowExW(Some(ww), None, w!("SHELLDLL_DefView"), None) {
                if let Ok(lv) = FindWindowExW(Some(dv), None, w!("SysListView32"), None) {
                    return Some((dv, lv));
                }
            }
            prev = Some(ww);
        }
        None
    }
}

use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DefWindowProcW, FindWindowExW, PeekMessageW, PostMessageW, RegisterWindowMessageW,
    SendMessageW, SetWindowsHookExW, UnhookWindowsHookEx, HWND_MESSAGE, MSG, PM_REMOVE, WH_GETMESSAGE, WM_NULL,
};

// ---------------------------------------------------------------- 绘制钩子（shell UI 线程）

/// 所有面板可见区域合并成的区域（设备坐标，用于盖住非归属桌面图标）
unsafe fn cover_region(snap: &Snap, out_wo: POINT) -> HRGN {
    unsafe {
        let rgn = CreateRectRgn(0, 0, 0, 0);
        if rgn.0.is_null() {
            return rgn;
        }
        // 复用一个临时 region 做并集：不每块覆盖矩形都 CreateRectRgn / DeleteObject 一次
        let tmp = CreateRectRgn(0, 0, 0, 0);
        for i in 0..snap.cover_count {
            let c = snap.cover[i];
            let l = c[0] - out_wo.x;
            let t = c[1] - out_wo.y;
            if !tmp.0.is_null() {
                let _ = SetRectRgn(tmp, l, t, l + c[2], t + c[3]);
                let _ = CombineRgn(Some(rgn), Some(rgn), Some(tmp), RGN_OR);
            } else {
                let one = CreateRectRgn(l, t, l + c[2], t + c[3]);
                if !one.0.is_null() {
                    let _ = CombineRgn(Some(rgn), Some(rgn), Some(one), RGN_OR);
                    let _ = DeleteObject(HGDIOBJ(one.0));
                }
            }
        }
        if !tmp.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(tmp.0));
        }
        rgn
    }
}

/// 所有隐藏矩形（折叠 / 卷帘未展开区）合并成的区域（设备坐标，用于把归属图标裁到可见区）
unsafe fn hidden_region(snap: &Snap, out_wo: POINT) -> HRGN {
    unsafe {
        let rgn = CreateRectRgn(0, 0, 0, 0);
        if rgn.0.is_null() {
            return rgn;
        }
        let tmp = CreateRectRgn(0, 0, 0, 0);
        for i in 0..snap.hidden_count {
            let h = snap.hidden[i];
            let l = h[0] - out_wo.x;
            let t = h[1] - out_wo.y;
            if !tmp.0.is_null() {
                let _ = SetRectRgn(tmp, l, t, l + h[2], t + h[3]);
                let _ = CombineRgn(Some(rgn), Some(rgn), Some(tmp), RGN_OR);
            } else {
                let one = CreateRectRgn(l, t, l + h[2], t + h[3]);
                if !one.0.is_null() {
                    let _ = CombineRgn(Some(rgn), Some(rgn), Some(one), RGN_OR);
                    let _ = DeleteObject(HGDIOBJ(one.0));
                }
            }
        }
        if !tmp.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(tmp.0));
        }
        rgn
    }
}

/// 把一块矩形并入已有 region，复用临时 region 避免逐块分配 GDI 对象
unsafe fn add_rect_rgn_reuse(rgn: HRGN, tmp: HRGN, r: RECT) {
    unsafe {
        if r.right <= r.left || r.bottom <= r.top {
            return;
        }
        if !tmp.0.is_null() {
            let _ = SetRectRgn(tmp, r.left, r.top, r.right, r.bottom);
            let _ = CombineRgn(Some(rgn), Some(rgn), Some(tmp), RGN_OR);
        } else {
            add_rect_rgn(rgn, r);
        }
    }
}

fn shift_rect(r: RECT, dx: i32, dy: i32) -> RECT {
    RECT { left: r.left + dx, top: r.top + dy, right: r.right + dx, bottom: r.bottom + dy }
}

const LVM_GETITEMPOSITION: u32 = 0x1010;
const LVM_GETITEMRECT: u32 = 0x100E;

/// 桌面图标标题字体的一行高度（像素）。Explorer 自己给图标标签换行排版，长文件名会画出很多行；
/// 按格子裁剪时对齐到整数行边界，避免把最后一行切成半截字。
unsafe fn icon_title_line_h() -> i32 {
    static LINE_H: AtomicI32 = AtomicI32::new(0);
    let cached = LINE_H.load(Ordering::Relaxed);
    if cached > 0 {
        return cached;
    }
    let mut line = 17i32;
    unsafe {
        use windows::Win32::Graphics::Gdi::{
            CreateFontIndirectW, GetTextMetricsW, LOGFONTW, TEXTMETRICW,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            SPI_GETICONTITLELOGFONT, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
        };
        let mut lf = LOGFONTW::default();
        let ok = SystemParametersInfoW(
            SPI_GETICONTITLELOGFONT,
            std::mem::size_of::<LOGFONTW>() as u32,
            Some(&mut lf as *mut LOGFONTW as *mut core::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok();
        if ok {
            let font = CreateFontIndirectW(&lf);
            if !font.0.is_null() {
                let dc = GetDC(None);
                if !dc.0.is_null() {
                    let old = SelectObject(dc, HGDIOBJ(font.0));
                    let mut tm = TEXTMETRICW::default();
                    if GetTextMetricsW(dc, &mut tm).as_bool() {
                        let h = tm.tmHeight + tm.tmExternalLeading;
                        if h > 0 {
                            line = h;
                        }
                    }
                    SelectObject(dc, old);
                    let _ = ReleaseDC(None, dc);
                }
                let _ = DeleteObject(HGDIOBJ(font.0));
            }
        }
    }
    LINE_H.store(line, Ordering::Relaxed);
    line
}

/// 某一项的标签区域上沿（ListView 客户区坐标）：LVM_GETITEMRECT 入参 rc.left = LVIR_LABEL(2)
unsafe fn item_label_top(lv: HWND, spec: usize) -> Option<i32> {
    unsafe {
        let mut rc = RECT { left: 2, top: 0, right: 0, bottom: 0 };
        let ok = SendMessageW(
            lv,
            LVM_GETITEMRECT,
            Some(WPARAM(spec)),
            Some(LPARAM(&mut rc as *mut RECT as isize)),
        )
        .0 != 0;
        (ok && rc.bottom > rc.top).then_some(rc.top)
    }
}

/// 把共享内存里的一张 0xFFRRGGBB 图像按裁剪框 blit 到 hdc（只画 clip 内那部分）
unsafe fn draw_dib_rect(hdc: HDC, base: *const u8, off: u32, img_w: i32, img_h: i32, dx: i32, dy: i32, clip: &RECT) {
    unsafe {
        if off == 0 || img_w <= 0 || img_h <= 0 || img_w > 4096 || img_h > 4096 {
            return;
        }
        let l = dx.max(clip.left);
        let t = dy.max(clip.top);
        let r = (dx + img_w).min(clip.right);
        let b = (dy + img_h).min(clip.bottom);
        if l >= r || t >= b {
            return;
        }
        let sx = (l - dx) as usize;
        let sy = (t - dy) as usize;
        let sw = r - l;
        let sh = b - t;
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: img_w,
                biHeight: -img_h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let pixels = base
            .add(off as usize)
            .add(sy * img_w as usize * 4 + sx * 4);
        let _ = StretchDIBits(
            hdc,
            l,
            t,
            sw,
            sh,
            0,
            0,
            sw,
            sh,
            Some(pixels as *const c_void),
            &bmi,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
    }
}

// ---------------------------------------------------------------- 松手过渡期的图标定格
//
// Explorer 在 `SelectAndPositionItems` 之后会做一段原生移动补间（~200-450ms）：这期间它的
// 重绘帧只发 PRE/POSTPAINT，不再给被移动的项发 ITEMPREPAINT，并且先把目标区域擦成空白，
// 然后才把真实图标画到新位置 —— 观感就是松手后快捷方式先消失一会儿再出现。
// 拖动期间每一帧的钉住绘制已经包含了目标位置上「面板 + 图标」的最终像素：这里在每帧
// POSTPAINT 结束时把那块像素截下来（GHOSTS），等钉子撤掉、Explorer 还在补间时把这块像素
// 原样贴回面板上方，直到 Explorer 恢复对该项的正常 ITEMPREPAINT 为止（随后它自己画真实图标）。

#[derive(Clone)]
struct Ghost {
    spec: usize,
    /// ListView 客户区坐标（本机与屏幕坐标一致）
    rect: RECT,
    w: i32,
    h: i32,
    /// 截下的像素只读共享：PREPAINT 兜底贴图 / 浮窗更新 / 列表视图补画都频繁克隆 Ghost，
    /// 用 Arc 避免每帧整块 memcpy 几百 KB 的定格像素
    px: Arc<Vec<u32>>,
}
static GHOSTS: Mutex<Vec<Ghost>> = Mutex::new(Vec::new());
/// GHOSTS 是否有内容（无锁快路径）：逐项绘制回调不能为每颗图标都锁一次空 GHOSTS
static GHOST_ANY: AtomicBool = AtomicBool::new(false);
/// 本帧钉住绘制过的项（spec, 目标矩形），POSTPAINT 用来截取像素
static FRAME_TARGETS: Mutex<Vec<(usize, RECT)>> = Mutex::new(Vec::new());
static GHOST_TICK: AtomicU64 = AtomicU64::new(0);
/// 钉子撤掉后定格像素最多再保留多久（毫秒）；到点必须清掉，否则没有后续重绘触发时
/// 顶层浮窗会永远停在屏幕上（折叠态的图标残影）
const GHOST_GRACE_MS: u64 = 700;
const GHOST_TIMER_ID: usize = 0x4347;
/// 本 DLL 的消息窗口（定时器挂在它上面）
static DOCK_WND: AtomicIsize = AtomicIsize::new(0);
/// 每个定格浮窗复用的分层窗口资源：DC + DIB 只在尺寸变化时重建，
/// 拖动期间每帧只覆盖像素并 UpdateLayeredWindow，不再反复 Create/Delete DC 与位图
#[derive(Default)]
struct OverlaySlot {
    hwnd: isize,
    dc: isize,
    bmp: isize,
    old: isize,
    bits: isize,
    w: i32,
    h: i32,
}
static OVERLAYS: Mutex<Vec<OverlaySlot>> = Mutex::new(Vec::new());
static OVERLAYS_VISIBLE: AtomicBool = AtomicBool::new(false);
static GHOST_CLASS: OnceLock<Vec<u16>> = OnceLock::new();

unsafe extern "system" fn ghost_wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe fn ghost_window_create() -> HWND {
    unsafe {
        let Some(cls) = GHOST_CLASS.get() else { return HWND::default() };
        let hinst = HINSTANCE(HINST.load(Ordering::Acquire) as *mut c_void);
        // WS_POPUP | WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOPMOST
        let ex = WINDOW_EX_STYLE(0x0008_0000 | 0x0000_0080 | 0x0000_0020 | 0x0800_0000 | 0x0000_0008);
        match CreateWindowExW(
            ex,
            PCWSTR(cls.as_ptr()),
            w!("CorralGhost"),
            WINDOW_STYLE(0x8000_0000),
            0,
            0,
            1,
            1,
            None,
            None,
            Some(hinst),
            None,
        ) {
            Ok(h) => h,
            Err(_) => HWND::default(),
        }
    }
}

unsafe fn overlay_release(s: &mut OverlaySlot) {
    unsafe {
        if s.dc != 0 {
            let dc = HDC(s.dc as *mut c_void);
            if s.old != 0 {
                SelectObject(dc, HGDIOBJ(s.old as *mut c_void));
            }
            if s.bmp != 0 {
                let _ = DeleteObject(HGDIOBJ(s.bmp as *mut c_void));
            }
            let _ = DeleteDC(dc);
        }
        s.dc = 0;
        s.bmp = 0;
        s.old = 0;
        s.bits = 0;
        s.w = 0;
        s.h = 0;
    }
}

unsafe fn ghost_overlay_update(slot: &mut OverlaySlot, dst: POINT, g: &Ghost) {
    unsafe {
        if slot.hwnd == 0 || g.w <= 0 || g.h <= 0 {
            return;
        }
        let n = (g.w as usize) * (g.h as usize);
        if g.px.len() < n {
            return;
        }
        if slot.dc == 0 || slot.w != g.w || slot.h != g.h {
            overlay_release(slot);
            let sdc = GetDC(None);
            if sdc.0.is_null() {
                return;
            }
            let mdc = CreateCompatibleDC(Some(sdc));
            let _ = ReleaseDC(None, sdc);
            if mdc.0.is_null() {
                return;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: g.w,
                    biHeight: -g.h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            match CreateDIBSection(Some(mdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bmp) if !bits.is_null() => {
                    let old = SelectObject(mdc, HGDIOBJ(bmp.0));
                    slot.dc = mdc.0 as isize;
                    slot.bmp = bmp.0 as isize;
                    slot.old = old.0 as isize;
                    slot.bits = bits as isize;
                    slot.w = g.w;
                    slot.h = g.h;
                }
                Ok(bmp) => {
                    let _ = DeleteObject(HGDIOBJ(bmp.0));
                    let _ = DeleteDC(mdc);
                    return;
                }
                Err(_) => {
                    let _ = DeleteDC(mdc);
                    return;
                }
            }
        }
        let dstp = std::slice::from_raw_parts_mut(slot.bits as *mut u32, n);
        let src = &g.px[..n];
        for i in 0..n {
            dstp[i] = src[i] | 0xFF00_0000;
        }
        let sdc = GetDC(None);
        if sdc.0.is_null() {
            return;
        }
        let size = windows::Win32::Foundation::SIZE { cx: g.w, cy: g.h };
        let srcp = POINT { x: 0, y: 0 };
        let blend = windows::Win32::Graphics::Gdi::BLENDFUNCTION {
            BlendOp: windows::Win32::Graphics::Gdi::AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: windows::Win32::Graphics::Gdi::AC_SRC_ALPHA as u8,
        };
        let _ = windows::Win32::UI::WindowsAndMessaging::UpdateLayeredWindow(
            HWND(slot.hwnd as *mut c_void),
            Some(sdc),
            Some(&dst),
            Some(&size),
            Some(HDC(slot.dc as *mut c_void)),
            Some(&srcp),
            windows::Win32::Foundation::COLORREF(0),
            Some(&blend),
            windows::Win32::UI::WindowsAndMessaging::ULW_ALPHA,
        );
        let _ = ReleaseDC(None, sdc);
    }
}

unsafe fn ghost_overlay_hide() {
    unsafe {
        if !OVERLAYS_VISIBLE.swap(false, Ordering::AcqRel) {
            return;
        }
        if let Ok(wins) = OVERLAYS.lock() {
            for s in wins.iter() {
                if s.hwnd != 0 {
                    let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                        HWND(s.hwnd as *mut c_void),
                        windows::Win32::UI::WindowsAndMessaging::SW_HIDE,
                    );
                }
            }
        }
    }
}

/// 休眠 / 写入方死亡后的彻底清理：隐藏并销毁所有定格浮窗，不在 explorer 进程里留窗口
/// （正常拖放期间复用的窗口不受影响，只在这两种长期不再活跃的时机释放）
unsafe fn ghost_overlay_destroy_all() {
    unsafe {
        ghost_overlay_hide();
        if let Ok(mut wins) = OVERLAYS.lock() {
            for mut s in wins.drain(..) {
                if s.hwnd != 0 {
                    let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(HWND(
                        s.hwnd as *mut c_void,
                    ));
                }
                overlay_release(&mut s);
            }
        }
    }
}

unsafe fn ghost_overlay_show(lv: HWND, gs: &[Ghost]) {
    unsafe {
        if gs.is_empty() {
            ghost_overlay_hide();
            return;
        }
        let mut wins = match OVERLAYS.lock() {
            Ok(w) => w,
            Err(_) => return,
        };
        while wins.len() < gs.len() {
            let h = ghost_window_create();
            wins.push(OverlaySlot { hwnd: h.0 as isize, ..OverlaySlot::default() });
        }
        for i in 0..wins.len() {
            let h = HWND(wins[i].hwnd as *mut c_void);
            if h.0.is_null() {
                continue;
            }
            if i < gs.len() {
                let g = &gs[i];
                let mut dst = POINT { x: g.rect.left, y: g.rect.top };
                let _ = ClientToScreen(lv, &mut dst);
                ghost_overlay_update(&mut wins[i], dst, g);
                let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                    h,
                    windows::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE,
                );
            } else if OVERLAYS_VISIBLE.load(Ordering::Acquire) {
                let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                    h,
                    windows::Win32::UI::WindowsAndMessaging::SW_HIDE,
                );
            }
        }
        OVERLAYS_VISIBLE.store(true, Ordering::Release);
        drop(wins);
        ghost_timer_arm();
    }
}

/// 截取 DC 指定矩形的复用暂存（DC + DIB 只在需要的尺寸变大时重建）
struct CaptureScratch {
    dc: isize,
    bmp: isize,
    old: isize,
    bits: isize,
    w: i32,
    h: i32,
}
static CAPTURE_SCRATCH: Mutex<Option<CaptureScratch>> = Mutex::new(None);

unsafe fn capture_scratch_release() {
    unsafe {
        let Ok(mut guard) = CAPTURE_SCRATCH.lock() else { return };
        if let Some(s) = guard.take() {
            if s.dc != 0 {
                let dc = HDC(s.dc as *mut c_void);
                if s.old != 0 {
                    SelectObject(dc, HGDIOBJ(s.old as *mut c_void));
                }
                if s.bmp != 0 {
                    let _ = DeleteObject(HGDIOBJ(s.bmp as *mut c_void));
                }
                let _ = DeleteDC(dc);
            }
        }
    }
}

unsafe fn capture_hdc_rect(hdc: HDC, rc: RECT, out: &mut Vec<u32>) -> bool {
    unsafe {
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        if w <= 0 || h <= 0 || w > 512 || h > 512 {
            return false;
        }
        let Ok(mut guard) = CAPTURE_SCRATCH.lock() else { return false };
        let (mut nw, mut nh) = (w, h);
        let need_new = match guard.as_ref() {
            Some(s) => {
                nw = s.w.max(w);
                nh = s.h.max(h);
                s.dc == 0 || s.w < w || s.h < h
            }
            None => true,
        };
        if need_new {
            if let Some(old) = guard.take() {
                if old.dc != 0 {
                    let dc = HDC(old.dc as *mut c_void);
                    if old.old != 0 {
                        SelectObject(dc, HGDIOBJ(old.old as *mut c_void));
                    }
                    if old.bmp != 0 {
                        let _ = DeleteObject(HGDIOBJ(old.bmp as *mut c_void));
                    }
                    let _ = DeleteDC(dc);
                }
            }
            // 尺寸取「本次需求」与旧尺寸较大者：不同大小的图标交替截取时也只重建一次
            let mem = CreateCompatibleDC(Some(hdc));
            if mem.0.is_null() {
                return false;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: nw,
                    biHeight: -nh,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            match CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bmp) if !bits.is_null() => {
                    let old = SelectObject(mem, HGDIOBJ(bmp.0));
                    *guard = Some(CaptureScratch {
                        dc: mem.0 as isize,
                        bmp: bmp.0 as isize,
                        old: old.0 as isize,
                        bits: bits as isize,
                        w: nw,
                        h: nh,
                    });
                }
                Ok(bmp) => {
                    let _ = DeleteObject(HGDIOBJ(bmp.0));
                    let _ = DeleteDC(mem);
                    return false;
                }
                Err(_) => {
                    let _ = DeleteDC(mem);
                    return false;
                }
            }
        }
        // 尺寸不够时上面已重建；较小的情况直接复用更大 DIB 的左上角 w×h
        let Some(s) = guard.as_ref() else { return false };
        let mem = HDC(s.dc as *mut c_void);
        if BitBlt(mem, 0, 0, w, h, Some(hdc), rc.left, rc.top, SRCCOPY).is_err() {
            return false;
        }
        let sw = s.w as usize;
        let dw = w as usize;
        let rows = h as usize;
        out.resize(dw * rows, 0);
        let src = s.bits as *const u32;
        for y in 0..rows {
            let sp = src.add(y * sw);
            let dp = out.as_mut_ptr().add(y * dw);
            std::ptr::copy_nonoverlapping(sp, dp, dw);
        }
        true
    }
}

unsafe fn draw_ghost_rect(hdc: HDC, g: &Ghost) {
    unsafe {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: g.w,
                biHeight: -g.h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let _ = StretchDIBits(
            hdc,
            g.rect.left,
            g.rect.top,
            g.w,
            g.h,
            0,
            0,
            g.w,
            g.h,
            Some(g.px.as_ptr() as *const c_void),
            &bmi,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
    }
}

/// 在桌面列表视图的自绘开始前，把围栏面板（壁纸背景 + 当前面板帧）画进同一个 DC。
/// 图标随后由 Explorer 画在同一 DC 上并按同一份快照里的裁剪线裁剪 —— 面板和图标同一帧原子呈现。
unsafe fn draw_panels(lv: HWND, hdc: HDC, snap: &Snap) {
    unsafe {
        if snap.panel_count == 0 || hdc.0.is_null() {
            return;
        }
        let ptr = SHARED.load(Ordering::Acquire);
        if ptr == 0 {
            return;
        }
        let base = ptr as *const u8;
        let total = IMG_BASE + IMG_REGION_BYTES;
        let mut clip = RECT::default();
        if GetClipBox(hdc, &mut clip).0 <= 0 {
            return;
        }
        for i in 0..snap.panel_count {
            let p = &snap.panels[i];
            if p.flags & 1 == 0 || p.w <= 0 || p.h <= 0 || p.vis_h <= 0 {
                continue;
            }
            if (p.bd_off as usize) >= total || (p.img_off as usize) >= total {
                continue;
            }
            let mut org = POINT { x: p.x, y: p.y };
            let _ = ScreenToClient(lv, &mut org);
            // 先铺整块壁纸背景（把卷帘让出来的区域恢复成壁纸），再把当前面板帧盖在顶部 vis_h 行
            draw_dib_rect(hdc, base, p.bd_off, p.w, p.h, org.x, org.y, &clip);
            draw_dib_rect(hdc, base, p.img_off, p.w, p.vis_h.min(p.h), org.x, org.y, &clip);
        }
    }
}

/// 在 Explorer 的实际绘制之外同步顶层定格浮窗（不在 NM_CUSTOMDRAW 回调里改窗口显隐 / 分层表面，
/// 避免窗口管理器把重入绘制塞回同一 WM_PAINT 造成一帧面板空白）。
unsafe fn ghost_overlay_sync(lv: HWND) {
    unsafe {
        if !GHOST_ANY.load(Ordering::Relaxed) {
            ghost_overlay_hide();
            return;
        }
        if !shared_fresh() {
            if let Ok(mut gs) = GHOSTS.lock() {
                gs.clear();
            }
            GHOST_ANY.store(false, Ordering::Relaxed);
            ghost_overlay_hide();
            ghost_timer_kill();
            return;
        }
        // 直接复用按版本缓存的快照：不再为读 pin_count / panel_count 整块拷贝一份 SharedState
        let snap = load_snap(lv);
        if snap.pin_count > 0 || snap.panel_count == 0 {
            ghost_overlay_hide();
            return;
        }
        if GetTickCount64().saturating_sub(GHOST_TICK.load(Ordering::Relaxed)) > GHOST_GRACE_MS {
            if let Ok(mut gs) = GHOSTS.lock() {
                gs.clear();
            }
            GHOST_ANY.store(false, Ordering::Relaxed);
            ghost_overlay_hide();
            return;
        }
        // 已经整块藏在面板/折叠条下面的图标不能再补画到屏幕上（折叠态的残影就是从这里来的）
        let gs: Vec<Ghost> = GHOSTS
            .lock()
            .map(|g| g.iter().filter(|g| !snap.fully_hidden(&g.rect)).cloned().collect())
            .unwrap_or_default();
        if gs.is_empty() {
            ghost_overlay_hide();
        } else {
            ghost_overlay_show(lv, &gs);
        }
    }
}

/// 顶层定格浮窗的硬性兜底：只要浮窗还显示着，就挂一个短周期定时器；
/// Explorer 在补间结束后可能不再发任何 WM_PAINT，没有这个定时器浮窗会永久留在屏幕上。
unsafe fn ghost_timer_arm() {
    unsafe {
        let h = DOCK_WND.load(Ordering::Acquire);
        if h != 0 {
            let _ = SetTimer(Some(HWND(h as *mut c_void)), GHOST_TIMER_ID, 120, None);
        }
    }
}

unsafe fn ghost_timer_kill() {
    unsafe {
        let h = DOCK_WND.load(Ordering::Acquire);
        if h != 0 {
            let _ = KillTimer(Some(HWND(h as *mut c_void)), GHOST_TIMER_ID);
        }
    }
}

unsafe fn ghost_timer_tick() {
    unsafe {
        let lv_raw = LV.load(Ordering::Acquire);
        if lv_raw == 0 {
            ghost_overlay_hide();
            ghost_timer_kill();
            return;
        }
        if !GHOST_ANY.load(Ordering::Relaxed) {
            ghost_overlay_hide();
            ghost_timer_kill();
            return;
        }
        let lv = HWND(lv_raw as *mut c_void);
        let age = GetTickCount64().saturating_sub(GHOST_TICK.load(Ordering::Relaxed));
        let snap = load_snap(lv);
        let (empty, hidden_all) = match GHOSTS.lock() {
            Ok(gs) => (gs.is_empty(), gs.iter().all(|g| snap.fully_hidden(&g.rect))),
            Err(_) => (true, true),
        };
        if empty || hidden_all || snap.pin_count > 0 || age > GHOST_GRACE_MS {
            if let Ok(mut gs) = GHOSTS.lock() {
                gs.clear();
            }
            GHOST_ANY.store(false, Ordering::Relaxed);
            ghost_overlay_hide();
            ghost_timer_kill();
            return;
        }
        ghost_overlay_sync(lv);
    }
}

/// Explorer 窗口 DC 整屏默认绘制帧（不走 ITEMPREPAINT）：这一帧的长文件名标签会溢出格子
static SPECIAL_WINDOW_DC_FRAME: AtomicBool = AtomicBool::new(false);
/// 标记「等当前绘制帧结束后补一次常规重绘」，把溢出格子的长标签收回成 2 行省略号
static LABEL_FIX_PENDING: AtomicBool = AtomicBool::new(false);
/// 上次安排标签补救重绘的时刻：防止异常情况下连续窗口 DC 帧把重绘打成死循环
static LABEL_FIX_AT: AtomicU64 = AtomicU64::new(0);
const LABEL_FIX_TIMER_ID: usize = 0x4C46;
const LABEL_FIX_MS: u32 = 40;

/// 当前绘制帧结束后，由 dock 消息窗口的定时器补一次整面刷新（不在绘制回调里重入 UpdateWindow）
unsafe fn schedule_label_fix() {
    unsafe {
        let now = GetTickCount64();
        let last = LABEL_FIX_AT.load(Ordering::Relaxed);
        if now.saturating_sub(last) < 400 {
            return;
        }
        LABEL_FIX_AT.store(now, Ordering::Relaxed);
        LABEL_FIX_PENDING.store(true, Ordering::Release);
        let dock = DOCK_WND.load(Ordering::Acquire);
        if dock != 0 {
            let _ = SetTimer(Some(HWND(dock as *mut c_void)), LABEL_FIX_TIMER_ID, LABEL_FIX_MS, None);
        }
    }
}

/// 子类化 SHELLDLL_DefView：先让 Explorer 自己处理 NM_CUSTOMDRAW，再在同一个绘制 DC 上追加面板与裁剪。
unsafe extern "system" fn defview_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    unsafe {
        let ret = DefSubclassProc(hwnd, msg, wparam, lparam);
        if msg != WM_NOTIFY {
            return ret;
        }
        if !shared_fresh() {
            go_dormant();
            return ret;
        }
        WAS_ACTIVE.store(true, Ordering::Release);
        let lv_raw = LV.load(Ordering::Acquire);
        if lv_raw == 0 {
            return ret;
        }
        let cd = &mut *(lparam.0 as *mut NMLVCUSTOMDRAW);
        if cd.nmcd.hdr.hwndFrom.0 as isize != lv_raw || cd.nmcd.hdr.code as u32 != NM_CUSTOMDRAW {
            return ret;
        }
        let lv = HWND(lv_raw as *mut c_void);
        let stage = cd.nmcd.dwDrawStage.0;
        if stage == CDDS_PREPAINT.0 {
            // Explorer 在 WM_SETREDRAW 恢复后的焦点切换里会直接向桌面列表的窗口 DC 做整屏
            // 刷新（不经过子类化、每次都不发 ITEMPREPAINT）。这种帧若照常返回
            // NOTIFYITEMDRAW，ListView 一颗图标都不画 —— 围栏里的快捷方式整片消失。
            // 改为让 Explorer 走默认绘制（图标照常画），只在 POSTPAINT 把面板盖回
            // 「归属图标以外的可见区」。
            let special =
                windows::Win32::Graphics::Gdi::WindowFromDC(cd.nmcd.hdc).0 as usize == lv.0 as usize;
            SPECIAL_WINDOW_DC_FRAME.store(special, Ordering::Release);
            if special {
                let snap = load_snap(lv);
                if let Ok(mut ft) = FRAME_TARGETS.lock() {
                    ft.clear();
                }
                if let Ok(mut g) = SNAP.lock() {
                    *g = Some(snap);
                }
                CLIP_ACTIVE.store(false, Ordering::Relaxed);
                return LRESULT(ret.0 | CDRF_NOTIFYPOSTPAINT as isize);
            }
            // 一帧开始：抓一份一致的隐藏矩形 / 钉子 / 面板快照，整帧绘制都按它来；
            // 先在同一 DC 上画面板，再把「可见区」设成整帧的全局裁剪区：
            // 之后 Explorer 画的图标、标签文字、光晕等一律只在面板没盖住的地方出现
            let snap = load_snap(lv);
            let hdc = cd.nmcd.hdc;
            draw_panels(lv, hdc, &snap);
            if snap.pin_count == 0 && snap.panel_count > 0 && GHOST_ANY.load(Ordering::Relaxed) {
                let expired = GetTickCount64().saturating_sub(GHOST_TICK.load(Ordering::Relaxed)) > GHOST_GRACE_MS;
                if let Ok(mut gs) = GHOSTS.lock() {
                    if expired {
                        gs.clear();
                        GHOST_ANY.store(false, Ordering::Relaxed);
                    } else {
                        for g in gs.iter() {
                            if !snap.fully_hidden(&g.rect) {
                                draw_ghost_rect(hdc, g);
                            }
                        }
                    }
                }
            }
            if let Ok(mut ft) = FRAME_TARGETS.lock() {
                ft.clear();
            }
            if let Ok(mut g) = SNAP.lock() {
                *g = Some(snap);
            }
            CLIP_ACTIVE.store(false, Ordering::Relaxed);
            // 需要逐项回调（钉子平移 / 整项跳过）和整帧结束回调（盖掉漏画的图标、恢复 DC）
            return LRESULT(ret.0 | CDRF_NOTIFYITEMDRAW as isize | CDRF_NOTIFYPOSTPAINT as isize);
        }
        if stage == CDDS_POSTPAINT.0 {
            let hdc = cd.nmcd.hdc;
            // Explorer 直接用窗口 DC 做整屏默认绘制（WM_SETREDRAW 恢复后的焦点切换 / 拖放收尾）：
            // 这一帧不走 ITEMPREPAINT，ListView 会把长文件名按全文换成 5 行以上、越出格子盖住下一行图标。
            // 这里检测到有归属图标溢出格子时，等这帧结束补一次常规重绘（常规帧由 Explorer 自己把
            // 标签收成 2 行省略号）——否则长名字会一直压在邻居图标上，直到下次无关刷新。
            let special_frame = SPECIAL_WINDOW_DC_FRAME.swap(false, Ordering::AcqRel);
            if CLIP_ACTIVE.swap(false, Ordering::Relaxed) {
                let s = SAVED_DC.load(Ordering::Relaxed);
                if s != 0 {
                    let _ = RestoreDC(hdc, s);
                }
            }
            // Explorer 画标签 / 文字时会另建或重置 DC 裁剪，图标标签可能越过裁剪线画进
            // 标题栏或面板下面。整帧结束前把「应被面板盖住」的区域再用同一帧的面板
            // 像素盖一遍，保证任何情况下图标都不会漏到预定的可见区之外。
            let Some(snap) = snap_shared() else { return ret };
            if snap.panel_count > 0 && snap.cover_count > 0 {
                let mut wo = POINT::default();
                let _ = windows::Win32::Graphics::Gdi::GetWindowOrgEx(hdc, &mut wo);
                // 面板只遮盖它真正画出来的可见区域（cover）。折叠态面板只有一条标题栏，
                // 围栏主体区域是开放桌面，绝不能把 hidden 全矩形再刷一遍壁纸（那会把
                // 其它桌面快捷方式整块抹掉）。
                let cov = cover_region(&snap, wo);
                if !cov.0.is_null() {
                    // 面板还要盖住不归属任何围栏的桌面图标（拖到图标网格上时不能透出来），
                    // 但归属图标本身必须留在面板之上：把所有归属图标的目标矩形合成一个
                    // region 后一次性从覆盖区里扣掉，避免每颗图标各分配 / 销毁一个 GDI region
                    let keep_rgn = CreateRectRgn(0, 0, 0, 0);
                    let tmp_rgn = CreateRectRgn(0, 0, 0, 0);
                    if !keep_rgn.0.is_null() {
                        for ki in 0..snap.keep_count {
                            let idx = snap.keep[ki] as usize;
                            let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
                            let ok = SendMessageW(
                                lv,
                                LVM_GETITEMRECT,
                                Some(WPARAM(idx)),
                                Some(LPARAM(&mut rc as *mut RECT as isize)),
                            )
                            .0 != 0;
                            if !ok || rc.right <= rc.left || rc.bottom <= rc.top {
                                continue;
                            }
                            let (mut dx, mut dy) = (0i32, 0i32);
                            if let Some((tx, ty)) = snap.pin_target(idx) {
                                let mut pt = POINT::default();
                                let got = SendMessageW(
                                    lv,
                                    LVM_GETITEMPOSITION,
                                    Some(WPARAM(idx)),
                                    Some(LPARAM(&mut pt as *mut POINT as isize)),
                                )
                                .0 != 0;
                                if got {
                                    dx = tx - pt.x;
                                    dy = ty - pt.y;
                                }
                            }
                            let t = shift_rect(rc, dx, dy);
                            add_rect_rgn_reuse(
                                keep_rgn,
                                tmp_rgn,
                                RECT {
                                    left: t.left - wo.x,
                                    top: t.top - wo.y,
                                    right: t.right - wo.x,
                                    bottom: t.bottom - wo.y,
                                },
                            );
                        }
                        let _ = CombineRgn(Some(cov), Some(cov), Some(keep_rgn), RGN_DIFF);
                    }
                    if !keep_rgn.0.is_null() {
                        let _ = DeleteObject(HGDIOBJ(keep_rgn.0));
                    }
                    if !tmp_rgn.0.is_null() {
                        let _ = DeleteObject(HGDIOBJ(tmp_rgn.0));
                    }
                    let sd = SaveDC(hdc);
                    let _ = SelectClipRgn(hdc, Some(cov));
                    draw_panels(lv, hdc, &snap);
                    if sd != 0 {
                        let _ = RestoreDC(hdc, sd);
                    }
                    let _ = DeleteObject(HGDIOBJ(cov.0));
                }
            }
            if snap.pin_count > 0 {
                let targets = FRAME_TARGETS.lock().map(|g| g.clone()).unwrap_or_default();
                if !targets.is_empty() {
                    let old = GHOSTS.lock().map(|g| g.clone()).unwrap_or_default();
                    let old_all_hidden = !old.is_empty() && old.iter().all(|g| snap.fully_hidden(&g.rect));
                    let mut fresh: Vec<Ghost> = Vec::with_capacity(targets.len());
                    for (spec, rc) in targets {
                        if fresh.iter().any(|g| g.spec == spec) {
                            continue;
                        }
                        let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
                        if w <= 0 || h <= 0 {
                            continue;
                        }
                        let mut px = Vec::with_capacity((w * h) as usize);
                        if capture_hdc_rect(hdc, rc, &mut px) {
                            fresh.push(Ghost { spec, rect: rc, w, h, px: Arc::new(px) });
                        }
                    }
                    if !fresh.is_empty() {
                        if let Ok(mut gs) = GHOSTS.lock() {
                            *gs = fresh;
                        }
                        GHOST_TICK.store(GetTickCount64(), Ordering::Relaxed);
                        GHOST_ANY.store(true, Ordering::Relaxed);
                    } else if old_all_hidden {
                        // 这一帧所有钉住项都被裁掉了（例如拖到顶边折叠）：旧定格像素立刻作废
                        if let Ok(mut gs) = GHOSTS.lock() {
                            gs.clear();
                        }
                        GHOST_ANY.store(false, Ordering::Relaxed);
                    }
                }
            }
            if special_frame {
                // 不管有没有长名字都补一次常规重绘：窗口 DC 帧的标签排版不可控（长文件名会铺成
                // 5 行以上），而常规帧由 Explorer 自己把标签收进 2 行 + 省略号。该帧只在
                // Explorer 自己整面刷新时出现，补一次重绘开销可接受。
                schedule_label_fix();
            }
            return ret;
        }
        if stage == CDDS_ITEMPREPAINT.0 {
            // Explorer 自己决定跳过这一项（例如完全不在无效区里）
            if ret.0 as u32 & CDRF_SKIPDEFAULT != 0 {
                return ret;
            }
            let Some(snap) = snap_shared() else { return ret };
            let item = cd.nmcd.rc;
            if item.right <= item.left || item.bottom <= item.top {
                return ret;
            }
            let spec = cd.nmcd.dwItemSpec;
            // 这一项马上会被重画（无论是否钉住）：先撤掉它的旧定格像素，避免拖拽期间
            // 某一帧该图标被裁掉（完全藏进折叠条 / 面板下）后，旧像素还被 WM_PAINT 补回屏幕上。
            // 若钉住且可见，下面的 FRAME_TARGETS 会在 POSTPAINT 用这一帧的新像素重新登记。
            if GHOST_ANY.load(Ordering::Relaxed) {
                if let Ok(mut gs) = GHOSTS.lock() {
                    gs.retain(|g| g.spec != spec);
                    if gs.is_empty() {
                        GHOST_ANY.store(false, Ordering::Relaxed);
                    }
                }
            }
            // 拖动 / 缩放围栏期间：把这一项画在「钉住的目标位置」上（对标 Fences 关闭图标移动补间）
            let (mut dx, mut dy) = (0i32, 0i32);
            let mut pinned = false;
            if let Some((tx, ty)) = snap.pin_target(spec) {
                pinned = true;
                let mut pt = POINT::default();
                let r = SendMessageW(
                    lv,
                    LVM_GETITEMPOSITION,
                    Some(WPARAM(spec)),
                    Some(LPARAM(&mut pt as *mut POINT as isize)),
                )
                .0;
                if r != 0 {
                    dx = tx - pt.x;
                    dy = ty - pt.y;
                }
            }
            // 只给「真正被钉子移动的归属图标」截取定格像素：非归属图标（尤其被面板盖住整项跳过、
            // 根本没画进 DC 的项）抓到的只会是空白黑像素，松手后浮窗会显示成黑块。
            if pinned && (dx != 0 || dy != 0) && !snap.fully_hidden(&shift_rect(item, dx, dy)) {
                if let Ok(mut ft) = FRAME_TARGETS.lock() {
                    ft.push((spec, shift_rect(item, dx, dy)));
                }
            }
            if snap.is_kept(spec) && snap.fully_hidden(&shift_rect(item, dx, dy)) {
                // 归属图标整块落在围栏的隐藏区里（折叠态 / 卷帘未盖到的部分）：整项跳过。
                // 非归属的普通桌面图标不受隐藏区约束 —— 折叠态围栏只有一条标题栏，
                // 主体区域是开放桌面，其它快捷方式必须照常显示。
                return LRESULT(ret.0 | CDRF_SKIPDEFAULT as isize);
            }
            let rect = shift_rect(item, dx, dy);
            if !snap.is_kept(spec) && snap.fully_covered(&rect) {
                // 不属于任何围栏的桌面图标整块落在面板下面：不画（面板是容器，盖住身后的桌面图标）
                return LRESULT(ret.0 | CDRF_SKIPDEFAULT as isize);
            }
            if !snap.is_kept(spec) && snap.intersects_cover(&rect) {
                // 非归属图标只有一部分压在面板上：绝不能整项照画 —— Explorer 会把标签文字重置裁剪后
                // 画到面板上，又被 POSTPAINT 的「归属图标保留洞」挡在覆盖之外，结果面板里透出半截
                // 别的图标文字。这里把面板区域从 DC 裁剪里扣掉，只画露在面板外面的部分。
                let hdc = cd.nmcd.hdc;
                let saved = SaveDC(hdc);
                if saved != 0 {
                    let mut wo = POINT::default();
                    let _ = windows::Win32::Graphics::Gdi::GetWindowOrgEx(hdc, &mut wo);
                    let cov = cover_region(&snap, wo);
                    if !cov.0.is_null() {
                        let _ = windows::Win32::Graphics::Gdi::ExtSelectClipRgn(hdc, Some(cov), RGN_DIFF);
                        let _ = DeleteObject(HGDIOBJ(cov.0));
                        SAVED_DC.store(saved, Ordering::Relaxed);
                        CLIP_ACTIVE.store(true, Ordering::Relaxed);
                        return LRESULT(ret.0 | CDRF_NOTIFYPOSTPAINT as isize);
                    }
                    let _ = RestoreDC(hdc, saved);
                }
            }
            // 归属图标只有一部分落在隐藏区（卷帘展开 / 收起中途跨过裁剪线的行、以及拖拽中被
            // 钉住平移的图标）：整项照画会把标签画到标题条外、图标叠在面板上，整项跳过又会让
            // 还该露出的半截突然消失。按 hidden 把 DC 裁剪扣掉，只画标题条上方的可见部分。
            let partial_hidden = snap.is_kept(spec) && snap.intersects_hidden(&rect);
            let pinned_shift = dx != 0 || dy != 0;
            // 归属图标的长文件名标签：Explorer 按全文换很多行（5 行以上），超出 91px 格子高度
            // 直接盖住下一行图标（标签矩形随文字变高，LVM_GETITEMRECT 的整项矩形也跟着超出）。
            // 把该项绘制裁剪到自己的格子里，标签只保留能完整放下的行数（对标 Fences 逐项裁剪
            // rcIconClipped），避免长名字压住邻居。
            let mut cell_clip: Option<RECT> = None;
            if snap.is_kept(spec) && snap.cell_w > 0 && snap.cell_h > 0 {
                let cell_bottom = item.top + snap.cell_h;
                if item.bottom > cell_bottom {
                    let line_h = icon_title_line_h().max(1);
                    let label_top = item_label_top(lv, spec)
                        .filter(|&t| t > item.top && t < cell_bottom)
                        .unwrap_or(cell_bottom - 2 * line_h);
                    let lines = ((cell_bottom - label_top) / line_h).max(0);
                    let bottom = (label_top + lines * line_h).min(cell_bottom).max(item.top);
                    cell_clip = Some(RECT {
                        left: item.left,
                        top: item.top,
                        right: item.left + snap.cell_w,
                        bottom,
                    });
                }
            }
            if !partial_hidden && !pinned_shift && cell_clip.is_none() {
                // 不需要裁剪也不需要平移：完全不干预 Explorer 的绘制
                return ret;
            }
            let hdc = cd.nmcd.hdc;
            let saved = SaveDC(hdc);
            if saved == 0 {
                return ret;
            }
            if pinned_shift {
                // 平移 DC 原点：图标和文字整体画到目标位置。Explorer 内部的补间仍在进行，
                // 但每一帧都按「目标 - 当前实际位置」重新算偏移，所以看起来纹丝不动地跟着面板。
                let mut vo = POINT::default();
                let _ = GetViewportOrgEx(hdc, &mut vo);
                let _ = SetViewportOrgEx(hdc, vo.x + dx, vo.y + dy, None);
            }
            // 设备坐标偏移 = 视口原点 - 窗口原点（钉子平移后视口原点已包含 dx/dy）
            let mut vo_now = POINT::default();
            let mut wo_now = POINT::default();
            let _ = GetViewportOrgEx(hdc, &mut vo_now);
            let _ = windows::Win32::Graphics::Gdi::GetWindowOrgEx(hdc, &mut wo_now);
            let dev_x = vo_now.x - wo_now.x;
            let dev_y = vo_now.y - wo_now.y;
            if partial_hidden {
                let hr = hidden_region(&snap, POINT { x: -dev_x, y: -dev_y });
                if !hr.0.is_null() {
                    let _ = windows::Win32::Graphics::Gdi::ExtSelectClipRgn(hdc, Some(hr), RGN_DIFF);
                    let _ = DeleteObject(HGDIOBJ(hr.0));
                }
            }
            if let Some(cell) = cell_clip {
                let rgn = CreateRectRgn(
                    cell.left + dev_x,
                    cell.top + dev_y,
                    cell.right + dev_x,
                    cell.bottom + dev_y,
                );
                if !rgn.0.is_null() {
                    let _ = windows::Win32::Graphics::Gdi::ExtSelectClipRgn(
                        hdc,
                        Some(rgn),
                        windows::Win32::Graphics::Gdi::RGN_AND,
                    );
                    let _ = DeleteObject(HGDIOBJ(rgn.0));
                }
            }
            SAVED_DC.store(saved, Ordering::Relaxed);
            CLIP_ACTIVE.store(true, Ordering::Relaxed);
            return LRESULT(ret.0 | CDRF_NOTIFYPOSTPAINT as isize);
        }
        if stage == CDDS_ITEMPOSTPAINT.0 {
            // 这一项画完：恢复 DC 原点，避免影响下一项和选择框等后续绘制
            if CLIP_ACTIVE.swap(false, Ordering::Relaxed) {
                let _ = RestoreDC(cd.nmcd.hdc, SAVED_DC.load(Ordering::Relaxed));
            }
            return ret;
        }
        ret
    }
}

/// 借 WH_GETMESSAGE 钩子把子类化搬到 shell 的 UI 线程上执行（窗口只能由创建它的线程子类化）
unsafe extern "system" fn install_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        if code >= 0 {
            try_subclass();
        }
        CallNextHookEx(None, code, wparam, lparam)
    }
}

/// 屏幕坐标点是否落在面板实际可见区域里（图标在那里被面板盖住，点击不该打到背后的图标）。
/// 不能用 hidden 矩形：折叠态围栏的 hidden 是整块围栏矩形（用来隐藏归属图标），
/// 但面板只占标题栏一条，主体区域是开放桌面，其它快捷方式仍要能点。
///
/// 归属图标（keep）是画在面板之上的：即使它的格子压在面板矩形里，也必须让列表视图
/// 正常命中它——否则围栏里的图标无法被选中、拖出（跨栏/拖到桌面）或双击打开。
unsafe fn point_hidden(x: i32, y: i32) -> bool {
    unsafe {
        if !shared_fresh() {
            return false;
        }
        let lv_raw = LV.load(Ordering::Acquire);
        if lv_raw == 0 {
            return false;
        }
        let lv = HWND(lv_raw as *mut c_void);
        // 复用按版本缓存的快照：命中测试（悬停提示 / 拖放落点）按鼠标事件频繁调用，
        // 不再每次都整块拷贝 SharedState + 重建 Snapshot
        let snap = load_snap(lv);
        if snap.version == 0 {
            return false;
        }
        let mut cpt = POINT { x, y };
        if !ScreenToClient(lv, &mut cpt).as_bool() {
            return false;
        }
        // 只有落在某块面板实际可见区域里才可能被遮挡（折叠态面板只有标题条）
        let mut in_panel = false;
        for i in 0..snap.cover_count {
            let c = snap.cover[i];
            if cpt.x >= c[0] && cpt.x < c[0] + c[2] && cpt.y >= c[1] && cpt.y < c[1] + c[3] {
                in_panel = true;
                break;
            }
        }
        if !in_panel {
            return false;
        }
        // 面板矩形内的归属图标仍然可点：按它的真实（或钉住后的）项矩形把点排除出隐藏区
        if snap.keep_count == 0 {
            return true;
        }
        for ki in 0..snap.keep_count {
            let idx = snap.keep[ki] as usize;
            let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            let ok = SendMessageW(
                lv,
                LVM_GETITEMRECT,
                Some(WPARAM(idx)),
                Some(LPARAM(&mut rc as *mut RECT as isize)),
            )
            .0 != 0;
            if !ok || rc.right <= rc.left || rc.bottom <= rc.top {
                continue;
            }
            let (mut dx, mut dy) = (0i32, 0i32);
            if let Some((tx, ty)) = snap.pin_target(idx) {
                let mut pt = POINT::default();
                let got = SendMessageW(
                    lv,
                    LVM_GETITEMPOSITION,
                    Some(WPARAM(idx)),
                    Some(LPARAM(&mut pt as *mut POINT as isize)),
                )
                .0 != 0;
                if got {
                    dx = tx - pt.x;
                    dy = ty - pt.y;
                }
            }
            let r = shift_rect(rc, dx, dy);
            if snap.fully_hidden(&r) {
                continue;
            }
            if cpt.x >= r.left && cpt.x < r.right && cpt.y >= r.top && cpt.y < r.bottom {
                return false;
            }
        }
        true
    }
}

/// 子类化桌面 SysListView32（对标 Fences 的 HitTestedItem）：
/// - `WM_NCHITTEST`：落在隐藏区域的点击对列表视图「透明」，让给下面的桌面/围栏；
/// - `LVM_HITTEST`：Explorer 自己做命中测试（悬停提示、OLE 拖放落点等）时，
///   隐藏区域内的图标一律视为「没点到」，避免把文件拖到看不见的图标上。
unsafe extern "system" fn listview_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    unsafe {
        let ret = DefSubclassProc(hwnd, msg, wparam, lparam);
        if msg == 0x000B {
            // WM_SETREDRAW：跟踪 Explorer 对桌面列表的重绘开关，避免在它关闭重绘的
            // 原子更新中间态里强制重入 WM_PAINT（拖入新图标时整面闪烁的根源）
            if wparam.0 == 0 {
                REDRAW_OFF.store(true, Ordering::Release);
            } else {
                REDRAW_OFF.store(false, Ordering::Release);
                REDRAW_ON_TICK.store(GetTickCount64(), Ordering::Release);
            }
        }
        let interested = msg == 0x000F || msg == WM_NCHITTEST || msg == LVM_HITTEST;
        if !interested {
            return ret;
        }
        if !shared_fresh() {
            go_dormant();
            return ret;
        }
        WAS_ACTIVE.store(true, Ordering::Release);
        if msg == 0x000F {
            // Explorer 松手后的移动补间帧不经过 NM_CUSTOMDRAW（拿不到 PREPAINT），
            // 只走 ListView 自己的 WM_PAINT 把目标区擦空：这里在它画完后把最后一帧
            // 钉住绘制的图标像素补回窗口 DC，直到 Explorer 恢复该项的正常绘制。
            let snap = load_snap(hwnd);
            let visible: Vec<Ghost> = GHOSTS
                .lock()
                .map(|gs| gs.iter().filter(|g| !snap.fully_hidden(&g.rect)).cloned().collect())
                .unwrap_or_default();
            if !visible.is_empty() {
                let hdc = GetDC(Some(hwnd));
                if !hdc.0.is_null() {
                    for g in visible.iter() {
                        draw_ghost_rect(hdc, g);
                    }
                    let _ = ReleaseDC(Some(hwnd), hdc);
                }
            }
            ghost_overlay_sync(hwnd);
        }
        if msg == WM_NCHITTEST {
            let x = (lparam.0 as u16 as i16) as i32;
            let y = ((lparam.0 >> 16) as u16 as i16) as i32;
            if point_hidden(x, y) {
                let p = shared_ptr();
                if !p.is_null() {
                    std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).last_passthrough_tick), GetTickCount64());
                }
                return LRESULT(-1); // HTTRANSPARENT
            }
        } else if msg == LVM_HITTEST && lparam.0 != 0 && ret.0 >= 0 {
            let info = &mut *(lparam.0 as *mut LVHITTESTINFO);
            let mut pt = info.pt;
            let _ = ClientToScreen(hwnd, &mut pt);
            if point_hidden(pt.x, pt.y) {
                info.iItem = -1;
                return LRESULT(-1);
            }
        }
        ret
    }
}

/// LVHITTESTINFO（Win64 布局），只用于改写命中结果
#[allow(non_snake_case)]
#[repr(C)]
struct LVHITTESTINFO {
    pt: POINT,
    flags: u32,
    iItem: i32,
    iSubItem: i32,
    iGroup: i32,
}

const LVM_HITTEST: u32 = 0x1012;

unsafe fn try_subclass() {
    unsafe {
        if INSTALLED.load(Ordering::Acquire) {
            return;
        }
        let Some((dv, lv)) = find_listview() else { return };
        LV.store(lv.0 as isize, Ordering::Release);
        if let Ok(mut g) = SNAP_CACHE.lock() {
            *g = None;
        }
        let ok_dv = SetWindowSubclass(dv, Some(defview_subclass), 1, 0).as_bool();
        let ok_lv = SetWindowSubclass(lv, Some(listview_subclass), 2, 0).as_bool();
        INSTALLED.store(ok_dv && ok_lv, Ordering::Release);
    }
}

/// 在任意线程上调用：装一个临时钩子并唤醒 shell UI 线程的消息队列，让它执行 try_subclass
unsafe fn install_on_ui_thread() {
    unsafe {
        if INSTALLED.load(Ordering::Acquire) {
            // 已安装但窗口被重建（DefView 换代）时重新挂
            let lv = LV.load(Ordering::Acquire);
            if lv != 0 && IsWindow(Some(HWND(lv as *mut c_void))).as_bool() {
                return;
            }
            INSTALLED.store(false, Ordering::Release);
            LV.store(0, Ordering::Release);
        }
        let Some((_dv, lv)) = find_listview() else { return };
        let tid = GetWindowThreadProcessId(lv, None);
        let hinst = HINST.load(Ordering::Acquire) as *mut c_void;
        let Ok(hook) = SetWindowsHookExW(WH_GETMESSAGE, Some(install_hook), Some(HINSTANCE(hinst)), tid) else {
            return;
        };
        let _ = PostMessageW(Some(lv), WM_NULL, WPARAM(0), LPARAM(0));
        for _ in 0..100 {
            if INSTALLED.load(Ordering::Acquire) {
                break;
            }
            Sleep(10);
        }
        let _ = UnhookWindowsHookEx(hook);
    }
}

/// 本 DLL 实际使用的名字（按自身文件名推导，见 names_for）；各字段为以 0 结尾的 UTF-16
static NAMES: OnceLock<(Vec<u16>, Vec<u16>, Vec<u16>, Vec<u16>)> = OnceLock::new();
fn names() -> &'static (Vec<u16>, Vec<u16>, Vec<u16>, Vec<u16>) {
    NAMES.get_or_init(|| unsafe {
        use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
        let mut buf = [0u16; 520];
        let n = GetModuleFileNameW(Some(HMODULE(HINST.load(Ordering::Acquire) as *mut c_void)), &mut buf) as usize;
        let path = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
        let stem = std::path::Path::new(&path)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let n = names_for(&stem);
        (wide(&n.shared), wide(&n.wnd), wide(&n.msg), wide(&n.ack))
    })
}

use windows::Win32::UI::Controls::{
    CDDS_ITEMPOSTPAINT, CDDS_ITEMPREPAINT, CDDS_POSTPAINT, CDDS_PREPAINT, CDRF_NOTIFYITEMDRAW, CDRF_NOTIFYPOSTPAINT,
    CDRF_SKIPDEFAULT, NMLVCUSTOMDRAW, NM_CUSTOMDRAW,
};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowThreadProcessId, IsWindow, IsWindowVisible, KillTimer, SetTimer, ShowWindow,
    SW_HIDE, WM_NCHITTEST, WM_NOTIFY, WM_TIMER,
};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::{GetCurrentProcessId, Sleep};

// ---------------------------------------------------------------- 重绘 & 消息窗口（DLL 自己的线程）

/// 把「钉住图标」的真实项矩形与平移后的目标矩形都标成无效。
///
/// ListView 只绘制与无效区相交的项：拖动围栏时真实图标位置一直停在拖动起点，画面靠钉子
/// 平移到目标位置。如果只无效化目标区（面板新位置），ListView 认为真实位置的项不在
/// 重绘范围内，直接跳过它 —— 快捷方式整颗消失，直到松手后真实位置被提交才重新出现。
/// 这里在同一进程内用 LVM_GETITEMRECT 拿到项矩形：真实位置让 ListView 把该项纳入绘制，
/// 目标位置让平移后的像素落在本次 WM_PAINT 的裁剪区内。
unsafe fn add_rect_rgn(rgn: HRGN, r: RECT) {
    unsafe {
        if r.right <= r.left || r.bottom <= r.top {
            return;
        }
        let one = CreateRectRgn(r.left, r.top, r.right, r.bottom);
        if !one.0.is_null() {
            let _ = CombineRgn(Some(rgn), Some(rgn), Some(one), RGN_OR);
            let _ = DeleteObject(HGDIOBJ(one.0));
        }
    }
}

/// 把「钉住图标」的真实项矩形与平移后的目标矩形并进更新区 region。
unsafe fn add_pinned_items_to_rgn(lv: HWND, s: &SharedState, rgn: HRGN) {
    unsafe {
        let tmp = CreateRectRgn(0, 0, 0, 0);
        let pc = (s.pin_count as usize).min(MAX_PINS);
        for i in 0..pc {
            let idx = s.pins[i][0];
            if idx < 0 {
                continue;
            }
            // LVM_GETITEMRECT：rc.left 作为入参指定矩形类型，0 = LVIR_BOUNDS（图标 + 文字整项）
            let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            let ok = SendMessageW(
                lv,
                LVM_GETITEMRECT,
                Some(WPARAM(idx as usize)),
                Some(LPARAM(&mut rc as *mut RECT as isize)),
            )
            .0 != 0;
            if !ok || rc.right <= rc.left || rc.bottom <= rc.top {
                continue;
            }
            add_rect_rgn_reuse(rgn, tmp, rc);
            let mut pt = POINT::default();
            let got_pos = SendMessageW(
                lv,
                LVM_GETITEMPOSITION,
                Some(WPARAM(idx as usize)),
                Some(LPARAM(&mut pt as *mut POINT as isize)),
            )
            .0 != 0;
            if got_pos {
                let dx = s.pins[i][1] - pt.x;
                let dy = s.pins[i][2] - pt.y;
                if dx != 0 || dy != 0 {
                    add_rect_rgn_reuse(
                        rgn,
                        tmp,
                        RECT {
                            left: rc.left + dx,
                            top: rc.top + dy,
                            right: rc.right + dx,
                            bottom: rc.bottom + dy,
                        },
                    );
                }
            }
        }
        if !tmp.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(tmp.0));
        }
    }
}



/// 记下「待补画」并在自己的消息窗口上挂 20ms 重试定时器：等 Explorer 重新打开列表重绘后再画
unsafe fn defer_paint() {
    unsafe {
        PAINT_DEFERRED.store(true, Ordering::Release);
        let dock = DOCK_WND.load(Ordering::Acquire);
        if dock != 0 {
            let _ = SetTimer(Some(HWND(dock as *mut c_void)), PAINT_RETRY_TIMER_ID, PAINT_RETRY_MS, None);
        }
    }
}

/// 返回 false = 本次因 Explorer 关闭了列表重绘而推迟（调用方不得回执已画）
unsafe fn redraw_now(lv: HWND, s: &SharedState) -> bool {
    unsafe {
        let count = if s.dirty_full != 0 { 0 } else { (s.dirty_count as usize).min(MAX_DIRTY) };
        if REDRAW_OFF.load(Ordering::Acquire) {
            defer_paint();
            return false;
        }
        if GetTickCount64().saturating_sub(REDRAW_ON_TICK.load(Ordering::Acquire)) < REDRAW_SETTLE_MS {
            defer_paint();
            return false;
        }
        if s.dirty_full != 0 || count == 0 {
            let _ = RedrawWindow(Some(lv), None, None, RDW_INVALIDATE | RDW_UPDATENOW);
            if REDRAW_OFF.load(Ordering::Acquire) {
                defer_paint();
                return false;
            }
            return true;
        }
        // 必须一次性把「脏面板块 + 被钉住项的真实矩形与目标矩形」合成同一个 region，
        // 用单次 InvalidateRgn 提交，再 UpdateWindow：
        // 逐块 RedrawWindow(RDW_INVALIDATE) 会在两次调用之间被 shell UI 线程插入一次
        // WM_PAINT —— 那一帧只擦过面板脏带、没有把钉住项算进更新区，ListView 不会给该项
        // 发 ITEMPREPAINT，图标就会整颗消失一两帧（快速拖动时的闪烁）。
        let rgn = CreateRectRgn(0, 0, 0, 0);
        if rgn.0.is_null() {
            let _ = RedrawWindow(Some(lv), None, None, RDW_INVALIDATE | RDW_UPDATENOW);
            if REDRAW_OFF.load(Ordering::Acquire) {
                defer_paint();
                return false;
            }
            return true;
        }
        let tmp_rgn = CreateRectRgn(0, 0, 0, 0);
        for i in 0..count {
            let r = s.dirty[i];
            if r[2] > r[0] && r[3] > r[1] {
                add_rect_rgn_reuse(
                    rgn,
                    tmp_rgn,
                    RECT { left: r[0], top: r[1], right: r[2], bottom: r[3] },
                );
            }
        }
        if !tmp_rgn.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(tmp_rgn.0));
        }
        if s.pin_count > 0 {
            add_pinned_items_to_rgn(lv, s, rgn);
        }
        let _ = InvalidateRgn(lv, Some(rgn), false);
        let _ = DeleteObject(HGDIOBJ(rgn.0));
        let _ = UpdateWindow(lv);
        // 强制 UpdateWindow 期间 Explorer 恰好关掉重绘（或本来就已经关着）：结果不可信，补画
        if REDRAW_OFF.load(Ordering::Acquire) {
            defer_paint();
            return false;
        }
        true
    }
}

/// 共享状态里是否还有没被画掉的脏区
fn has_dirty(s: &SharedState) -> bool {
    s.dirty_full != 0 || s.dirty_count > 0
}

unsafe extern "system" fn msg_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_TIMER && wparam.0 == PAINT_RETRY_TIMER_ID {
            // 补画重试：Explorer 尚未恢复重绘、或刚恢复还在自己刷新就等下一拍
            let ready = !REDRAW_OFF.load(Ordering::Acquire)
                && GetTickCount64().saturating_sub(REDRAW_ON_TICK.load(Ordering::Acquire)) >= REDRAW_SETTLE_MS;
            if ready {
                let _ = KillTimer(Some(hwnd), PAINT_RETRY_TIMER_ID);
                if PAINT_DEFERRED.swap(false, Ordering::AcqRel) {
                    let _ = PostMessageW(Some(hwnd), MSG_ID.load(Ordering::Acquire), WPARAM(0), LPARAM(0));
                }
            }
            return LRESULT(0);
        }
        if msg == WM_TIMER && wparam.0 == LABEL_FIX_TIMER_ID {
            let _ = KillTimer(Some(hwnd), LABEL_FIX_TIMER_ID);
            if LABEL_FIX_PENDING.swap(false, Ordering::AcqRel) && shared_fresh() {
                let lv_raw = LV.load(Ordering::Acquire);
                if lv_raw != 0 {
                    let lv = HWND(lv_raw as *mut c_void);
                    // 走和协议脏区重绘相同的路径：Invalidate + UpdateWindow，ListView 会走
                    // 常规双缓冲绘制（ITEMPREPAINT），长标签由它自己收成 2 行省略号
                    let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(lv), None, false);
                    let _ = UpdateWindow(lv);
                }
            }
            return LRESULT(0);
        }
        if msg == WM_TIMER && wparam.0 == GHOST_TIMER_ID {
            ghost_timer_tick();
            return LRESULT(0);
        }
        if msg == WM_TIMER && wparam.0 == OWNER_TIMER_ID {
            owner_watch_tick(hwnd);
            return LRESULT(0);
        }
        if msg != 0 && msg == MSG_ID.load(Ordering::Acquire) {
            // 合并积压通知：队列里还有更新的就不重复处理，但必须记下中间有没有「要重绘」的请求
            // （心跳 / 状态通知可能排在重绘请求前面，不能把它们后面的重绘请求一起吞掉）
            let mut force_redraw = wparam.0 == 0;
            let mut m = MSG::default();
            while PeekMessageW(&mut m, Some(hwnd), msg, msg, PM_REMOVE).as_bool() {
                if m.wParam.0 == 0 {
                    force_redraw = true;
                }
            }
            if SHARED.load(Ordering::Acquire) == 0 {
                open_shared();
            }
            touch_msg_tick();
            arm_owner_watch(hwnd);
            if !INSTALLED.load(Ordering::Acquire) {
                install_on_ui_thread();
            }
            // wparam = 1 心跳 / 2 仅状态更新：只刷新时间戳，不重绘（重绘由随后带脏区的请求触发）
            if !force_redraw {
                return LRESULT(0);
            }
            let lv_raw = LV.load(Ordering::Acquire);
            if lv_raw == 0 {
                return LRESULT(0);
            }
            let lv = HWND(lv_raw as *mut c_void);
            let mut painted = 0u32;
            let mut deferred = false;
            for it in 0..3 {
                let _ = it;
                let Some(s) = read_shared() else { break };
                let ver = s.version;
                if has_dirty(&s) && !redraw_now(lv, &s) {
                    deferred = true;
                    break;
                }
                painted = ver;
                // 画的过程中 Corral 又更新了（下一帧）：立刻按最新状态再画一次
                let cur = read_shared().map(|x| x.version).unwrap_or(ver);
                if cur == ver {
                    break;
                }
            }
            if deferred {
                // 推迟的请求不能回执：回执会让 Corral 清掉脏区，等重绘恢复后定时器再补画
                return LRESULT(0);
            }
            if painted != 0 {
                PAINTED_VER.store(painted, Ordering::Release);
                write_painted(painted);
                write_last_clip_tick();
                let Some(s) = read_shared() else { return LRESULT(0) };
                let ack = s.ack_hwnd;
                let id = ACK_MSG_ID.load(Ordering::Acquire);
                if ack != 0 && id != 0 {
                    let _ = PostMessageW(
                        Some(HWND(ack as *mut c_void)),
                        id,
                        WPARAM(painted as usize),
                        LPARAM(0),
                    );
                }
            }
            return LRESULT(0);
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

unsafe fn open_shared() {
    unsafe {
        use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows::Win32::System::Memory::{CreateFileMappingW, MapViewOfFile, PAGE_READWRITE};
        let h = match OpenFileMappingW(FILE_MAP_ALL_ACCESS.0, false, PCWSTR(names().0.as_ptr())) {
            Ok(h) => h,
            Err(_) => CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                None,
                PAGE_READWRITE,
                0,
                SHARED_TOTAL as u32,
                PCWSTR(names().0.as_ptr()),
            )
            .unwrap_or_default(),
        };
        if h.is_invalid() {
            return;
        }
        let p = MapViewOfFile(h, FILE_MAP_ALL_ACCESS, 0, 0, 0);
        if !p.Value.is_null() {
            SHARED.store(p.Value as isize, Ordering::Release);
        }
        // 句柄故意不关：映射要一直活到 explorer 退出，Corral 重启后可以直接复用
    }
}

use windows::Win32::System::Memory::{OpenFileMappingW, FILE_MAP_ALL_ACCESS};

/// 顶层 ghost 浮窗回调：把本进程里其它 Corral 绘制钩子 DLL 留下的 ghost 浮窗藏起来
/// （旧版 DLL 可能把残影永久留在屏幕上；新版改用带哈希文件名加载后，旧实例的浮窗必须清掉）
unsafe extern "system" fn hide_foreign_ghost_proc(hwnd: HWND, _lp: LPARAM) -> BOOL {
    unsafe {
        let mut pid = 0u32;
        if GetWindowThreadProcessId(hwnd, Some(&mut pid)) == 0 || pid != GetCurrentProcessId() {
            return BOOL(1);
        }
        let mut buf = [0u16; 128];
        let n = GetClassNameW(hwnd, &mut buf) as usize;
        if n == 0 {
            return BOOL(1);
        }
        let name = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
        let own = GHOST_CLASS
            .get()
            .map(|c| String::from_utf16_lossy(&c[..c.len().saturating_sub(1)]))
            .unwrap_or_default();
        let is_ghost = name.ends_with("-Ghost") && name.starts_with("CorralDockWnd");
        if is_ghost && name != own && IsWindowVisible(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        BOOL(1)
    }
}

unsafe fn hide_foreign_ghosts() {
    unsafe {
        let _ = EnumWindows(Some(hide_foreign_ghost_proc), LPARAM(0));
    }
}

/// 常驻线程：建消息窗口、子类化 shell UI 线程上的 DefView，然后跑消息循环
unsafe extern "system" fn dock_thread(_p: *mut c_void) -> u32 {
    unsafe {
        open_shared();
        MSG_ID.store(RegisterWindowMessageW(PCWSTR(names().2.as_ptr())), Ordering::Release);
        ACK_MSG_ID.store(RegisterWindowMessageW(PCWSTR(names().3.as_ptr())), Ordering::Release);
        let hinst = HINSTANCE(HINST.load(Ordering::Acquire) as *mut c_void);
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(msg_proc),
            hInstance: hinst,
            lpszClassName: PCWSTR(names().1.as_ptr()),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        {
            let nm = names();
            let base = &nm.1;
            let stem = String::from_utf16_lossy(&base[..base.len().saturating_sub(1)]);
            let ghost_name = wide(&format!("{stem}-Ghost"));
            let wc2 = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(ghost_wnd_proc),
                hInstance: hinst,
                lpszClassName: PCWSTR(ghost_name.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassExW(&wc2);
            let _ = GHOST_CLASS.set(ghost_name);
        }
        let dock = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(names().1.as_ptr()),
            w!("CorralDock"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinst),
            None,
        );
        if let Ok(h) = dock {
            DOCK_WND.store(h.0 as isize, Ordering::Release);
        }
        hide_foreign_ghosts();
        install_on_ui_thread();
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        0
    }
}

use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DispatchMessageW, GetMessageW, RegisterClassExW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE,
    WNDCLASSEXW,
};

#[unsafe(no_mangle)]
pub extern "system" fn DllMain(hinst: HINSTANCE, reason: u32, _reserved: *mut c_void) -> BOOL {
    // 不能在 loader lock 里建窗口 / 子类化：只记下模块句柄并起一个线程，剩下的都在线程里做
    // DLL_PROCESS_ATTACH == 1
    if reason == 1 {
        HINST.store(hinst.0 as isize, Ordering::Release);
        unsafe {
            if let Ok(h) = CreateThread(None, 0, Some(dock_thread), None, THREAD_CREATION_FLAGS(0), None) {
                let _ = CloseHandle(h);
            }
        }
    }
    BOOL(1)
}

use windows::Win32::System::Threading::{CreateThread, THREAD_CREATION_FLAGS};
