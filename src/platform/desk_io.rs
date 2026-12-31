//! 异步桌面 I/O 调度：把对 explorer 的跨进程读取 / 写入全部交给后台线程，
//! 主线程（同时承载全局低层鼠标钩子的 UI 线程）只处理内存状态与回执，永远不等 explorer。
//!
//! - 后台线程见 `desktop.rs`（`io_start` / `DeskReply`）
//! - 这里维护请求上下文：同步先读后算、轮询预检、按下快照、移动计数与延后撤钉
//! - 所有请求回执经 `WM_APP_DESK_IO` 投递到托盘窗口，由 `handle_desk_io` 统一处理

use super::*;
use crate::app;
use crate::desktop::DeskReply;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

/// 桌面连接代次：explorer 重启 / 重建连接时递增，旧代次的回执全部丢弃
static SYNC_EPOCH: AtomicU32 = AtomicU32::new(0);
static NEXT_SEQ: AtomicU64 = AtomicU64::new(1);
static NEXT_TAG: AtomicU64 = AtomicU64::new(1);
static PROBE_SEQ: AtomicU64 = AtomicU64::new(0);
static PROBE_INFLIGHT: AtomicBool = AtomicBool::new(false);
/// 在途预检是否来自桌面事件的一次性全量标记（见 `PollSpec::event_full`）
static PROBE_EVENT_FULL: AtomicBool = AtomicBool::new(false);
static APPLYING_SYNC: AtomicBool = AtomicBool::new(false);
/// 已交给后台线程 / explorer 内 DLL、尚未收到 MovesDone 的图标移动批次数（钉子撤除依赖它）
static MOVES_PENDING: AtomicUsize = AtomicUsize::new(0);

/// 启动早期后台 Shell 视图还没就绪时，真实图标移动临时改走 explorer 内 DLL 进程内落位：
/// 尚未提交的批次（FIFO）与已提交在途的一批
struct BulkBatch {
    epoch: u32,
    tag: u64,
    moves: Vec<(i32, i32, i32)>,
}
static BULK_QUEUE: Mutex<VecDeque<BulkBatch>> = Mutex::new(VecDeque::new());
static BULK_INFLIGHT: Mutex<Option<BulkBatch>> = Mutex::new(None);
/// 进程内批量通道不可用（DLL 判定失败 / 迟迟不响应）：后续批次直接走后台线程
static BULK_DISABLED: AtomicBool = AtomicBool::new(false);
/// 批次开始等待 dock 就绪的时刻（超过宽限仍不可用就退回后台线程）
static BULK_WAIT_SINCE: Mutex<Option<Instant>> = Mutex::new(None);
const BULK_WAIT_LIMIT: std::time::Duration = std::time::Duration::from_millis(15000);
/// 最近一次请求按下快照的 tick 与后台已完成回执的 tick
static PRESS_SNAP_REQ: AtomicU64 = AtomicU64::new(0);
static PRESS_SNAP_DONE: AtomicU64 = AtomicU64::new(0);

struct PendingSync {
    seq: u64,
    initial: bool,
    drop: Option<app::IconDrop>,
    detect_sort: bool,
    /// 桌面图标增删事件窗口内的同步：允许补位重排走滑行补间
    animate: bool,
}

static SYNC_INFLIGHT: Mutex<Option<PendingSync>> = Mutex::new(None);
static SYNC_QUEUE: Mutex<VecDeque<PendingSync>> = Mutex::new(VecDeque::new());
/// 等真实图标位置落地后再撤的钉子分组（组 id 或 PIN_GROUP_* 常量）
static PENDING_PIN_CLEARS: Mutex<Vec<u32>> = Mutex::new(Vec::new());
/// 回执到达时 App 正被嵌套消息泵借用（如菜单/模态框）：暂存读回结果，下一轮消息循环再应用
type ReadPayload = (PendingSync, Option<Vec<crate::desktop::IconInfo>>, Option<(u32, bool)>);
static STUCK_READ: Mutex<Option<ReadPayload>> = Mutex::new(None);
/// 上一拍预检是否看到桌面处于内联重命名编辑（新建文件夹 / F2）：
/// 由 true 变 false 的那一刻立刻全量同步，不等改名观察窗口的下一次全量读
static DESK_WAS_EDITING: AtomicBool = AtomicBool::new(false);

/// 启动 / 重连后台桌面 I/O 线程：清空旧代次上下文并把新桌面连接交给后台线程
pub(crate) unsafe fn reset_desk_io() {
    let link = app::try_app()
        .and_then(|c| c.try_borrow().ok())
        .and_then(|a| {
            a.desk.as_ref().map(|d| crate::desktop::DeskLink {
                lv: d.lv.0 as isize,
                lv_origin: d.lv_origin,
            })
        });
    let Some(link) = link else { return };
    SYNC_EPOCH.fetch_add(1, Ordering::AcqRel);
    if let Ok(mut g) = SYNC_INFLIGHT.lock() {
        *g = None;
    }
    if let Ok(mut q) = SYNC_QUEUE.lock() {
        q.clear();
    }
    if let Ok(mut g) = PENDING_PIN_CLEARS.lock() {
        g.clear();
    }
    if let Ok(mut g) = STUCK_READ.lock() {
        *g = None;
    }
    PROBE_INFLIGHT.store(false, Ordering::Release);
    PROBE_SEQ.store(0, Ordering::Relaxed);
    PROBE_EVENT_FULL.store(false, Ordering::Release);
    APPLYING_SYNC.store(false, Ordering::Release);
    if let Ok(mut q) = BULK_QUEUE.lock() {
        q.clear();
    }
    if let Ok(mut g) = BULK_INFLIGHT.lock() {
        *g = None;
    }
    BULK_DISABLED.store(false, Ordering::Release);
    if let Ok(mut w) = BULK_WAIT_SINCE.lock() {
        *w = None;
    }
    MOVES_PENDING.store(0, Ordering::Release);
    crate::dock::set_moves_inflight(0);
    PRESS_SNAP_REQ.store(0, Ordering::Release);
    PRESS_SNAP_DONE.store(0, Ordering::Release);
    DESK_WAS_EDITING.store(false, Ordering::Release);
    let _ = super::take_desk_full_once();
    crate::desktop::io_drop_replies();
    let epoch = SYNC_EPOCH.load(Ordering::Acquire);
    crate::desktop::io_start(epoch, link, TRAY_HWND.load(Ordering::Relaxed), WM_APP_DESK_IO);
}

pub(crate) fn desk_io_active() -> bool {
    crate::desktop::io_active()
}

fn sync_busy() -> bool {
    APPLYING_SYNC.load(Ordering::Acquire)
        || PROBE_INFLIGHT.load(Ordering::Acquire)
        || SYNC_INFLIGHT.lock().map(|g| g.is_some()).unwrap_or(false)
        || SYNC_QUEUE.lock().map(|q| !q.is_empty()).unwrap_or(false)
}

/// 平台注入给 App 的提交真实图标位置钩子：后台可用时排队到 I/O 线程并返回 true；
/// 返回 false 时调用方退回同步写入（测试 / 后台线程未启动）
pub(crate) fn apply_moves_async(moves: &[(i32, i32, i32)]) -> bool {
    if moves.is_empty() {
        return true;
    }
    if !crate::desktop::io_active() {
        return false;
    }
    let epoch = SYNC_EPOCH.load(Ordering::Acquire);
    let tag = NEXT_TAG.fetch_add(1, Ordering::Relaxed);
    MOVES_PENDING.fetch_add(1, Ordering::AcqRel);
    crate::dock::set_moves_inflight(MOVES_PENDING.load(Ordering::Acquire));
    // 后台跨进程 Shell 视图已就绪：照常交给 desk-io 线程（正常路径）
    if crate::desktop::io_view_ready() && crate::desktop::io_apply_moves(epoch, tag, moves.to_vec()) {
        crate::dock::note_moves_submitted();
        return true;
    }
    // 启动早期视图未就绪：先排队，由 pump_bulk_moves 交给 explorer 内 DLL 进程内落位；
    // 通道不可用时再退回后台线程（与改造前一致）
    let queued = BULK_QUEUE
        .lock()
        .ok()
        .map(|mut q| q.push_back(BulkBatch { epoch, tag, moves: moves.to_vec() }))
        .is_some();
    if queued {
        // 不在这里直接推进队列：本函数可能在 App 被 borrow_mut 期间由同步应用调用，
        // 交给 handle_desk_io 末尾与 500ms 看门狗推进，避免嵌套借用
        return true;
    }
    if crate::desktop::io_apply_moves(epoch, tag, moves.to_vec()) {
        crate::dock::note_moves_submitted();
        true
    } else {
        let _ = MOVES_PENDING.try_update(Ordering::AcqRel, Ordering::Acquire, |v| v.checked_sub(1));
        crate::dock::set_moves_inflight(MOVES_PENDING.load(Ordering::Acquire));
        false
    }
}

/// 一批移动已真正落地（后台线程应用完成 / 进程内批量通道处理完）：记宽限并尝试撤掉延后的钉子
fn on_moves_done(epoch: u32, tag: u64) {
    let _ = tag;
    if epoch != SYNC_EPOCH.load(Ordering::Acquire) {
        return;
    }
    let _ = MOVES_PENDING
        .try_update(Ordering::AcqRel, Ordering::Acquire, |v| v.checked_sub(1));
    crate::dock::set_moves_inflight(MOVES_PENDING.load(Ordering::Acquire));
    // 移动真正落地后再给一段校验宽限：覆盖 Explorer 原生移动补间与位置读回延迟
    crate::dock::note_moves_submitted();
    try_drain_deferred_pin_clears();
}

fn rollback_moves_pending() {
    let _ = MOVES_PENDING.try_update(Ordering::AcqRel, Ordering::Acquire, |v| v.checked_sub(1));
    crate::dock::set_moves_inflight(MOVES_PENDING.load(Ordering::Acquire));
}

fn send_moves_to_io(batch: &BulkBatch) -> bool {
    if crate::desktop::io_apply_moves(batch.epoch, batch.tag, batch.moves.clone()) {
        crate::dock::note_moves_submitted();
        true
    } else {
        false
    }
}

/// 推进「启动早期进程内批量移动」队列（看门狗 200ms 拍 + 回执处理完时调用）：
/// - 有在途批次：查 DLL 是否处理完；未完成补发一次通知；完成则走 MovesDone 记账；
/// - 没有在途：队首批次优先交给 dock DLL 进程内落位（一批最多 MAX_BULK 项，超出直走后台线程）；
///   dock 不可用超过宽限或后台视图已就绪时，退回后台 desk-io 线程。
pub(crate) fn pump_bulk_moves() {
    if !crate::desktop::io_active() {
        return;
    }
    let epoch = SYNC_EPOCH.load(Ordering::Acquire);
    loop {
        // 1. 在途批次
        let done = {
            let Ok(mut g) = BULK_INFLIGHT.lock() else { return };
            match g.as_ref() {
                Some(b) if b.epoch == epoch => match crate::dock::bulk_poll() {
                    None => {
                        drop(g);
                        crate::dock::bulk_kick();
                        return;
                    }
                    Some(ok) => Some((g.take().expect("inflight checked"), ok)),
                },
                Some(_) => {
                    *g = None;
                    None
                }
                None => None,
            }
        };
        if let Some((batch, ok)) = done {
            if ok {
                on_moves_done(batch.epoch, batch.tag);
            } else {
                // 进程内通道失败：后续批次改走后台线程（本批也退回后台线程重试）
                BULK_DISABLED.store(true, Ordering::Release);
                if !send_moves_to_io(&batch) {
                    rollback_moves_pending();
                }
            }
            continue;
        }
        // 2. 队首批次
        let front_info = {
            let Ok(q) = BULK_QUEUE.lock() else { return };
            q.front().map(|b| (b.epoch, b.moves.len()))
        };
        let Some((b_epoch, n)) = front_info else {
            if let Ok(mut w) = BULK_WAIT_SINCE.lock() {
                *w = None;
            }
            return;
        };
        if b_epoch != epoch {
            if let Ok(mut q) = BULK_QUEUE.lock() {
                q.pop_front();
            }
            continue;
        }
        let too_many = n > corral_dock_protocol::MAX_BULK;
        let use_io = crate::desktop::io_view_ready() || BULK_DISABLED.load(Ordering::Acquire);
        if too_many || use_io {
            let batch = BULK_QUEUE.lock().ok().and_then(|mut q| q.pop_front());
            let Some(batch) = batch else { return };
            if !send_moves_to_io(&batch) {
                rollback_moves_pending();
            }
            continue;
        }
        let batch = BULK_QUEUE.lock().ok().and_then(|mut q| q.pop_front());
        let Some(batch) = batch else { return };
        if crate::dock::bulk_submit(&batch.moves) {
            static BULK_LOG_ONCE: AtomicBool = AtomicBool::new(false);
            if !BULK_LOG_ONCE.swap(true, Ordering::AcqRel) {
                crate::log_info!(
                    "后台 Shell 视图尚未就绪：{} 个图标改由 explorer 内钩子进程内落位",
                    batch.moves.len()
                );
            }
            if let Ok(mut g) = BULK_INFLIGHT.lock() {
                *g = Some(batch);
            }
            continue;
        }
        // dock 还没准备好：放回队首等下一拍；超过宽限仍不可用就改走后台线程
        let waited_out = {
            let mut w = match BULK_WAIT_SINCE.lock() {
                Ok(w) => w,
                Err(e) => e.into_inner(),
            };
            let since = *w.get_or_insert_with(Instant::now);
            since.elapsed() >= BULK_WAIT_LIMIT
        };
        if waited_out {
            BULK_DISABLED.store(true, Ordering::Release);
            if !send_moves_to_io(&batch) {
                rollback_moves_pending();
            }
        } else {
            if let Ok(mut q) = BULK_QUEUE.lock() {
                q.push_front(batch);
            }
            return;
        }
    }
}

/// 撤掉一组钉子：若后台还有未落地的同步读 / 图标移动，延后到它们完成再撤，
/// 避免「松手撤钉 → 真实位置还没写进 explorer」期间图标闪回旧位置
pub(crate) fn clear_pin_group_settled(group: u32) {
    if sync_busy() || MOVES_PENDING.load(Ordering::Acquire) > 0 {
        if let Ok(mut g) = PENDING_PIN_CLEARS.lock()
            && !g.contains(&group)
        {
                g.push(group);
        }
        return;
    }
    crate::dock::set_pin_group(group, &[]);
}

fn try_drain_deferred_pin_clears() {
    if sync_busy() || MOVES_PENDING.load(Ordering::Acquire) > 0 {
        return;
    }
    let groups: Vec<u32> = match PENDING_PIN_CLEARS.lock() {
        Ok(mut g) => std::mem::take(&mut *g),
        Err(_) => return,
    };
    if groups.is_empty() {
        return;
    }
    let mut cleared = false;
    for g in groups {
        // 新的拖动 / 补间已经接管同一组钉子时不要误清
        let taken = match app::try_app() {
            Some(c) => match c.try_borrow() {
                Ok(a) => {
                    if g == crate::dock::PIN_GROUP_AVOID {
                        !a.avoid.is_empty()
                    } else if g == crate::dock::PIN_GROUP_SLIDE {
                        !a.slides.is_empty()
                    } else {
                        a.drag.is_some() || a.reflows.contains_key(&g)
                    }
                }
                Err(_) => {
                    if let Ok(mut p) = PENDING_PIN_CLEARS.lock()
                        && !p.contains(&g)
                    {
                        p.push(g);
                    }
                    continue;
                }
            },
            None => false,
        };
        if taken {
            continue;
        }
        crate::dock::set_pin_group(g, &[]);
        cleared = true;
    }
    if cleared {
        crate::dock::flush();
    }
}

/// 运行时全量同步入口（`sync_and_redraw` 走这里）：返回 true = 已交给后台异步执行；
/// 返回 false = 后台线程未启用，调用方退回主线程同步实现
pub(crate) fn desk_io_request_sync(initial: bool, drop: Option<app::IconDrop>) -> bool {
    request_sync(initial, drop, false)
}

fn request_sync(initial: bool, drop: Option<app::IconDrop>, detect_sort: bool) -> bool {
    if !crate::desktop::io_active() {
        return false;
    }
    let Ok(mut q) = SYNC_QUEUE.lock() else { return false };
    // 桌面项增删事件刚发生：本轮读回后允许补位滑行，而不是瞬间落位
    let animate = !initial && drop.is_none() && super::any_desk_watch_active();
    if drop.is_none()
        && let Some(last) = q.back_mut()
        && last.drop.is_none()
    {
        // 连续多次无上下文的同步请求（菜单操作 / 规则变化）合并为一次，读的是最新状态
        last.initial |= initial;
        last.detect_sort |= detect_sort;
        last.animate |= animate;
    } else {
        q.push_back(PendingSync { seq: 0, initial, drop, detect_sort, animate });
    }
    std::mem::drop(q);
    dispatch_next_sync();
    true
}

fn dispatch_next_sync() {
    if APPLYING_SYNC.load(Ordering::Acquire) {
        return;
    }
    if SYNC_INFLIGHT.lock().map(|g| g.is_some()).unwrap_or(true) {
        return;
    }
    let Some(mut p) = SYNC_QUEUE.lock().ok().and_then(|mut q| q.pop_front()) else {
        return;
    };
    let saved = app::try_app()
        .and_then(|c| c.try_borrow().ok())
        .map(|a| a.cfg.desktop_folder_flags.unwrap_or(0))
        .unwrap_or(0);
    let seq = NEXT_SEQ.fetch_add(1, Ordering::Relaxed);
    p.seq = seq;
    let epoch = SYNC_EPOCH.load(Ordering::Acquire);
    if crate::desktop::io_read_all(epoch, seq, saved) {
        if let Ok(mut g) = SYNC_INFLIGHT.lock() {
            *g = Some(p);
        }
    } else {
        // 后台通道发送失败：退回主线程同步执行，保证状态不丢
        fallback_sync(p);
    }
}

fn schedule_desk_io_retry() {
    let h = TRAY_HWND.load(Ordering::Relaxed);
    if h != 0 {
        unsafe {
            let _ = SetTimer(Some(hwnd_from(h)), TIMER_DESK_IO_RETRY, 20, None);
        }
    } else {
        post_any(WM_APP_DESK_IO);
    }
}

/// 后台通道不可用时的同步兜底（与改造前行为一致）
fn fallback_sync(p: PendingSync) {
    let Some(c) = app::try_app() else { return };
    let Ok(mut a) = c.try_borrow_mut() else {
        // App 正被嵌套消息泵借用：放回队首，稍后重试，绝不能丢同步请求
        if let Ok(mut q) = SYNC_QUEUE.lock() {
            q.push_front(p);
        }
        schedule_desk_io_retry();
        return;
    };
    a.detect_external_sort = p.detect_sort;
    a.animate_rearrange = p.animate;
    let (mut dirty, _changed) = a.sync_icons(p.initial, p.drop);
    if p.initial {
        dirty = a.cfg.fences.iter().map(|f| f.id).collect();
    }
    a.animate_rearrange = false;
    a.detect_external_sort = false;
    let handled_sort = a.external_sort_handled;
    a.external_sort_handled = false;
    let watch_settled = a.take_drop_watch_settled();
    drop(a);
    if watch_settled {
        // 回收站等待已全部收尾（删除完成或取消，且缺失归属两拍确认完毕）：立刻结束拖放观察窗，
        // 别让剩余时间空转 60ms 预检；读回失败 / 早退时标记不会置位，观察窗保持原样
        super::clear_drop_watch();
    }
    unsafe {
        for id in dirty {
            refresh_by_id(id);
        }
        update_icon_clipping();
    }
    crate::dock::flush();
    if handled_sort {
        settle_sort_watch();
    }
    dispatch_next_sync();
    try_drain_deferred_pin_clears();
}

/// 同步定时器的异步轮询：后台轻量预检桌面图标数量与归属图标位置，不阻塞主线程
pub(crate) fn desk_io_poll_tick() {
    if !crate::desktop::io_active() {
        return;
    }
    if PROBE_INFLIGHT.load(Ordering::Acquire) || APPLYING_SYNC.load(Ordering::Acquire) {
        return;
    }
    if SYNC_INFLIGHT.lock().map(|g| g.is_some()).unwrap_or(true) {
        return;
    }
    if SYNC_QUEUE.lock().map(|q| !q.is_empty()).unwrap_or(true) {
        return;
    }
    let (spec, force_for_retry) =
        match app::try_app().and_then(|c| c.try_borrow_mut().ok()) {
            Some(mut a) => {
                let force_full = super::take_desk_full_once();
                let spec = a.prepare_poll_spec().map(|mut s| {
                    if force_full {
                        s.force_full = true;
                        s.event_full = true;
                    }
                    s
                });
                (spec, force_full)
            }
            None => return,
        };
    let Some(spec) = spec else {
        if force_for_retry {
            super::request_desk_full_once();
        }
        return;
    };
    if !issue_probe(spec) && force_for_retry {
        // 后台通道发送失败：一次性全量标记放回去，下一拍重试
        super::request_desk_full_once();
    }
}

/// 拖放收尾复核拍：后台轻量检查归属图标是否偏离期望位置，偏离才触发全量同步
pub(crate) fn desk_io_owned_check() {
    if !crate::desktop::io_active() {
        return;
    }
    if PROBE_INFLIGHT.load(Ordering::Acquire) || APPLYING_SYNC.load(Ordering::Acquire) {
        return;
    }
    if SYNC_INFLIGHT.lock().map(|g| g.is_some()).unwrap_or(true) {
        return;
    }
    if SYNC_QUEUE.lock().map(|q| !q.is_empty()).unwrap_or(true) {
        return;
    }
    let spec = app::try_app()
        .and_then(|c| c.try_borrow().ok())
        .and_then(|a| a.prepare_owned_probe());
    if let Some(spec) = spec {
        issue_probe(spec);
    }
}

fn issue_probe(spec: app::PollSpec) -> bool {
    let seq = NEXT_SEQ.fetch_add(1, Ordering::Relaxed);
    let epoch = SYNC_EPOCH.load(Ordering::Acquire);
    PROBE_SEQ.store(seq, Ordering::Relaxed);
    PROBE_EVENT_FULL.store(spec.event_full, Ordering::Release);
    PROBE_INFLIGHT.store(true, Ordering::Release);
    if !crate::desktop::io_probe(
        epoch,
        seq,
        spec.known_len,
        spec.immediate,
        spec.force_full,
        spec.owned,
    ) {
        PROBE_INFLIGHT.store(false, Ordering::Release);
        return false;
    }
    true
}

/// 请求后台抓一次图标按下快照；返回 false 表示后台不可用（调用方应退回同步查询）
pub(crate) fn desk_io_request_press_snapshot(tick: u64, x: i32, y: i32) -> bool {
    if !crate::desktop::io_active() {
        return false;
    }
    let epoch = SYNC_EPOCH.load(Ordering::Acquire);
    PRESS_SNAP_REQ.store(tick, Ordering::Release);
    crate::desktop::io_press_snapshot(epoch, tick, x, y)
}

/// 某次按下的快照是否仍在后台查询中（拖放落位要等它回来再判定归属）
pub(crate) fn press_snapshot_pending(tick: u64) -> bool {
    crate::desktop::io_active()
        && PRESS_SNAP_REQ.load(Ordering::Acquire) == tick
        && PRESS_SNAP_DONE.load(Ordering::Acquire) != tick
}

/// 在已拿到 App 独占借用的前提下应用后台读回的图标快照
fn apply_read_locked(
    a: &mut app::App,
    p: &PendingSync,
    icons: Option<Vec<crate::desktop::IconInfo>>,
    flags: Option<(u32, bool)>,
) -> (Vec<u32>, bool) {
    APPLYING_SYNC.store(true, Ordering::Release);
    a.detect_external_sort = p.detect_sort;
    a.animate_rearrange = p.animate;
    let (mut dirty, _changed) = a.apply_sync_icons(p.initial, p.drop.clone(), icons, flags);
    if p.initial {
        // 启动 / 重连的初始同步是异步到达的：此前窗口可能已按未接管状态画过一帧，
        // 这里把所有围栏都标脏刷新一遍（不能只刷高度变化的那几个）
        dirty = a.cfg.fences.iter().map(|f| f.id).collect();
    }
    a.animate_rearrange = false;
    a.detect_external_sort = false;
    let handled_sort = a.external_sort_handled;
    a.external_sort_handled = false;
    let watch_settled = a.take_drop_watch_settled();
    APPLYING_SYNC.store(false, Ordering::Release);
    if watch_settled {
        super::clear_drop_watch();
    }
    (dirty, handled_sort)
}

fn after_read_applied(dirty: Vec<u32>, handled_sort: bool) {
    unsafe {
        for id in dirty {
            refresh_by_id(id);
        }
        update_icon_clipping();
        crate::dock::flush();
    }
    if handled_sort {
        settle_sort_watch();
    }
    dispatch_next_sync();
    try_drain_deferred_pin_clears();
}

/// 托盘窗口收到 `WM_APP_DESK_IO`：取走后台回执并在主线程应用（只改内存状态 / 提交通知）
pub(crate) fn handle_desk_io() {
    let replies = crate::desktop::io_take_replies();
    let epoch = SYNC_EPOCH.load(Ordering::Acquire);
    for reply in replies {
        match reply {
            DeskReply::Probe { epoch: e, seq, need, editing } => {
                if e != epoch {
                    continue;
                }
                if !PROBE_INFLIGHT.load(Ordering::Acquire)
                    || seq != PROBE_SEQ.load(Ordering::Relaxed)
                {
                    continue;
                }
                PROBE_INFLIGHT.store(false, Ordering::Release);
                let event_full = PROBE_EVENT_FULL.swap(false, Ordering::AcqRel);
                // 编辑态同步给 App：新自由图标的延迟归位依据它决定这一拍能不能排
                if let Some(c) = app::try_app()
                    && let Ok(mut a) = c.try_borrow_mut()
                {
                    a.desk_editing = editing;
                }
                if editing {
                    // 桌面图标正在内联重命名（新建文件夹 / F2）：编辑期间不搬图标，
                    // 但必须保持 60ms 快速预检窗口活跃——编辑可能持续几秒，窗口一旦过期
                    // 就会回落到 1500ms 兜底轮询，用户按回车后干等半秒多才开始重排
                    DESK_WAS_EDITING.store(true, Ordering::Release);
                    super::hold_desk_change_watch();
                } else {
                    let was_editing = DESK_WAS_EDITING.swap(false, Ordering::AcqRel);
                    if was_editing {
                        // 重命名刚结束：立刻全量读一次按新名字重排（名字变了数量没变，
                        // 不能等兜底轮询，也不必等改名观察窗口的时间间隔）；
                        // 刚出编辑的新图标直接归位，不再走新图标的观察延迟
                        super::hold_desk_change_watch();
                        if let Some(c) = app::try_app()
                            && let Ok(mut a) = c.try_borrow_mut()
                        {
                            a.free_settle_skip_once = true;
                        }
                    }
                    if was_editing || event_full {
                        // was_editing：这一拍可能赶上 Explorer 还没把新名字提交到列表；
                        // event_full：桌面事件触发的全量读回若碰上改名晚提交，同样兜一拍。
                        // 只保留一拍（按 FREE_WATCH_INTERVAL_MS 节流），不会循环重读
                        if let Some(c) = app::try_app()
                            && let Ok(mut a) = c.try_borrow_mut()
                        {
                            a.free_watch_ticks = a.free_watch_ticks.max(1);
                        }
                    }
                    // 新自由图标延迟归位（见 apply_sync_icons）：等待期间保持 60ms 预检拍，
                    // 确认不在编辑且到观察窗口后再触发全量同步归位
                    let pending_free = app::try_app()
                        .and_then(|c| c.try_borrow().ok())
                        .map(|a| a.free_sort_pending)
                        .unwrap_or(None);
                    let pending_due = pending_free.is_some_and(|at| Instant::now() >= at);
                    if pending_free.is_some() && !pending_due {
                        super::hold_desk_change_watch();
                    }
                    if need || was_editing || pending_due {
                        let _ = request_sync(false, None, true);
                    }
                }
                try_drain_deferred_pin_clears();
            }
            DeskReply::ReadAll { epoch: e, seq, icons, flags } => {
                if e != epoch {
                    continue;
                }
                let pending = match SYNC_INFLIGHT.lock() {
                    Ok(mut g) => match g.as_ref() {
                        Some(p) if p.seq == seq => g.take(),
                        _ => None,
                    },
                    Err(_) => None,
                };
                let Some(p) = pending else { continue };
                let deferred = match app::try_app() {
                    Some(c) => match c.try_borrow_mut() {
                        Ok(mut a) => {
                            let (dirty, handled_sort) = apply_read_locked(&mut a, &p, icons, flags);
                            drop(a);
                            after_read_applied(dirty, handled_sort);
                            None
                        }
                        Err(_) => Some((p, icons, flags)),
                    },
                    None => None,
                };
                if let Some(payload) = deferred {
                    // 嵌套消息泵里收到了回执（菜单 / 模态框）：暂存下来，下一轮消息循环再应用
                    if let Ok(mut g) = STUCK_READ.lock() {
                        *g = Some(payload);
                    }
                    schedule_desk_io_retry();
                }
            }
            DeskReply::MovesDone { epoch: e, tag } => {
                if e != epoch {
                    continue;
                }
                on_moves_done(e, tag);
            }
            DeskReply::ViewFlags { epoch: e, orig, ok } => {
                if e != epoch {
                    continue;
                }
                // 后台 Shell 视图就绪后补上的「关闭自动排列 / 对齐网格」结果：持久化原始标志；
                // 若确实改动了桌面标志，先前经进程内通道摆放的坐标可能被自动排列忽略，重读一次重新摆放
                let mut changed = false;
                if let Some(c) = app::try_app()
                    && let Ok(mut a) = c.try_borrow_mut()
                {
                    let saved = a.cfg.desktop_folder_flags.unwrap_or(0);
                    if orig != saved {
                        a.cfg.desktop_folder_flags = (orig != 0).then_some(orig);
                        a.save();
                        changed = true;
                    }
                }
                if ok && changed {
                    let _ = request_sync(false, None, false);
                }
            }
            DeskReply::PressSnapshot { epoch: e, tick, name, selected, ok } => {
                let _ = ok;
                if e != epoch {
                    continue;
                }
                if let Ok(mut g) = PRESS_SNAPSHOT.lock() {
                    *g = Some(PressSnapshot { tick, name, selected });
                }
                PRESS_SNAP_DONE.store(tick, Ordering::Release);
                // 松手落位正在等这份快照：重新投递落位消息，resolve 即可取到快照
                let waiting = PENDING_DESKTOP_DROP
                    .lock()
                    .map(|g| g.as_ref().is_some_and(|d| d.tick == tick))
                    .unwrap_or(false);
                if waiting {
                    post_any(WM_APP_DESKTOP_DROP);
                }
            }
        }
    }
    // 启动早期进程内批量移动队列：在途完成 / 有新批次时继续推进
    pump_bulk_moves();
    // 队列里还有因 App 被借用而退回的同步请求时继续派发
    dispatch_next_sync();
    // 上一轮因 App 被借用而暂存的读回结果：现在重试应用
    loop {
        let payload = match STUCK_READ.lock() {
            Ok(mut g) => g.take(),
            Err(_) => None,
        };
        let Some((p, icons, flags)) = payload else { break };
        let Some(c) = app::try_app() else { break };
        let failed = match c.try_borrow_mut() {
            Ok(mut a) => {
                let (dirty, handled_sort) = apply_read_locked(&mut a, &p, icons, flags);
                drop(a);
                after_read_applied(dirty, handled_sort);
                None
            }
            Err(_) => Some((p, icons, flags)),
        };
        if let Some(payload) = failed {
            if let Ok(mut g) = STUCK_READ.lock() {
                *g = Some(payload);
            }
            schedule_desk_io_retry();
            break;
        }
    }
}
