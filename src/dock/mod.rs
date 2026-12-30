//! 与注入 explorer.exe 的 `corral_dock.dll` 对接：注入、共享裁剪状态、重绘请求与回执。
//!
//! 这是绘制钩子的 Corral 侧：面板每推进一帧，把「图标应该被面板盖住的区域」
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
    IMG_BASE, MAGIC, MAX_DIRTY, MAX_KEEP, MAX_PANELS, MAX_PINS, MAX_RECTS, PanelDraw, SharedState,
    names_for, wide,
};
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering};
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
    FindWindowExW, GetClassNameW, GetWindowThreadProcessId, HWND_MESSAGE, IsWindow, PostMessageW,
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
    /// 按来源分组的钉子：group → 该来源当前应钉住的图标位置。
    /// 多个来源（围栏拖动 / 换行补间 / 拖放滑动 / 自由图标避让）各自更新与清空自己的组，
    /// 合并后才是发给钩子的 pins；杜绝「某来源不再发 pin 的旧 pin 永久残留」或
    /// 「A 来源收尾把 B 来源还在用的 pins 一把清空导致图标弹回」的闪烁。
    pin_groups: HashMap<u32, Vec<(i32, i32, i32)>>,
    /// 归属图标项索引与所属围栏的有效格子宽高（允许画在面板之上的图标），末项为标志位
    keep: Vec<(u32, i32, i32, u8)>,
    /// 是否隐藏桌面快捷方式箭头（写入共享内存由 DLL 清 overlay 位）
    hide_arrows: bool,
    /// 上一次提交的钉子缓冲（与 `pins` 交替租用，避免每帧分配）
    prev_pins: Vec<(i32, i32, i32)>,
    /// `set_pin_group` 合并各分组时的复用缓冲
    merged_scratch: Vec<(i32, i32, i32)>,
    group_keys_scratch: Vec<u32>,
    /// `publish` 计算钉子变化集时的复用缓冲
    changed_old_scratch: Vec<(i32, i32, i32)>,
    changed_new_scratch: Vec<(i32, i32, i32)>,
    /// 尚未被钩子确认画完的脏区（屏幕坐标，累积）
    pending_dirty: Vec<RECT>,
    /// 需要整张列表重画
    pending_full: bool,
    /// 自上次写入共享内存以来又有新的脏区需要通知钩子
    need_post: bool,
    /// 驱动模式下有待下发的位置帧：不产生绘制脏区，但必须写共享内存并通知 DLL 推进真实位置
    drive_dirty: bool,
    /// 钩子最近一次回执「已画完」的版本号
    painted: u32,
    /// 「已重绘」回执消息 id
    ack: u32,
    /// 桌面图标增删事件通知消息 id（钩子 → 托盘窗口）
    changed: u32,
    /// 已发布图像、等待钩子画完的面板帧数量（用于避免覆盖正在绘制的双缓冲）
    panel_inflight: u32,
    /// 最近一次发布面板图像的时刻：钩子失联导致迟迟没有回执时，用它兜底解除 panel_busy
    last_panel_at: Option<Instant>,
    /// 最近一次面板帧发布预期对应的共享版本
    last_panel_ver: u32,
    /// 进程内位置驱动帧序号（pins 内容变化时 +1）
    drive_seq: u32,
    /// 上一次发布给驱动的位置帧（与 pins 比较，内容不变则不递增帧号）
    drive_last: Vec<(i32, i32, i32)>,
    /// DLL 报告驱动不可用后先回退旧路径，冷却到期有限次重试；次数用尽才本次会话永久禁用
    drive_disabled: bool,
    /// 驱动失败后的重试时刻（None = 未安排重试 / 已用尽次数）
    drive_retry_at: Option<Instant>,
    /// 已安排的驱动重试次数
    drive_retries: u32,
    /// 最近一次提交真实图标移动后的宽限截止时刻：期间不做归属格位的错位校验，
    /// 避免 Explorer 自己的移动补间还没走完就把图标判成「错位」而整项隐藏（动画收尾闪一下）
    move_grace_until: Option<Instant>,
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


mod dll;
mod region;
pub use dll::*;
pub use region::*;

/// 后台已排队但还没落地的真实图标移动批次数（由 desk_io 维护）
static MOVES_INFLIGHT: AtomicUsize = AtomicUsize::new(0);

/// 同步后台移动在途数：在途期间不做期望位置校验。
/// 不能只靠 `note_moves_submitted` 的固定宽限：I/O 线程排队慢于宽限期时，
/// 真实位置还没写进 explorer，`keep_pos` 校验会把图标判成 displaced 整项跳过（闪没/闪回）。
pub fn set_moves_inflight(n: usize) {
    MOVES_INFLIGHT.store(n, Ordering::Release);
}

/// 每次提交一批真实图标移动时调用：接下来一小段时间内暂停归属格位错位校验
/// （Explorer 的移动补间结束前 `LVM_GETITEMPOSITION` 仍可能停在过渡位置）。
/// 与 App 的 `MOVE_GRACE_MS` 同一量级，足以覆盖原生补间，又不会长期关闭排序保护。
pub fn note_moves_submitted() {
    const MOVE_SETTLE_MS: u64 = 600;
    if let Ok(mut guard) = DOCK.lock()
        && let Some(d) = guard.as_mut()
    {
        d.move_grace_until = Some(Instant::now() + std::time::Duration::from_millis(MOVE_SETTLE_MS));
    }
}

/// 把内存视图整体写进共享内存（seqlock：奇数 = 写入中，写完 +1 变偶数）
unsafe fn write_shared(d: &mut Dock) {
    unsafe {
        let s = d.shared;
        std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).version), d.version.wrapping_add(1));
        let hc = d.hidden.len().min(MAX_RECTS);
        std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).hidden_count), hc as u32);
        for (i, h) in d.hidden.iter().take(hc).enumerate() {
            (*s).hidden[i] = [h.0, h.1, h.2, h.3];
        }
        // 进程内位置驱动：把同一份逐帧目标位置交给 explorer 内的 DLL 推进真实图标位置。
        // DLL 判定驱动不可用（置 drive_failed）后先回退旧 pins+ghost 路径，冷却 2 秒再重试，
        // 最多重试 DRIVE_MAX_RETRIES 次，仍失败才本次会话永久禁用（避免瞬时 view 未就绪就永久退化）。
        const DRIVE_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(2);
        const DRIVE_MAX_RETRIES: u32 = 3;
        let failed = std::ptr::read_volatile(std::ptr::addr_of!((*s).drive_failed)) != 0;
        if failed && !d.drive_disabled {
            d.drive_disabled = true;
            d.drive_retry_at = if d.drive_retries < DRIVE_MAX_RETRIES {
                Some(Instant::now() + DRIVE_RETRY_DELAY)
            } else {
                None
            };
            // 首次判定驱动不可用：回退旧路径后当前这一帧钉子要靠绘制平移才看得出来，
            // 驱动期间没有为它发过绘制脏区，这里补一次（驱动重试成功前的几帧不会逐帧跑到这里）
            if !d.pins.is_empty() {
                let pins = std::mem::take(&mut d.pins);
                push_pin_dirty_clustered(d, &pins);
                d.pins = pins;
            }
        }
        if d.drive_disabled
            && let Some(at) = d.drive_retry_at
            && Instant::now() >= at
        {
            d.drive_disabled = false;
            d.drive_retry_at = None;
            d.drive_retries += 1;
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).drive_failed), 0);
            // 清空已下发帧缓存，让重试后的第一次发布必然递增 drive_seq 重新下发当前目标
            d.drive_last.clear();
        }
        let driving = !d.drive_disabled;
        std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).drive_mode), driving as u32);
        // 驱动模式下 pins 语义是「驱动目标」而非「绘制平移」：不能同时写进绘制用的 pins，
        // 否则 DLL 的 keep_rects / keep_pos 会按 pin 目标偏移和校验，而驱动模式绘制走真实位置，
        // 命中测试与裁剪洞就会整体错位。绘制用的 pins 只在旧路径下发。
        let pc = if driving { 0 } else { d.pins.len().min(MAX_PINS) };
        std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).pin_count), pc as u32);
        for (i, p) in d.pins.iter().take(pc).enumerate() {
            (*s).pins[i] = [p.0, p.1, p.2];
        }
        if driving {
            let raw_n = d.pins.len().min(MAX_PINS);
            if d.drive_last.len() != raw_n || d.drive_last[..raw_n] != d.pins[..raw_n] {
                d.drive_seq = d.drive_seq.wrapping_add(1);
                d.drive_last.clear();
                d.drive_last.extend_from_slice(&d.pins[..raw_n]);
                for (i, p) in d.drive_last.iter().enumerate() {
                    (*s).drive_items[i] = [p.0, p.1, p.2];
                }
                std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).drive_count), raw_n as u32);
                std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).drive_seq), d.drive_seq);
            }
        } else {
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).drive_count), 0);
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
        // 归属图标这一帧的期望客户区位置：优先取 pins / 驱动的逐帧目标，
        // 静止态取 icon_screen 的围栏格。DLL 据此挡住 Explorer 原生排序造成的
        // 「全体图标短暂散在桌面网格」——不拦截任何系统消息、不新增事件源。
        let mut expect: std::collections::HashMap<i32, [i32; 2]> = std::collections::HashMap::new();
        // 驱动模式动画中（pins 非空）真实位置由 DLL 逐帧推进，此刻的期望位置不成立：
        // 保持 `MIN`（不校验），否则正在滑动的图标会被判成 displaced 而整项跳过绘制。
        // 刚提交完真实位置的一小段宽限期内同样不校验：Explorer 的移动补间还没走完时
        // 读到的仍是过渡位置，判成错位会把刚落到格子里的图标整项跳过（动画收尾闪一下）。
        let settling = MOVES_INFLIGHT.load(Ordering::Acquire) > 0
            || d.move_grace_until.is_some_and(|t| Instant::now() < t);
        let check_static = !driving || (d.pins.is_empty() && !settling);
        if check_static
            && let Some(a) = crate::app::try_app().and_then(|c| c.try_borrow().ok())
        {
            for (n, x, y) in &a.icon_screen {
                // 松手瞬间预认领的图标：当前位置就是松手点，还没有格子坐标可校验
                if !a.preclaimed.is_empty() && a.preclaimed.contains(n) {
                    continue;
                }
                // 正拖向回收站等待删除的图标：真实位置在回收站上，不能按围栏格判成错位隐藏
                if !a.recycling.is_empty() && a.recycling.contains_key(n) {
                    continue;
                }
                if let Some(&idx) = a.icon_indices.get(n) {
                    expect.insert(idx, [x - ox, y - oy]);
                }
            }
        }
        if !driving {
            for &(idx, x, y) in &d.pins {
                expect.insert(idx, [x, y]);
            }
        }
        for (i, &(idx, cw, ch, fl)) in d.keep.iter().take(kc).enumerate() {
            (*s).keep[i] = idx;
            (*s).keep_cell_w[i] = cw.clamp(0, i16::MAX as i32) as i16;
            (*s).keep_cell_h[i] = ch.clamp(0, i16::MAX as i32) as i16;
            (*s).keep_flags[i] = fl;
            (*s).keep_pos[i] = expect.get(&(idx as i32)).copied().unwrap_or([i32::MIN, i32::MIN]);
        }
        std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).hide_arrows), d.hide_arrows as u32);
        (*s).ack_hwnd = ACK_HWND.load(Ordering::Relaxed);
        let nv = d.version.wrapping_add(2) & !1;
        std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).version), nv);
        d.version = nv;
    }
}

/// 往待画脏区里加一块（超过上限就升级为整屏重画）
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
    while let Some(i) = d.pending_dirty.iter().position(|p| rect_intersects(p, &r)) {
        let old = d.pending_dirty.remove(i);
        r = rect_union(old, r);
    }
    d.pending_dirty.push(r);
    // 超过上限时优先把「合并后面积增量最小」的两块拼成大矩形，而不是直接升级为整面重绘：
    // 整面重绘会强制 Explorer 把所有桌面图标（包括与本次拖动无关的）重画一遍，快速拖围栏时
    // 每帧一次整面刷新就是满屏图标偶发闪烁的根因。
    while d.pending_dirty.len() > MAX_DIRTY {
        let mut best: Option<(usize, usize, i64)> = None;
        let n = d.pending_dirty.len();
        for i in 0..n {
            for j in (i + 1)..n {
                let a = d.pending_dirty[i];
                let b = d.pending_dirty[j];
                let merged = rect_union(a, b);
                let area = |r: RECT| (r.right - r.left).max(0) as i64 * (r.bottom - r.top).max(0) as i64;
                let grow = area(merged) - area(a) - area(b);
                if best.is_none_or(|(_, _, g)| grow < g) {
                    best = Some((i, j, grow));
                }
            }
        }
        match best {
            Some((i, j, _)) => {
                let b = d.pending_dirty.remove(j);
                let a = d.pending_dirty.remove(i);
                d.pending_dirty.push(rect_union(a, b));
            }
            None => break,
        }
    }
}
/// 当前格子尺寸（用于按图标矩形标脏）；App 借不到时回退最近一次缓存值
fn dirty_cell_size() -> (i32, i32) {
    match crate::app::try_app().and_then(|a| a.try_borrow().ok()) {
        Some(a) => {
            let size = (a.cell_w.max(a.fence_cell_w).max(1), a.cell_h.max(a.fence_cell_h).max(1));
            if let Ok(mut c) = LAST_CELL.lock() {
                *c = size;
            }
            size
        }
        None => LAST_CELL.lock().ok().map(|g| *g).unwrap_or((76, 100)),
    }
}

/// 把一组钉子（ListView 客户区坐标）按 240px 块聚类后标脏，避免分散的钉子合成一个全屏大脏区。
/// `set` 中同时包含旧位置与新位置：ListView 只在无效区相交时才绘制对应项，
/// 两边都标脏才不会留残影或整颗消失。
fn push_pin_dirty_clustered(d: &mut Dock, set: &[(i32, i32, i32)]) {
    const CELL: i32 = 240;
    let (ox, oy) = lv_origin();
    let (cw, ch) = dirty_cell_size();
    let mut buckets_keys = [(0i32, 0i32); MAX_PINS];
    let mut buckets_bounds = [[i32::MAX, i32::MAX, i32::MIN, i32::MIN]; MAX_PINS];
    let mut n_buckets = 0usize;
    for &(idx, x, y) in set {
        if idx < 0 {
            continue;
        }
        let key = (x.div_euclid(CELL), y.div_euclid(CELL));
        let mut found = None;
        for i in 0..n_buckets {
            if buckets_keys[i] == key {
                found = Some(i);
                break;
            }
        }
        match found {
            Some(i) => {
                let e = &mut buckets_bounds[i];
                e[0] = e[0].min(x);
                e[1] = e[1].min(y);
                e[2] = e[2].max(x + cw);
                e[3] = e[3].max(y + ch);
            }
            None => {
                if n_buckets >= MAX_PINS {
                    continue;
                }
                buckets_keys[n_buckets] = key;
                buckets_bounds[n_buckets] = [x, y, x + cw, y + ch];
                n_buckets += 1;
            }
        }
    }
    for r in &buckets_bounds[..n_buckets] {
        if r[2] <= r[0] || r[3] <= r[1] {
            continue;
        }
        let mut rr = RECT {
            left: r[0] + ox,
            top: r[1] + oy,
            right: r[2] + ox,
            bottom: r[3] + oy,
        };
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InflateRect(&mut rr, 6, 6);
        }
        push_dirty_rect(d, rr);
    }
}

/// 驱动模式下按「图标实际占用的矩形」逐项标脏（旧位置 + 新位置）。
///
/// 驱动模式的 pins 是 DLL 逐帧推进真实位置的目标：Explorer 移动项时一般会让旧/新项矩形失效，
/// 这里仍按真实图标尺寸补一遍，保证每一帧被移动的图标一定重画；但绝不能用 240px 聚类块 ——
/// 那会把周边的邻格图标一起卷进同步重绘，一帧就是大半张桌面，动画必然掉帧、闪屏。
fn push_pin_dirty_precise(d: &mut Dock, set: &[(i32, i32, i32)]) {
    let (ox, oy) = lv_origin();
    let (cw, ch) = dirty_cell_size();
    for &(idx, x, y) in set {
        if idx < 0 {
            continue;
        }
        push_dirty_rect(
            d,
            RECT {
                left: x + ox - 6,
                top: y + oy - 4,
                right: x + ox + cw + 6,
                bottom: y + oy + ch + 4,
            },
        );
    }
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
    if let Ok(mut guard) = DOCK.lock()
        && let Some(d) = guard.as_mut()
    {
        d.pin_groups.clear();
    }
    publish(None, Some(&pins[..pins.len().min(MAX_PINS)]), None);
}

/// 钉子来源分组标识：特殊 group 用大数避免与围栏 id 冲突，围栏换行补间直接用围栏 id 作为 group。
pub const PIN_GROUP_FENCE_MOVE: u32 = u32::MAX;
pub const PIN_GROUP_SLIDE: u32 = u32::MAX - 1;
pub const PIN_GROUP_AVOID: u32 = u32::MAX - 2;

/// 更新某个来源分组的钉子并与其余来源合并发布（空切片 = 清空该来源分组，不动其他分组）。
///
/// 合并顺序按 group 升序，同 ListView 项索引后写覆盖先写（分组互不重叠，稳定可预期）。
/// 合并结果超过 `MAX_PINS` 时按 group 升序优先保留，并保证主进程记录的 `d.pins` 与实际写进
/// 共享内存的项完全一致，避免因截断造成部分图标时隐时现。
pub fn set_pin_group(group: u32, pins: &[(i32, i32, i32)]) {
    let Ok(mut guard) = DOCK.lock() else { return };
    let Some(d) = guard.as_mut() else { return };
    if pins.is_empty() {
        if d.pin_groups.remove(&group).is_none() {
            return;
        }
    } else {
        // 复用分组已有 Vec 的容量，不每次 `to_vec()`
        let slot = d.pin_groups.entry(group).or_default();
        slot.clear();
        slot.extend_from_slice(pins);
    }
    let mut keys = std::mem::take(&mut d.group_keys_scratch);
    keys.clear();
    keys.extend(d.pin_groups.keys().copied());
    keys.sort_unstable();
    let mut merged = std::mem::take(&mut d.merged_scratch);
    merged.clear();
    for k in &keys {
        if let Some(set) = d.pin_groups.get(k) {
            for &item in set {
                if let Some(p) = merged.iter_mut().find(|p| p.0 == item.0) {
                    *p = item;
                } else if merged.len() < MAX_PINS {
                    merged.push(item);
                }
            }
        }
    }
    d.group_keys_scratch = keys;
    // 在同一把锁内直接发布，避免二次加锁与分组状态被插队
    publish_inner(d, None, Some(&merged), None);
    merged.clear();
    d.merged_scratch = merged;
}

/// 更新「归属图标」集合：每项 = (ListView 项索引, 所属围栏有效格子宽, 有效格子高, 标志位)。
/// 面板会盖住不归属任何围栏的桌面图标，这些归属图标必须留在面板之上；格子尺寸逐项携带，
/// 因为 `spacing_scale` 逐围栏不同，钩子按各自格子把长文件名标签裁在格内。
/// 非当前桌面页围栏的归属图标带 `KEEP_FLAG_HIDDEN`：钩子整项跳过绘制并让点击穿透。
pub fn set_keep(keep: &[(u32, i32, i32, u8)]) {
    publish(None, None, Some(keep));
}

/// 更新「隐藏桌面快捷方式箭头」开关：写进共享内存并立刻通知钩子同步（不等下一次重绘）。
pub fn set_hide_arrows(want: bool) {
    let Ok(mut guard) = DOCK.lock() else { return };
    let Some(d) = guard.as_mut() else { return };
    if d.hide_arrows == want {
        return;
    }
    d.hide_arrows = want;
    if d.shared.is_null() {
        return;
    }
    unsafe {
        write_shared(d);
        if let Some(w) = dll_window() {
            let _ = PostMessageW(Some(w), d.msg, WPARAM(2), LPARAM(0));
        }
    }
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
        if let Some(bg) = pf.bg
            && bg.len() != wu * hu {
                return false;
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
        slot.bg_off = bg_off;
        slot.bg_seq = bg_seq;
        slot.seq = img_seq.wrapping_add(1);
        slot.drawn = true;
        d.panel_inflight = d.panel_inflight.saturating_add(1);
        d.last_panel_at = Some(Instant::now());
        // 与 write_shared 的版本号推进保持一致：始终按偶数版本记账（seqlock 奇数只代表写入中）
        d.last_panel_ver = d.version.wrapping_add(2) & !1;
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
    keep: Option<&[(u32, i32, i32, u8)]>,
) {
    let Ok(mut guard) = DOCK.lock() else { return };
    let Some(d) = guard.as_mut() else { return };
    publish_inner(d, hidden, pins, keep);
}

/// `publish` 的已持锁版本：调用方已经拿着 `DOCK` 锁时直接调用，避免重复加锁。
fn publish_inner(
    d: &mut Dock,
    hidden: Option<&[(i32, i32, i32, i32)]>,
    pins: Option<&[(i32, i32, i32)]>,
    keep: Option<&[(u32, i32, i32, u8)]>,
) {
    if d.shared.is_null() {
        return;
    }
    let mut changed = false;
    if let Some(h) = hidden
        && d.hidden != h {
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
    if let Some(p) = pins
        && d.pins != *p {
            // 旧钉子必须取当前这一份 d.pins：之前误取 prev_pins 会落后一帧，
            // 旧位置漏标脏就会留残影。两个 Vec 交替租用，避免每帧分配。
            let mut old = std::mem::take(&mut d.prev_pins);
            std::mem::swap(&mut old, &mut d.pins);
            d.pins.clear();
            d.pins.extend_from_slice(p);
            // 只处理「位置真的变了」的钉子（旧位置 + 新位置都要标脏，否则会留残影或整颗消失）。
            // 两个 Vec 交替租用，避免每帧分配。
            let mut changed_old = std::mem::take(&mut d.changed_old_scratch);
            let mut changed_new = std::mem::take(&mut d.changed_new_scratch);
            changed_old.clear();
            changed_new.clear();
            for item in &old {
                if !p.contains(item) {
                    changed_old.push(*item);
                }
            }
            for item in p {
                if !old.contains(item) {
                    changed_new.push(*item);
                }
            }
            // 驱动模式（`!drive_disabled`）下 pins 是「位置目标」而不是「绘制平移」：
            // DLL 在 explorer 内逐帧把真实图标挪过去，脏区必须只覆盖真正在动的那些图标
            // （`push_pin_dirty_precise`）；绝不按 240px 聚类块标脏——那会把邻格图标也卷进
            // 同步重绘，每帧重绘大半张桌面，动画期间脏区还会越积越大，最后合成整屏刷新，
            // 表现就是拖入图标时先卡顿、随后整屏闪一下。旧路径（驱动不可用）仍按 240px
            // 块聚类，避免分散的钉子合成一个全屏大脏区。
            if d.drive_disabled || d.shared.is_null() {
                push_pin_dirty_clustered(d, &changed_old);
                push_pin_dirty_clustered(d, &changed_new);
            } else {
                push_pin_dirty_precise(d, &changed_old);
                push_pin_dirty_precise(d, &changed_new);
                // 即使本帧没有脏区（静止 + 只改了目标位置）也必须把位置帧写出去并通知 DLL
                d.drive_dirty = true;
                d.need_post = true;
            }
            changed_old.clear();
            changed_new.clear();
            d.changed_old_scratch = changed_old;
            d.changed_new_scratch = changed_new;
            d.prev_pins = old;
            changed = true;
        }
    if let Some(k) = keep
        && d.keep != k {
            d.keep = k.to_vec();
            changed = true;
            // 归属变化只需要重画「归属状态真正变了的那几个图标」，由调用方
            // （push_visual_clip）按变化的项提交精确脏矩形；这里绝不把整块面板标脏——
            // 否则拖入新图标时整面围栏（连同其它图标）都会被拖进 Explorer 的移动补间重绘里闪一遍。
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
        if !needs_send(d) {
            d.need_post = false;
            return None;
        }
        write_shared(d);
        let ver = d.version;
        d.need_post = false;
        d.drive_dirty = false;
        if let Some(w) = dll_window() {
            let _ = PostMessageW(Some(w), d.msg, WPARAM(0), LPARAM(0));
        }
        Some(ver)
    }
}

/// 是否还有必须写给钩子的内容：待画脏区，或驱动模式下待下发的位置帧
fn needs_send(d: &Dock) -> bool {
    d.pending_full || !d.pending_dirty.is_empty() || d.drive_dirty
}

/// 把之前 `publish` 累积下来但还没通知钩子重画的脏区发出去（不延后任何面板几何）
pub fn flush() {
    let Ok(mut guard) = DOCK.lock() else { return };
    let Some(d) = guard.as_mut() else { return };
    unsafe {
        if !d.need_post {
            return;
        }
        if !needs_send(d) {
            d.need_post = false;
            return;
        }
        if !inject_if_needed(d) {
            return;
        }
        write_shared(d);
        d.need_post = false;
        d.drive_dirty = false;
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

/// 进程内驱动是否已消费到最新一帧位置：没有待消费帧、驱动未启用或被 DLL 判失败时返回 true。
/// 动画收尾必须等它，否则清掉 pins 会把最后一帧 drive_count 置 0，DLL 直接跳过、
/// 最终位置只能靠旧路径再搬一次（多一次真实移动 = 闪一下）。
pub fn drive_settled() -> bool {
    let Ok(guard) = DOCK.lock() else { return true };
    let Some(d) = guard.as_ref() else { return true };
    if d.shared.is_null() || d.drive_disabled {
        return true;
    }
    unsafe {
        let s = d.shared;
        let mode = std::ptr::read_volatile(std::ptr::addr_of!((*s).drive_mode));
        let failed = std::ptr::read_volatile(std::ptr::addr_of!((*s).drive_failed));
        let seq = std::ptr::read_volatile(std::ptr::addr_of!((*s).drive_seq));
        let done = std::ptr::read_volatile(std::ptr::addr_of!((*s).drive_done_seq));
        // 必须真的消费掉最新帧号才算落定：`drive_count == 0`（清钉后）只说明 DLL 下一拍
        // 即使什么都不做也能对到帧号，不能拿它当「上一帧位置已落地」的证据。
        mode == 0 || failed != 0 || seq == done
    }
}

/// 驱动模式生效且 DLL 已把最新一帧位置落到真实图标上（`drive_count > 0`）：
/// 动画结束后真实图标已经在目标格，无需再通过后台 I/O 线程补发一次相同坐标的移动。
pub fn drive_at_target() -> bool {
    let Ok(guard) = DOCK.lock() else { return false };
    let Some(d) = guard.as_ref() else { return false };
    if d.shared.is_null() || d.drive_disabled {
        return false;
    }
    unsafe {
        let s = d.shared;
        let mode = std::ptr::read_volatile(std::ptr::addr_of!((*s).drive_mode));
        let failed = std::ptr::read_volatile(std::ptr::addr_of!((*s).drive_failed));
        let count = std::ptr::read_volatile(std::ptr::addr_of!((*s).drive_count));
        let seq = std::ptr::read_volatile(std::ptr::addr_of!((*s).drive_seq));
        let done = std::ptr::read_volatile(std::ptr::addr_of!((*s).drive_done_seq));
        mode == 1 && failed == 0 && count > 0 && seq == done
    }
}

/// 钩子回执：列表已按 `version` 的共享状态画完
pub fn acked(version: u32) {
    if let Ok(mut guard) = DOCK.lock()
        && let Some(d) = guard.as_mut() {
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

/// 「已重绘」回执消息的 id（托盘窗口用它接收钩子的回执）
pub fn ack_msg() -> Option<u32> {
    DOCK.lock().ok().and_then(|g| g.as_ref().map(|d| d.ack))
}

/// 桌面图标增删事件通知消息的 id（托盘窗口据此立刻唤醒同步）
pub fn desk_changed_msg() -> Option<u32> {
    DOCK.lock().ok().and_then(|g| g.as_ref().map(|d| d.changed))
}

/// 接收回执的托盘窗口（托盘窗口可能先于 Dock 初始化建好，所以先记在这里，请求重绘时再写进共享内存）
static ACK_HWND: AtomicIsize = AtomicIsize::new(0);

/// 登记接收回执的窗口（托盘窗口建好后调用）
pub fn set_ack_hwnd(h: isize) {
    ACK_HWND.store(h, Ordering::Relaxed);
    // Dock 已经初始化的话立刻同步过去
    if let Ok(mut guard) = DOCK.lock()
        && let Some(d) = guard.as_mut() {
            unsafe { (*d.shared).ack_hwnd = h };
        }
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

