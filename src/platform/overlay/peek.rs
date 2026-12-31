//! Peek 浮空预览的纯判定 + 平台层应用。
//!
//! 速隐状态（`App.icons_hidden == true`）下把鼠标移到任一显示器屏幕顶边感应条时，
//! 临时浮出预览：显示桌面图标层（DefView）与全部围栏（含从速隐排除项照常显示），
//! 视觉 / 交互与正常展开态一致，但**不退出速隐**（`icons_hidden` 保持 true，仅
//! `App.peek_showing = true`）。鼠标下移超出滞回带（`top + PEEK_LEAVE_BAND`）、
//! 移到别的应用窗口上、或关闭设置里的「Peek 浮空」后自动收起，回到速隐后的干净桌面。
//!
//! 低层鼠标钩子每次移动只调用 [`note_cursor`] 做零分配纯判定：状态需要变化时向托盘窗口
//! 投递 `WM_APP_PEEK_SYNC`，由主线程 [`sync_from_cursor`] 重新取光标并执行显示切换
//! （绝不在钩子内同步渲染面板）；状态未变不投递、不重绘。

use crate::platform::*;
use std::sync::atomic::AtomicBool;

/// 顶部感应条高度：光标 y 在该显示器顶边 `top..=top+4px` 内触发预览
pub(crate) const PEEK_TRIGGER_H: i32 = 4;
/// 收起滞回带：预览显示后光标下移到 `top + 72px` 之外才自动收起（避免边缘轻微抖动反复闪烁）
pub(crate) const PEEK_LEAVE_BAND: i32 = 72;

// ---------------------------------------------------------------- 纯判定（可单测）

/// 纯函数：给定光标位置、显示器列表与当前启用 / 速隐 / 预览状态，返回光标处是否应显示预览。
///
/// - 未开启 Peek（`enabled=false`）或未处于速隐（`hidden=false`）→ 恒 false；
/// - 光标必须落在某块显示器矩形内（多屏负坐标同样按各自顶边判定；屏间缝隙 / 无显示器 → false）；
/// - 距所在屏顶边 `0..=PEEK_TRIGGER_H` → true（顶边感应条，横向覆盖该屏整宽）；
/// - 已在预览（`showing=true`）且仍在 `top + PEEK_LEAVE_BAND` 内 → 保持 true（滞回）；
/// - 其余（感应条下方未预览，或已下移超出缓冲带）→ false。
pub(crate) fn peek_target_state(
    pt: (i32, i32),
    monitors: &[MonitorInfo],
    enabled: bool,
    hidden: bool,
    showing: bool,
) -> bool {
    if !enabled || !hidden {
        return false;
    }
    let Some(m) = monitor_at(monitors, pt).and_then(|i| monitors.get(i)) else { return false };
    let r = m.rect;
    // monitor_at 对屏间缝隙会取最近屏：必须再确认光标真的落在该屏矩形内
    if pt.0 < r.0 || pt.0 >= r.2 || pt.1 < r.1 || pt.1 >= r.3 {
        return false;
    }
    let dy = pt.1 - r.1;
    if dy <= PEEK_TRIGGER_H {
        true
    } else {
        // 感应条下方：滞回区只保持已显示的预览，未显示时不触发；超过缓冲带一律收起
        showing && dy <= PEEK_LEAVE_BAND
    }
}

/// 结合「光标是否在桌面 / 本程序上下文」的完整判定：
/// 顶边感应条只在桌面 / 任务栏 / 本程序窗口上触发，别的应用窗口盖住顶边时不抢它的顶部交互；
/// 预览显示期间光标移到别的应用窗口上同样收起。
fn desired_showing(a: &app::App, pt: (i32, i32), over_desktop: bool) -> bool {
    over_desktop
        && peek_target_state(
            pt,
            &a.monitors,
            a.cfg.settings.peek_enabled,
            a.icons_hidden,
            a.peek_showing,
        )
}

// ---------------------------------------------------------------- 钩子侧：判定 + 投递

/// 低层鼠标钩子已投递、主线程尚未处理的 Peek 同步消息（合并同一轮多次移动，避免重复投递）
static PEEK_SYNC_QUEUED: AtomicBool = AtomicBool::new(false);

/// 鼠标钩子每次移动调用（低层钩子热路径）：未开启 Peek / 未速隐时一次布尔判断直接返回，
/// 判定结果与当前 `peek_showing` 不同才投递 `WM_APP_PEEK_SYNC` 给主线程执行显示切换。
/// `over_desktop` = 光标是否在桌面 / 本程序窗口上下文（由钩子按 `over_desktop_context` 算好）。
pub(crate) fn note_cursor(pt: (i32, i32), over_desktop: bool) {
    let Some(c) = app::try_app() else { return };
    let Ok(a) = c.try_borrow() else { return };
    // 快速路径：没开 Peek 且不在预览、或不在速隐，一律不需要动作
    if (!a.cfg.settings.peek_enabled || !a.icons_hidden) && !a.peek_showing {
        return;
    }
    let want = desired_showing(&a, pt, over_desktop);
    if want == a.peek_showing {
        return;
    }
    drop(a);
    if !PEEK_SYNC_QUEUED.swap(true, Ordering::Relaxed) {
        post_any(WM_APP_PEEK_SYNC);
    }
}

// ---------------------------------------------------------------- 主线程：应用显隐切换

/// 进入 / 退出 Peek 浮空预览（仅在速隐激活时有效）：只切换运行时 `peek_showing`，
/// 不改 `icons_hidden`（托盘 / 菜单仍显示「退出快速隐藏」，收起后回到速隐态）。
/// 状态真的变化时复用 `apply_quick_hide_display` 应用显示；不弹首次速隐提示、不写盘。
pub(crate) unsafe fn set_peek_showing(showing: bool) {
    unsafe {
        let changed = {
            let mut a = app::app().borrow_mut();
            let want = showing && a.icons_hidden;
            if a.peek_showing == want {
                false
            } else {
                a.peek_showing = want;
                true
            }
        };
        if changed {
            apply_quick_hide_display();
        }
    }
}

/// 主线程：按当前光标位置重新判定 Peek 状态并应用显隐切换。
/// 由低层鼠标钩子投递的 `WM_APP_PEEK_SYNC` 触发；菜单 / 改名 / 速隐提示窗 / 拖动 / 框选等
/// 交互期间保守不动状态（等交互结束后的下一次移动再同步）。
/// 关闭设置里的「Peek 浮空」后无需专门回调：下一次移动判定为 false 会自动收起预览。
pub(crate) unsafe fn sync_from_cursor() {
    unsafe {
        PEEK_SYNC_QUEUED.store(false, Ordering::Relaxed);
        let blocked = match app::try_app().map(|c| c.try_borrow()) {
            Some(Ok(a)) => {
                a.menu_open
                    || a.renaming
                    || a.hint_open
                    || a.drag.is_some()
                    || crate::platform::confirm_active()
            }
            _ => return,
        };
        if blocked
            || PENDING_MENU.load(Ordering::Relaxed) != 0
            || PENDING_DESKTOP.load(Ordering::Relaxed)
            || RIGHT_DRAG.lock().map(|r| r.down).unwrap_or(false)
        {
            return;
        }
        let mut cp = POINT::default();
        if GetCursorPos(&mut cp).is_err() {
            return;
        }
        let pt = (cp.x, cp.y);
        let over_desktop = over_desktop_context(pt);
        let want = {
            let Some(c) = app::try_app() else { return };
            let Ok(a) = c.try_borrow() else { return };
            desired_showing(&a, pt, over_desktop)
        };
        set_peek_showing(want);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mon(rect: (i32, i32, i32, i32), primary: bool) -> MonitorInfo {
        MonitorInfo { rect, work: rect, primary, dpi: 96 }
    }

    fn single() -> Vec<MonitorInfo> {
        vec![mon((0, 0, 1920, 1080), true)]
    }

    /// 多显示器：主屏 + 右侧并排副屏 + 左侧负坐标副屏（顶边 y=-200、不同高度）
    fn multi() -> Vec<MonitorInfo> {
        vec![
            mon((0, 0, 1920, 1080), true),
            mon((1920, 0, 3840, 1080), false),
            mon((-1600, -200, 0, 700), false),
        ]
    }

    #[test]
    fn top_edge_strip_triggers_peek_when_enabled_and_quick_hidden() {
        let ms = single();
        // 屏幕顶边 y ∈ [top, top+4]、横向整宽：触发预览
        assert!(peek_target_state((10, 0), &ms, true, true, false));
        assert!(peek_target_state((1919, 4), &ms, true, true, false));
        // 感应条下方未预览：不触发
        assert!(!peek_target_state((500, 5), &ms, true, true, false));
        assert!(!peek_target_state((500, 40), &ms, true, true, false));
    }

    #[test]
    fn hysteresis_keeps_preview_until_cursor_leaves_band() {
        let ms = single();
        // 已显示：滞回带内（top+5 ..= top+72）保持显示，避免边缘轻微抖动反复闪烁
        assert!(peek_target_state((500, 5), &ms, true, true, true));
        assert!(peek_target_state((500, 40), &ms, true, true, true));
        assert!(peek_target_state((500, 72), &ms, true, true, true));
        // 下移超过缓冲带：收起
        assert!(!peek_target_state((500, 73), &ms, true, true, true));
        assert!(!peek_target_state((500, 300), &ms, true, true, true));
        // 未预览时滞回带内不触发（只有顶边感应条能触发）
        assert!(!peek_target_state((500, 72), &ms, true, true, false));
    }

    #[test]
    fn disabled_or_not_hidden_never_shows_or_keeps_preview() {
        let ms = single();
        // 未开启 Peek：顶边不触发，已显示也收起（关闭开关后自愈）
        assert!(!peek_target_state((10, 0), &ms, false, true, false));
        assert!(!peek_target_state((10, 0), &ms, false, true, true));
        // 未处于速隐：任何位置都不显示、不保持
        assert!(!peek_target_state((10, 0), &ms, true, false, false));
        assert!(!peek_target_state((500, 40), &ms, true, false, true));
        // 无显示器：不触发
        assert!(!peek_target_state((10, 0), &[], true, true, false));
    }

    #[test]
    fn each_monitor_top_edge_triggers_including_negative_coordinate_screen() {
        let ms = multi();
        // 右侧副屏（同高）顶边触发、下移滞回带内保持
        assert!(peek_target_state((2500, 3), &ms, true, true, false));
        assert!(peek_target_state((2500, 60), &ms, true, true, true));
        assert!(!peek_target_state((2500, 60), &ms, true, true, false));
        // 左侧副屏顶边 y=-200（负坐标）：在它自己的顶边感应条内触发
        assert!(peek_target_state((-800, -200), &ms, true, true, false));
        assert!(peek_target_state((-800, -197), &ms, true, true, false));
        // 左侧副屏顶边下方未预览：不触发；预览中滞回带内保持、超出收起
        assert!(!peek_target_state((-800, -190), &ms, true, true, false));
        assert!(peek_target_state((-800, -150), &ms, true, true, true));
        assert!(!peek_target_state((-800, -100), &ms, true, true, true));
        // 两屏缝隙（不在任何显示器矩形内）：monitor_at 虽取最近屏也不触发、不保持
        let gapped = vec![mon((0, 0, 1920, 1080), true), mon((2020, 0, 3940, 1080), false)];
        assert!(!peek_target_state((1970, 2), &gapped, true, true, false));
        assert!(!peek_target_state((1970, 2), &gapped, true, true, true));
    }
}
