use crate::platform::*;

// ---------------------------------------------------------------- 调试：模拟悬停 / 拖动（录屏验证用）

pub(super) const TIMER_DEBUG_NUDGE: usize = 7;
/// 模拟拖动状态：(围栏 id, 起点, 位移增量, 时长 ms, 已走拍数)
type NudgeState = (u32, (i32, i32), (i32, i32), u32, u32);
static NUDGE: Mutex<Option<NudgeState>> = Mutex::new(None);

/// 等价于「鼠标移到围栏 id 的标题条上」：id = 0 表示移开。直接走真实的 update_rollup 状态机。
pub(super) unsafe fn debug_hover(id: u32) {
    let pt = if id == 0 {
        (1, app::app().borrow().screen.1 - 2)
    } else {
        app::app()
            .borrow()
            .fence(id)
            .map(|f| (f.x + f.w / 2, f.y + TITLE_H / 2))
            .unwrap_or((1, 1))
    };
    let _ = pt;
    ROLLUP_PIN.store(if id == 0 { -1 } else { id as isize }, Ordering::Relaxed);
    // 钉住期间 update_rollup 直接返回，所以这里走真正的状态切换函数
    unsafe { apply_rollup_hover(if id == 0 { 0 } else { id }) };
}

/// 模拟一次围栏拖动：16ms 一拍把光标从起点线性推到终点，每拍走真实的 apply_drag 路径。
pub(super) unsafe fn debug_nudge_start(hwnd: HWND, id: u32, dx: i32, dy: i32, ms: u32) {
    unsafe {
        let start = app::app()
            .borrow()
            .fence(id)
            .map(|f| (f.x + f.w / 2, f.y + f.h / 2))
            .unwrap_or((0, 0));
        app::app().borrow_mut().begin_drag(id, DragKind::Move, start);
        DEBUG_NUDGE_ACTIVE.store(true, Ordering::Relaxed);
        if let Ok(mut n) = NUDGE.lock() {
            *n = Some((id, start, (dx, dy), ms.max(16), 0));
        }
        let _ = SetTimer(Some(hwnd), TIMER_DEBUG_NUDGE, 16, None);
    }
}

pub(super) unsafe fn debug_nudge_tick(hwnd: HWND) {
    unsafe {
        let Some((id, start, (dx, dy), ms, tick)) = NUDGE.lock().ok().and_then(|n| *n) else {
            let _ = KillTimer(Some(hwnd), TIMER_DEBUG_NUDGE);
            return;
        };
        let total = (ms / 16).max(1);
        if tick >= total {
            if let Ok(mut n) = NUDGE.lock() {
                *n = None;
            }
            let _ = KillTimer(Some(hwnd), TIMER_DEBUG_NUDGE);
            let _ = app::app().borrow_mut().drag.take();
            DEBUG_NUDGE_ACTIVE.store(false, Ordering::Relaxed);
            finish_fence_drag(id);
            app::app().borrow().save();
            return;
        }
        let t = (tick + 1) as f32 / total as f32;
        let e = 1.0 - (1.0 - t).powi(3);
        let cx = start.0 + (dx as f32 * e).round() as i32;
        let cy = start.1 + (dy as f32 * e).round() as i32;
        if let Ok(mut a) = app::app().try_borrow_mut()
            && a.apply_drag((cx, cy), false).is_some() {
                a.sync_fence_icons(id);
            }
        update_icon_clipping();
        refresh_by_id(id);
        if let Ok(mut n) = NUDGE.lock() {
            *n = Some((id, start, (dx, dy), ms, tick + 1));
        }
    }
}
