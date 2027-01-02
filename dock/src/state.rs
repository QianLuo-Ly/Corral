//! DLL 内部状态、共享内存快照、Corral 进程存活监控。

use crate::*;

/// 心跳超过这么久没来就当 Corral 已经死了：不再裁剪、不再钉住图标（否则图标会被永久挖掉 / 画歪）
pub(crate) const STALE_MS: u64 = 8000;

// ---------------------------------------------------------------- DLL 内部状态

/// 共享内存视图（`*mut SharedState`），0 = 尚未映射
pub(crate) static SHARED: AtomicIsize = AtomicIsize::new(0);
/// 共享内存映射句柄（自我卸载时关闭）
pub(crate) static SHARED_HANDLE: AtomicIsize = AtomicIsize::new(0);
pub(crate) static MSG_ID: AtomicU32 = AtomicU32::new(0);
/// 进程内位置驱动的「推进一帧」消息（dock 线程投给 shell UI 线程的桌面 ListView）
pub(crate) static DRIVE_KICK_MSG_ID: AtomicU32 = AtomicU32::new(0);
/// 「已重绘」回执消息（发给 Corral 的托盘窗口）
pub(crate) static ACK_MSG_ID: AtomicU32 = AtomicU32::new(0);
/// 桌面图标增删事件通知（发给 Corral 的托盘窗口，唤醒即时重排）
pub(crate) static DESK_CHANGED_MSG_ID: AtomicU32 = AtomicU32::new(0);
/// 上一次发出图标增删通知的时刻（批量删除时合并，避免灌消息）
pub(crate) static DESK_CHANGED_AT: AtomicU64 = AtomicU64::new(0);
/// 桌面图标列表 SysListView32 的句柄（0 = 未定位）
pub(crate) static LV: AtomicIsize = AtomicIsize::new(0);
/// DefView / ListView 是否已在 shell 的 UI 线程上完成子类化
pub(crate) static INSTALLED: AtomicBool = AtomicBool::new(false);
/// 最近一次回调时 Corral 是否处于活跃心跳状态（用于从活跃转入休眠时做一次性清理）
pub(crate) static WAS_ACTIVE: AtomicBool = AtomicBool::new(false);
pub(crate) static HINST: AtomicIsize = AtomicIsize::new(0);
/// 钩子线程最近一次按哪个共享版本完整画完（用于判断是否有新状态待画）
pub(crate) static PAINTED_VER: AtomicU32 = AtomicU32::new(0);

// 以下仅由 explorer 的 shell UI 线程在绘制回调里访问
/// 当前这一帧绘制使用的快照（hidden 已转成 ListView 客户区坐标）。
/// 用 `Arc` 共享：逐项绘制回调（ITEMPREPAINT）每颗图标都会来取一次，
/// 克隆指针而不是整份复制几 KB 的数组 + 拿锁复制
pub(crate) static SNAP: Mutex<Option<Arc<Snap>>> = Mutex::new(None);
pub(crate) fn snap_shared() -> Option<Arc<Snap>> {
    SNAP.lock().ok().and_then(|g| g.clone())
}
/// 单个图标（钉子平移）SaveDC 的层级，该图标画完（ITEMPOSTPAINT）后恢复
pub(crate) static SAVED_DC: AtomicI32 = AtomicI32::new(0);
/// 当前是否有一项 Item 已经 SaveDC（ITEMPOSTPAINT 时据此配对 RestoreDC）
pub(crate) static CLIP_ACTIVE: AtomicBool = AtomicBool::new(false);
/// 整帧（CDDS_PREPAINT）级别的 SaveDC 层级与标志，与上面的项级状态分开存放：
/// 窗口 DC 特判帧在 PREPAINT 里给整个绘制 DC 加了裁剪，逐项回调会再次 SaveDC / RestoreDC；
/// 如果共用同一对槽位，项级的 RestoreDC 会把帧级保存层级覆盖并清掉，POSTPAINT 再也恢复不了
pub(crate) static FRAME_SAVED_DC: AtomicI32 = AtomicI32::new(0);
pub(crate) static FRAME_CLIP_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Explorer 是否正对桌面列表视图关闭重绘（WM_SETREDRAW FALSE）。
/// 拖放收尾时 Explorer 会先关重绘、重排图标，再开重绘统一刷新。这期间绝不能从钩子线程
/// 强制 UpdateWindow：那会让列表在「半更新」的中间态里重入一次全窗口 WM_PAINT，屏幕上
/// 立刻闪成壁纸 / 面板只剩底色的空帧（图标全消失一百多毫秒），甚至把列表重绘状态搞乱。
pub(crate) static REDRAW_OFF: AtomicBool = AtomicBool::new(false);
/// 最近一次 Explorer 重新打开列表重绘（WM_SETREDRAW TRUE）的时刻；恢复后的短时间内
/// Explorer 自己还会做重排后的整面刷新，我们的补画要等它画完再做，避免重入打架
pub(crate) static REDRAW_ON_TICK: AtomicU64 = AtomicU64::new(0);
/// 因 REDRAW_OFF / 恢复稳定期被推迟的绘制请求；条件满足后补画
pub(crate) static PAINT_DEFERRED: AtomicBool = AtomicBool::new(false);
pub(crate) const PAINT_RETRY_TIMER_ID: usize = 0x5250;
pub(crate) const PAINT_RETRY_MS: u32 = 80;
/// 重绘恢复后的稳定期：期间一律不强行补画，交给 Explorer 自己把这一轮刷新画完
pub(crate) const REDRAW_SETTLE_MS: u64 = 150;

/// 一帧绘制用的裁剪 / 钉子快照（从共享内存一致读取，hidden 为 ListView 客户区坐标）
#[derive(Clone, Copy)]
pub(crate) struct Snap {
    pub(crate) version: u32,
    pub(crate) hidden_count: usize,
    pub(crate) hidden: [[i32; 4]; MAX_RECTS],
    pub(crate) pin_count: usize,
    pub(crate) pins: [[i32; 3]; MAX_PINS],
    pub(crate) panel_count: usize,
    pub(crate) panels: [PanelDraw; MAX_PANELS],
    pub(crate) keep_count: usize,
    pub(crate) keep: [u32; MAX_KEEP],
    /// 与 `keep` 平行：每颗归属图标所属围栏的有效格子宽高（0 = 不裁剪标签）
    pub(crate) keep_cells: [[i32; 2]; MAX_KEEP],
    /// 与 `keep` 平行：每颗归属图标的标志位（`KEEP_FLAG_HIDDEN` = 非当前页整项隐藏）
    pub(crate) keep_flags: [u8; MAX_KEEP],
    /// 与 `keep` 平行：每颗归属图标这一帧的期望客户区位置（i32::MIN = 不校验）
    pub(crate) keep_pos: [[i32; 2]; MAX_KEEP],
    /// 与 `keep` 平行：实际位置偏离期望（Explorer 原生排序把归属图标挪到桌面网格），
    /// 这时禁止在错误位置画它，也不从面板覆盖区扣洞，等主程序归位后自然恢复
    pub(crate) keep_displaced: [bool; MAX_KEEP],
    /// 是否存在带 `KEEP_FLAG_HIDDEN` 的归属图标（快速路径：没有时命中检查不必多扫）
    pub(crate) has_hidden_keep: bool,
    pub(crate) cover_count: usize,
    pub(crate) cover: [[i32; 4]; MAX_PANELS],
    /// 与 `keep` 平行：每颗归属图标含钉子平移后的项矩形（ListView 客户区坐标）。
    /// 在 shell UI 线程每版本算一次，POSTPAINT 补盖与 WM_NCHITTEST / LVM_HITTEST 直接复用，
    /// 不再为每帧绘制和每次鼠标命中反复向 ListView 发 LVM_GETITEMRECT / LVM_GETITEMPOSITION。
    pub(crate) keep_rects: [[i32; 4]; MAX_KEEP],
    pub(crate) keep_rects_valid: bool,
    /// `keep_rects` 的计算时刻：Explorer 自己的图标移动补间不改共享版本，
    /// 加个短 TTL 防止命中矩形长时间停在旧坐标
    pub(crate) keep_rects_tick: u64,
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
        keep_cells: [[0; 2]; MAX_KEEP],
        keep_flags: [0; MAX_KEEP],
        keep_pos: [[i32::MIN; 2]; MAX_KEEP],
        keep_displaced: [false; MAX_KEEP],
        has_hidden_keep: false,
        cover_count: 0,
        cover: [[0; 4]; MAX_PANELS],
        keep_rects: [[0; 4]; MAX_KEEP],
        keep_rects_valid: false,
        keep_rects_tick: 0,
    };

    pub(crate) fn pin_target(&self, index: usize) -> Option<(i32, i32)> {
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
    pub(crate) fn is_kept(&self, index: usize) -> bool {
        self.keep[..self.keep_count].binary_search(&(index as u32)).is_ok()
    }

    /// 归属图标在 `keep` 数组中的下标；非归属项返回 None
    pub(crate) fn keep_index(&self, index: usize) -> Option<usize> {
        self.keep[..self.keep_count].binary_search(&(index as u32)).ok()
    }

    /// 该项所属围栏的有效格子宽高；非归属项返回 None
    pub(crate) fn keep_cell(&self, index: usize) -> Option<(i32, i32)> {
        let c = self.keep_cells[self.keep_index(index)?];
        Some((c[0], c[1]))
    }

    /// 该项是否被 Explorer 原生排序挪出了自己的围栏格（错位期间不画、不扣面板洞）
    pub(crate) fn is_keep_displaced(&self, index: usize) -> bool {
        self.keep_index(index)
            .is_some_and(|ki| self.keep_displaced[ki])
    }

    /// 该归属图标是否被整体隐藏（非当前桌面页围栏的图标）：不绘制、不参与命中
    pub(crate) fn is_keep_hidden(&self, index: usize) -> bool {
        if !self.has_hidden_keep {
            return false;
        }
        match self.keep[..self.keep_count].binary_search(&(index as u32)) {
            Ok(i) => self.keep_flags[i] & KEEP_FLAG_HIDDEN != 0,
            Err(_) => false,
        }
    }

    /// 第 `ki` 个 keep 项是否带 `KEEP_FLAG_HIDDEN`（按下标遍历时用）
    pub(crate) fn keep_hidden_at(&self, ki: usize) -> bool {
        self.keep_flags[ki] & KEEP_FLAG_HIDDEN != 0
    }

    /// 该项图标矩形是否完全落在某块面板可见区域里（非归属图标整项不画，由面板盖住）
    pub(crate) fn fully_covered(&self, r: &RECT) -> bool {
        for c in &self.cover[..self.cover_count] {
            if r.left >= c[0] && r.top >= c[1] && r.right <= c[0] + c[2] && r.bottom <= c[1] + c[3] {
                return true;
            }
        }
        false
    }

    /// 该项矩形是否与任何面板可见区域有实际重叠
    pub(crate) fn intersects_cover(&self, r: &RECT) -> bool {
        for c in &self.cover[..self.cover_count] {
            if r.left < c[0] + c[2] && r.right > c[0] && r.top < c[1] + c[3] && r.bottom > c[1] {
                return true;
            }
        }
        false
    }

    /// 该项图标矩形是否完全落在某一块隐藏矩形里（整项可以不画）
    pub(crate) fn fully_hidden(&self, r: &RECT) -> bool {
        for h in &self.hidden[..self.hidden_count] {
            if r.left >= h[0] && r.top >= h[1] && r.right <= h[0] + h[2] && r.bottom <= h[1] + h[3] {
                return true;
            }
        }
        false
    }

    /// 该项矩形（图标 + 标签）是否有一部分落在隐藏区里：卷帘动画中途归属图标只允许画在
    /// 标题条上方的可见区，跨过裁剪线的部分必须按 hidden 做 DC 裁剪，不能整项照画也不能整项跳过
    pub(crate) fn intersects_hidden(&self, r: &RECT) -> bool {
        for h in &self.hidden[..self.hidden_count] {
            if r.left < h[0] + h[2] && r.right > h[0] && r.top < h[1] + h[3] && r.bottom > h[1] {
                return true;
            }
        }
        false
    }
}

pub(crate) unsafe fn shared_ptr() -> *mut SharedState {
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
pub(crate) unsafe fn shared_fresh() -> bool {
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

/// 悬停 / 拖动光标的系统游标缓存（按 `CURSOR_KIND_*` 下标，0 不用）
static SYS_CURSOR_CACHE: [AtomicIsize; 6] = [const { AtomicIsize::new(0) }; 6];

/// 按主程序发布的 `SharedState.hover_cursor` 设置当前系统光标，返回是否已接管。
///
/// 光标落在桌面列表 / DefView 上时归 explorer 的 shell UI 线程所有：主程序线程（以及它挂的
/// 低层鼠标钩子）调用 `SetCursor` 不会改变屏幕上的光标形状，只有在本进程 UI 线程的
/// `WM_SETCURSOR` 里设置才生效。所以子类回调在返回前调用这里，让缩放 / 移动光标真正显示出来。
pub(crate) unsafe fn apply_shared_hover_cursor() -> bool {
    unsafe {
        if !shared_fresh() {
            return false;
        }
        let p = shared_ptr();
        if p.is_null() {
            return false;
        }
        let kind = std::ptr::read_volatile(std::ptr::addr_of!((*p).hover_cursor));
        let id = match kind {
            CURSOR_KIND_SIZE_WE => IDC_SIZEWE,
            CURSOR_KIND_SIZE_NS => IDC_SIZENS,
            CURSOR_KIND_SIZE_NWSE => IDC_SIZENWSE,
            CURSOR_KIND_SIZE_NESW => IDC_SIZENESW,
            CURSOR_KIND_SIZE_ALL => IDC_SIZEALL,
            _ => return false,
        };
        let slot = &SYS_CURSOR_CACHE[(kind as usize).min(5)];
        let mut c = slot.load(Ordering::Relaxed);
        if c == 0 {
            match LoadCursorW(None, id) {
                Ok(h) if !h.0.is_null() => {
                    c = h.0 as isize;
                    slot.store(c, Ordering::Relaxed);
                }
                _ => return false,
            }
        }
        SetCursor(Some(HCURSOR(c as *mut c_void)));
        true
    }
}

/// 从活跃转入休眠：清空缓存/定格浮窗/定时器并恢复 DC 状态，之后回调不再做任何事。
pub(crate) unsafe fn go_dormant() {
    unsafe {
        WAS_ACTIVE.store(false, Ordering::Release);
        CLIP_ACTIVE.store(false, Ordering::Relaxed);
        FRAME_CLIP_ACTIVE.store(false, Ordering::Relaxed);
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
        let p = shared_ptr();
        if !p.is_null() {
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).drive_mode), 0);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).drive_count), 0);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).drive_failed), 0);
        }
    }
}

/// 轮询 Corral 主进程是否还活着：按共享内存里的 owner_pid 等进程句柄，
/// 进程退出/被强杀（IDE 停止运行、任务管理器结束）会在一个轮询周期内被发现。
/// 拿不到进程句柄时退回心跳时间戳判断。全程不阻塞、不拿锁。
pub(crate) unsafe fn owner_alive() -> bool {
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

pub(crate) const OWNER_TIMER_ID: usize = 0x434F;
/// 1s 一拍足够：心跳 1.5s / 超时 8s，主进程被强杀后也只需 1s 内清掉残留画面。
/// 原先 250ms 会在 explorer 进程里每秒做 4 次 OpenProcess/WaitForSingleObject/CloseHandle，
/// 长年常驻纯属白烧内核句柄操作。
pub(crate) const OWNER_POLL_MS: u32 = 1000;
pub(crate) static OWNER_TIMER_ON: AtomicBool = AtomicBool::new(false);

/// 共享内存里记录的 Corral 可执行文件路径（UTF-16 → String）
pub(crate) unsafe fn owner_exe_path() -> Option<String> {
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
pub(crate) unsafe fn spawn_arrange_helper() {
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
/// 让图标按正常桌面方式重画（面板像素由 Corral 的围栏窗口绘制，随进程退出一起消失）。
/// 不论 Corral 是正常退出还是被强杀（IDE 点停止），桌面都不会留下围栏残影。
pub(crate) unsafe fn owner_watch_tick(hwnd: HWND) {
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
            // 注意：不清 hide_arrows —— 隐藏箭头按用户最后一次的配置保持生效，Corral 退出后也不恢复箭头
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).version), nv);
        }
        go_dormant();
        let lv_raw = LV.load(Ordering::Acquire);
        if lv_raw != 0 {
            let lv = HWND(lv_raw as *mut c_void);
            if IsWindow(Some(lv)).as_bool() {
                // 整面重画让残留裁剪 / 面板像素按正常桌面重画；箭头过滤仍生效，不会露出箭头
                let _ = RedrawWindow(Some(lv), None, None, RDW_INVALIDATE | RDW_UPDATENOW);
            }
        }
        // 强杀 / IDE 停止运行：清完残留后把桌面图标按当前排序自动整理回左侧
        spawn_arrange_helper();
    }
}

pub(crate) unsafe fn arm_owner_watch(hwnd: HWND) {
    unsafe {
        if !OWNER_TIMER_ON.swap(true, Ordering::AcqRel) {
            let _ = SetTimer(Some(hwnd), OWNER_TIMER_ID, OWNER_POLL_MS, None);
        }
    }
}

/// seqlock 一致读取整份共享状态（version 奇数或前后不一致就重试）
pub(crate) unsafe fn read_shared() -> Option<SharedState> {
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
pub(crate) static SNAP_CACHE: Mutex<Option<(u32, Arc<Snap>)>> = Mutex::new(None);

pub(crate) fn empty_snap() -> Arc<Snap> {
    static EMPTY: OnceLock<Arc<Snap>> = OnceLock::new();
    EMPTY.get_or_init(|| Arc::new(Snap::EMPTY)).clone()
}

pub(crate) unsafe fn build_snap(lv: HWND, s: &SharedState) -> Snap {
    unsafe {
        let mut snap = Snap::EMPTY;
        snap.version = s.version;
        let hc = (s.hidden_count as usize).min(MAX_RECTS);
        for r in &s.hidden[..hc] {
            let r = *r;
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
        // keep / 格子尺寸 / 标志位必须一起按项索引排序，binary_search 才能对上同一颗图标。
        // 绘制热路径（拖动每帧换版本）：用栈上定长数组，不在 explorer UI 线程堆分配
        let mut keep_items = [(0u32, 0i32, 0i32, 0u8, [0i32; 2]); MAX_KEEP];
        for (i, item) in keep_items.iter_mut().enumerate().take(kc) {
            *item = (
                s.keep[i],
                s.keep_cell_w[i] as i32,
                s.keep_cell_h[i] as i32,
                s.keep_flags[i],
                s.keep_pos[i],
            );
        }
        let keep_items = &mut keep_items[..kc];
        keep_items.sort_unstable_by_key(|x| x.0);
        let mut any_hidden = false;
        for (i, &(idx, cw, ch, fl, pos)) in keep_items.iter().enumerate() {
            snap.keep[i] = idx;
            snap.keep_cells[i] = [cw, ch];
            snap.keep_flags[i] = fl;
            snap.keep_pos[i] = pos;
            if fl & KEEP_FLAG_HIDDEN != 0 {
                any_hidden = true;
            }
        }
        snap.keep_count = kc;
        snap.has_hidden_keep = any_hidden;
        // 面板可见区域（屏幕坐标 -> ListView 客户区坐标）：盖住不归属任何围栏的桌面图标
        let mut cc = 0usize;
        for p in &s.panels[..pn] {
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
pub(crate) unsafe fn load_snap(lv: HWND) -> Arc<Snap> {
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
        if v & 1 == 0
            && let Ok(g) = SNAP_CACHE.lock()
                && let Some((cv, ref arc)) = *g
                    && cv == v {
                        return arc.clone();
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

/// 只可在 shell UI 线程调用：一次性算好本版本所有归属图标的绘制矩形（含 pins 平移）。
/// 必须在 UI 线程执行——dock 消息线程跨线程 SendMessageW 到 ListView 会阻塞等 explorer UI 线程。
pub(crate) unsafe fn compute_keep_rects(lv: HWND, snap: &mut Snap) {
    unsafe {
        let n = snap.keep_count;
        // 第一遍：取每项的项矩形与（含钉子平移后的）实际位置，并标出「偏离自己期望格」的项
        let mut actual = [[i32::MIN, i32::MIN]; MAX_KEEP];
        let mut off_own = [false; MAX_KEEP];
        for ki in 0..n {
            let idx = snap.keep[ki] as usize;
            let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            let ok = SendMessageW(
                lv,
                LVM_GETITEMRECT,
                Some(WPARAM(idx)),
                Some(LPARAM(&mut rc as *mut RECT as isize)),
            )
            .0 != 0
                && rc.right > rc.left
                && rc.bottom > rc.top;
            if !ok {
                snap.keep_rects[ki] = [0, 0, 0, 0];
                snap.keep_displaced[ki] = false;
                continue;
            }
            let pin = snap.pin_target(idx);
            let expect = snap.keep_pos[ki];
            let need_pos = pin.is_some() || expect[0] != i32::MIN;
            let (mut dx, mut dy) = (0i32, 0i32);
            if need_pos {
                let mut pt = POINT::default();
                if SendMessageW(
                    lv,
                    LVM_GETITEMPOSITION,
                    Some(WPARAM(idx)),
                    Some(LPARAM(&mut pt as *mut POINT as isize)),
                )
                .0 != 0
                {
                    if let Some((tx, ty)) = pin {
                        dx = tx - pt.x;
                        dy = ty - pt.y;
                    }
                    actual[ki] = [pt.x + dx, pt.y + dy];
                }
            }
            if expect[0] != i32::MIN
                && actual[ki][0] != i32::MIN
                && ((actual[ki][0] - expect[0]).abs() > KEEP_POS_TOLERANCE
                    || (actual[ki][1] - expect[1]).abs() > KEEP_POS_TOLERANCE)
            {
                off_own[ki] = true;
            }
            snap.keep_rects[ki] = [rc.left + dx, rc.top + dy, rc.right + dx, rc.bottom + dy];
        }
        // 第二遍：判 displaced（Explorer 原生排序把归属图标散到桌面网格）。
        // 若项的实际位置恰好落在另一个**同样偏离自己期望格**的归属图标期望格上，这是拖动中
        // Explorer 把被拖项从列表临时移除 / 重插导致的项索引整体错位（列表项与期望格的映射
        // 临时挪了一格），不是原生排序；此时照常绘制该位置（图标仍在围栏格子里，视觉正常），
        // 否则整面图标会凭空消失一帧。
        for ki in 0..n {
            let act = actual[ki];
            let mut displaced = off_own[ki];
            if displaced {
                let mut permuted = false;
                for kj in 0..n {
                    if kj == ki || !off_own[kj] {
                        continue;
                    }
                    let e = snap.keep_pos[kj];
                    if e[0] != i32::MIN
                        && (act[0] - e[0]).abs() <= KEEP_POS_TOLERANCE
                        && (act[1] - e[1]).abs() <= KEEP_POS_TOLERANCE
                    {
                        permuted = true;
                        break;
                    }
                }
                displaced = !permuted;
            }
            snap.keep_displaced[ki] = displaced;
        }
        snap.keep_rects_valid = true;
        snap.keep_rects_tick = GetTickCount64();
    }
}

/// 归属图标实际位置与期望位置的容差（像素）：正常落位误差 <= 2px，
/// Explorer 原生排序一次至少挪动一格（>= 76px），16px 足够区分且不会误伤补间尾段。
pub(crate) const KEEP_POS_TOLERANCE: i32 = 16;
/// keep 矩形缓存有效期：拖动期间共享版本每帧都在变，根本用不到 TTL；
/// 这里兜底「Explorer 自己移动图标且共享版本未变」的情况（原生排序 / 移动补间），
/// 40ms 让错位检测与命中矩形滞后都压在两三帧内，同时避免每次 WM_NCHITTEST 都发一轮消息。
pub(crate) const KEEP_RECTS_TTL_MS: u64 = 40;

/// shell UI 线程读取快照：同版本只算一次 keep 矩形并写回缓存，之后整帧绘制与命中测试全走纯内存比较。
pub(crate) unsafe fn load_snap_ui(lv: HWND) -> Arc<Snap> {
    unsafe {
        let mut snap = load_snap(lv);
        let fresh = snap.keep_rects_valid
            && GetTickCount64().saturating_sub(snap.keep_rects_tick) <= KEEP_RECTS_TTL_MS;
        if snap.version != 0 && !fresh {
            let owned = Arc::make_mut(&mut snap);
            compute_keep_rects(lv, owned);
            if let Ok(mut g) = SNAP_CACHE.lock() {
                *g = Some((snap.version, snap.clone()));
            }
        }
        snap
    }
}

pub(crate) unsafe fn touch_msg_tick() {
    unsafe {
        let p = shared_ptr();
        if !p.is_null() {
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).last_msg_tick), GetTickCount64());
        }
    }
}

pub(crate) unsafe fn write_painted(painted: u32) {
    unsafe {
        let p = shared_ptr();
        if !p.is_null() {
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).painted_version), painted);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).seen_version), painted);
        }
    }
}

pub(crate) unsafe fn write_last_clip_tick() {
    unsafe {
        let p = shared_ptr();
        if !p.is_null() {
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).last_clip_tick), GetTickCount64());
        }
    }
}

/// 找到桌面图标列表：Progman / WorkerW -> SHELLDLL_DefView -> SysListView32
pub(crate) unsafe fn find_listview() -> Option<(HWND, HWND)> {
    unsafe {
        if let Ok(pm) = FindWindowExW(None, None, w!("Progman"), None)
            && let Ok(dv) = FindWindowExW(Some(pm), None, w!("SHELLDLL_DefView"), None)
                && let Ok(lv) = FindWindowExW(Some(dv), None, w!("SysListView32"), None) {
                    return Some((dv, lv));
                }
        let mut prev: Option<HWND> = None;
        while let Ok(ww) = FindWindowExW(None, prev, w!("WorkerW"), None) {
            if let Ok(dv) = FindWindowExW(Some(ww), None, w!("SHELLDLL_DefView"), None)
                && let Ok(lv) = FindWindowExW(Some(dv), None, w!("SysListView32"), None) {
                    return Some((dv, lv));
                }
            prev = Some(ww);
        }
        None
    }
}

/// 本 DLL 实际使用的名字（按自身文件名推导，见 names_for）；各字段为以 0 结尾的 UTF-16
pub(crate) struct DockNames {
    pub(crate) shared: Vec<u16>,
    pub(crate) wnd: Vec<u16>,
    pub(crate) msg: Vec<u16>,
    pub(crate) ack: Vec<u16>,
    pub(crate) changed: Vec<u16>,
}
pub(crate) static NAMES: OnceLock<DockNames> = OnceLock::new();
pub(crate) fn names() -> &'static DockNames {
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
        DockNames {
            shared: wide(&n.shared),
            wnd: wide(&n.wnd),
            msg: wide(&n.msg),
            ack: wide(&n.ack),
            changed: wide(&n.changed),
        }
    })
}

pub(crate) unsafe fn open_shared() {
    unsafe {
        use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows::Win32::System::Memory::{CreateFileMappingW, MapViewOfFile, PAGE_READWRITE};
        let h = match OpenFileMappingW(FILE_MAP_ALL_ACCESS.0, false, PCWSTR(names().shared.as_ptr())) {
            Ok(h) => h,
            Err(_) => CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                None,
                PAGE_READWRITE,
                0,
                SHARED_TOTAL as u32,
                PCWSTR(names().shared.as_ptr()),
            )
            .unwrap_or_default(),
        };
        if h.is_invalid() {
            return;
        }
        let p = MapViewOfFile(h, FILE_MAP_ALL_ACCESS, 0, 0, 0);
        if !p.Value.is_null() {
            // 映射可能由其它进程先创建（同名 Local\ 对象）：校验视图确实是完整 SHARED_TOTAL 大小，
            // 避免恶意 / 残缺映射让 DLL 按 SharedState 读取时越过视图末尾直接崩溃
            use windows::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, UnmapViewOfFile, VirtualQuery};
            let mut mbi = MEMORY_BASIC_INFORMATION::default();
            let q = VirtualQuery(Some(p.Value), &mut mbi, size_of::<MEMORY_BASIC_INFORMATION>());
            if q >= size_of::<MEMORY_BASIC_INFORMATION>() && mbi.RegionSize >= SHARED_TOTAL {
                SHARED.store(p.Value as isize, Ordering::Release);
                let old = SHARED_HANDLE.swap(h.0 as isize, Ordering::AcqRel);
                if old != 0 {
                    let _ = CloseHandle(windows::Win32::Foundation::HANDLE(old as *mut c_void));
                }
            } else {
                let _ = UnmapViewOfFile(p);
                let _ = CloseHandle(h);
            }
        } else {
            let _ = CloseHandle(h);
        }
        // 句柄随模块存活（自我卸载时关闭），映射一直活到 explorer 退出 / 自我卸载
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snap_keep_hidden_flag_only_matches_marked_items() {
        let mut snap = Snap::EMPTY;
        snap.version = 2;
        snap.keep_count = 3;
        snap.keep[0] = 10;
        snap.keep[1] = 20;
        snap.keep[2] = 30;
        snap.keep_flags[0] = 0;
        snap.keep_flags[1] = KEEP_FLAG_HIDDEN;
        snap.keep_flags[2] = 0;
        snap.has_hidden_keep = true;
        // 只有带标志的项整项隐藏；未标记与不存在的项都返回 false
        assert!(!snap.is_keep_hidden(10));
        assert!(snap.is_keep_hidden(20));
        assert!(!snap.is_keep_hidden(30));
        assert!(!snap.is_keep_hidden(99));
        assert!(snap.keep_hidden_at(1));
        assert!(!snap.keep_hidden_at(0));
        // 没有任何隐藏标志时走快速路径，结果恒为 false
        snap.has_hidden_keep = false;
        assert!(!snap.is_keep_hidden(20));
    }
}