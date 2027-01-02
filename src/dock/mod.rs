//! 与注入 explorer.exe 的 `corral_dock.dll` 对接：注入、共享裁剪状态、重绘请求与回执。
//!
//! 面板外观由 Corral 自己的围栏窗口绘制（挂在 Progman 下、DefView 下方），钩子不再画任何
//! 面板像素；它只负责桌面上图标这一侧：按隐藏矩形 / 面板可见区域裁剪或跳过非归属图标、
//! 隐藏折叠行与跨页图标、命中穿透，以及进程内推进真实图标位置。
//!
//! 协议（详见 `corral_dock_protocol::SharedState`）：
//! - 共享状态在 `version`（seqlock：奇数 = 写入中，偶数 = 稳定）保护下整体写入；
//! - `request_redraw` 把脏区累积进待画列表、写进共享内存并 `PostMessage(msg, 0)`；
//! - 钩子画完把「实际画完的版本」回执给托盘窗口（`ack_msg`），这里据此清掉已确认的脏区。
//! - 钩子画完回执之前，后续帧的新脏区继续累积（最多 `MAX_DIRTY` 块，超了整屏重画）；
//!   即使版本没变、只是脏区变了，也会重新通知，绝不吞请求。

use anyhow::{Context, Result, anyhow};
use corral_dock_protocol::{
    MAGIC, MAX_DIRTY, MAX_KEEP, MAX_PANELS, MAX_PINS, MAX_RECTS, PanelDraw, SharedState, names_for, wide,
};
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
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

/// 一个围栏面板在共享内存里的可见区域（按槽位下标排列，`id == 0` 表示空闲）
#[derive(Clone, Copy)]
struct PanelSlot {
    id: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    vis_h: i32,
    drawn: bool,
}

impl PanelSlot {
    const EMPTY: PanelSlot =
        PanelSlot { id: 0, x: 0, y: 0, w: 0, h: 0, vis_h: 0, drawn: false };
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
    /// `write_shared` 计算 keep_pos 期望位置时的复用表（每帧一次，避免堆分配）
    expect_scratch: HashMap<i32, [i32; 2]>,
    /// `publish_inner` 计算隐藏区新旧对称差的复用缓冲
    hidden_old_scratch: Vec<RECT>,
    hidden_new_scratch: Vec<RECT>,
    hidden_diffs_scratch: Vec<RECT>,
    diff_cur_scratch: Vec<RECT>,
    diff_next_scratch: Vec<RECT>,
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
    /// 进程内位置驱动帧序号（pins 内容变化时 +1）
    drive_seq: u32,
    /// 上一次发布给驱动的位置帧（与 pins 比较，内容不变则不递增帧号）
    drive_last: Vec<(i32, i32, i32)>,
    /// pins 已清空、但最后一帧驱动目标还没被 DLL 消费的起始时刻（用于等待超时兜底）
    drive_clear_since: Option<Instant>,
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
    /// 进程内批量移动：最近一次提交给 DLL 的批次号
    bulk_req: u32,
    /// 在途批量移动的提交时刻（None = 没有在途；超时后由平台层退回后台 COM 视图）
    bulk_pending: Option<Instant>,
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


mod bulk;
mod dirty;
mod dll;
mod drive;
mod publish;
mod region;
pub use dll::*;
pub use region::*;
pub(crate) use publish::*;
pub(crate) use drive::*;
pub(crate) use bulk::*;
use dirty::*;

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

/// pins 清空后，等待最后一帧驱动目标被 DLL 消费的最长时间；超时后不再等（view 项丢失等异常兜底）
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
        // 该分组内容没变：不重复合并且不惊动发布（补间收尾等回执的几帧会重复下发同一份钉子）
        if d.pin_groups.get(&group).is_some_and(|s| s.as_slice() == pins) {
            return;
        }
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

/// 当前应显示在桌面上的悬停 / 拖动光标形状（`CURSOR_KIND_*`，0 = 默认箭头），
/// 由共享内存 `SharedState.hover_cursor` 交给 explorer 内的 DLL 在 WM_SETCURSOR 里应用。
static HOVER_CURSOR_KIND: AtomicU32 = AtomicU32::new(0);

/// 发布悬停 / 拖动光标形状给 explorer 内的 DLL（0 = 恢复默认箭头）。
///
/// 光标落在桌面列表 / DefView 上时归 explorer 的 shell UI 线程所有，主程序线程（以及低层钩子）
/// 调用 `SetCursor` 不会改变屏幕上的光标；这里只把形状写进共享内存（单字段原子写，不动版本号，
/// 不触发重绘），DLL 在 explorer UI 线程的 `WM_SETCURSOR` 里读取并 `SetCursor`。
pub fn set_hover_cursor(kind: u32) {
    if HOVER_CURSOR_KIND.swap(kind, Ordering::Relaxed) == kind {
        return;
    }
    let Ok(guard) = DOCK.lock() else { return };
    let Some(d) = guard.as_ref() else { return };
    if d.shared.is_null() {
        return;
    }
    unsafe {
        std::ptr::write_volatile(std::ptr::addr_of_mut!((*d.shared).hover_cursor), kind);
    }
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

/// 围栏面板在屏幕上的可见区域（面板像素由 Corral 自己的围栏窗口绘制，钩子只需要几何）
pub struct PanelGeom {
    pub id: u32,
    /// 围栏整块屏幕坐标与尺寸
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    /// 当前面板可见高度（<= h）
    pub vis_h: i32,
}

/// 登记一个围栏面板的可见区域（覆写同 id 旧记录）。
/// 真正的共享状态提交由随后的 `request_redraw` / `flush` 在同一次版本里完成，
/// 保证面板几何、图标隐藏矩形、归属集合同帧生效。
pub fn set_panel_geom(pg: PanelGeom) {
    let Ok(mut guard) = DOCK.lock() else { return };
    let Some(d) = guard.as_mut() else { return };
    let w = pg.w;
    let h = pg.h;
    if w <= 0 || h <= 0 {
        return;
    }
    let vis_h = pg.vis_h.clamp(0, h);
    let idx = match d.panels.iter().position(|s| s.id == pg.id) {
        Some(i) => i,
        None => match d.panels.iter().position(|s| s.id == 0) {
            Some(i) => {
                d.panels[i] = PanelSlot { id: pg.id, x: 0, y: 0, w: 0, h: 0, vis_h: 0, drawn: false };
                i
            }
            None => return,
        },
    };
    let slot = &mut d.panels[idx];
    slot.x = pg.x;
    slot.y = pg.y;
    slot.w = w;
    slot.h = h;
    slot.vis_h = vis_h;
    slot.drawn = true;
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
}

/// 把 hidden / pins 写进共享内存（没传的那一项保持上次值）。变化部分自动进待重绘脏区；
/// 这里只更新内存状态，真正的共享写入与通知由随后的 `request_redraw` / `flush` 完成，
/// 这样一帧里的隐藏矩形、面板图像、面板几何总在同一次版本提交里生效。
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
        && let Some(d) = guard.as_mut()
        && !d.shared.is_null()
    {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drive_clear_keeps_unacked_last_frame() {
        // 最后一帧还没被 DLL 消费：清 pins 不能把它作废，保留槽位继续等落地
        let last = [(32, 607, 10), (16, 698, 10)];
        assert_eq!(drive_clear_step(&last, false, Duration::ZERO), DriveClearStep::Wait);
        assert_eq!(
            drive_clear_step(&last, false, DRIVE_CLEAR_WAIT - Duration::from_millis(1)),
            DriveClearStep::Wait
        );
    }

    #[test]
    fn drive_clear_stops_after_ack_or_timeout() {
        let last = [(32, 607, 10), (16, 698, 10)];
        // 已被消费：可以停发
        assert_eq!(drive_clear_step(&last, true, Duration::ZERO), DriveClearStep::Stop);
        // 迟迟没消费（view 项丢失等）：超时兜底，别让驱动永久挂在未落定态
        assert_eq!(
            drive_clear_step(&last, false, DRIVE_CLEAR_WAIT + Duration::from_millis(1)),
            DriveClearStep::Stop
        );
        // 从没下发过帧：直接停
        assert_eq!(drive_clear_step(&[], false, Duration::ZERO), DriveClearStep::Stop);
    }
}
