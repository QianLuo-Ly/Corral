//! 围栏鼠标交互的公共逻辑：标题文字单击改名 / 标题空白拖动 / 缩放判定、开始拖动、拖动推进。
//!
//! 低层鼠标钩子（`hooks`，挂载桌面时的主路径）与围栏窗口过程（`window`，无桌面时的回退路径）
//! 原本各自复制了一份「按下记标题点击 → 移动判拖动 → 抬起弹改名/结束拖动」流程，
//! 两边阈值与状态机必须一致，这里收口成一套共享实现。

use crate::platform::*;

/// 按下标题文字区：记录单击改名候选（未超过拖动阈值就松手 = 单击改名），不启动拖动
pub(crate) fn title_press(id: u32, pt: (i32, i32)) {
    if let Ok(mut t) = TITLE_CLICK.lock() {
        *t = TitleClick { id, x: pt.0, y: pt.1, moved: false };
    }
}

pub(crate) fn title_clear() {
    if let Ok(mut t) = TITLE_CLICK.lock() {
        t.id = 0;
    }
}

/// 鼠标移动：超过 5px 就判定为拖动，抬起时不再弹改名框
pub(crate) fn title_mark_moved(pt: (i32, i32)) {
    if let Ok(mut t) = TITLE_CLICK.lock() {
        if t.id != 0 && ((t.x - pt.0).abs() > DRAG_THRESHOLD || (t.y - pt.1).abs() > DRAG_THRESHOLD) {
            t.moved = true;
        }
    }
}

/// 抬起时取走「未移动的标题单击」对应的围栏 id（0 = 不是标题单击）
pub(crate) fn mouse_up_title_click() -> u32 {
    match TITLE_CLICK.lock() {
        Ok(mut t) => {
            let id = if t.id != 0 && !t.moved { t.id } else { 0 };
            t.id = 0;
            id
        }
        Err(_) => 0,
    }
}

/// 拖动启动阈值（像素）：小于它算单击，避免点标题/边角时手抖把围栏挪走几像素
pub(crate) const DRAG_THRESHOLD: i32 = 5;

/// 等价于 `mouse_down_on_fence`：按命中类型开始一次围栏拖动/缩放，或只登记标题文字改名候选。
/// - `TitleText`：标题文字区，只记单击改名候选，绝不 `begin_drag`（文字区拖动不搬动围栏）；
/// - `Title`：标题空白区，直接进入移动拖动（不记改名候选）；
/// - `Resize` / `Body`：缩放 / 移动拖动。
pub(crate) fn mouse_down_on_fence(id: u32, zone: HitKind, pt: (i32, i32)) {
    // 标签页签：切换标签组激活成员（不开始拖动、不弹改名；锁定的围栏也允许切换标签）
    if let HitKind::Tab(target) = zone {
        title_clear();
        let group = app::try_app()
            .and_then(|c| c.try_borrow().ok())
            .and_then(|a| a.fence(id).map(|f| f.tab_group))
            .unwrap_or(0);
        if group != 0 {
            unsafe {
                let _ = switch_tab(group, target);
            }
        }
        return;
    }
    // 锁定围栏不可拖动 / 缩放 / 单击改名：连标题点击候选也不记（防止单击弹命名框）
    let locked = app::try_app()
        .and_then(|c| c.try_borrow().ok())
        .map(|a| a.fence(id).map(|f| f.locked).unwrap_or(true))
        .unwrap_or(true);
    if locked {
        title_clear();
        return;
    }
    if zone == HitKind::TitleText {
        title_press(id, pt);
        // 防御：上一轮丢失 LButtonUp 残留的拖动状态不能被本轮移动接管（文字区按下不拖围栏）
        if let Some(c) = app::try_app() {
            if let Ok(mut a) = c.try_borrow_mut() {
                a.drag = None;
            }
        }
        return;
    }
    title_clear();
    let kind = match zone {
        HitKind::Resize(edges) => DragKind::Resize(edges),
        _ => DragKind::Move,
    };
    if let Some(c) = app::try_app() {
        if let Ok(mut a) = c.try_borrow_mut() {
            a.begin_drag(id, kind, pt);
        }
    }
}

/// 推进一次拖动：应用几何变化并把图标钉子同步到新格子。返回被修改的围栏 id。
/// 吸附开关必须在调用前算好（`snap_disabled` 内部要读 App，不能在外层可变借用期间重入）。
pub(crate) fn apply_drag_step(pt: (i32, i32), snap_off: bool) -> Option<u32> {
    let c = app::try_app()?;
    let mut a = c.try_borrow_mut().ok()?;
    let id = a.apply_drag(pt, snap_off)?;
    a.sync_fence_icons(id);
    Some(id)
}

/// 围栏窗口自身的鼠标处理（无桌面连接时的回退路径；挂载态由 `hooks` 接管）
pub(crate) unsafe fn handle_window_mouse(hwnd: HWND, msg: u32, lparam: LPARAM) {
    unsafe {
        let Some(id) = ({ app::app().borrow().id_by_hwnd(hwnd.0 as isize) }) else {
            return;
        };
        let cx = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
        let cy = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
        let origin = {
            let a = app::app().borrow();
            a.fence(id).map(app::window_origin)
        };
        let Some((wx, wy)) = origin else { return };
        let pt = (wx + cx, wy + cy);

        match msg {
            WM_LBUTTONDOWN => {
                let hit = { app::app().borrow().hit_test(pt) };
                if let Some((hid, zone)) = hit {
                    mouse_down_on_fence(hid, zone, pt);
                    // 标签页签按下即完成切换，不需要捕获鼠标（也不拖动）
                    if !matches!(zone, HitKind::Tab(_)) {
                        SetCapture(hwnd);
                    }
                }
            }
            WM_MOUSEMOVE => {
                title_mark_moved(pt);
                let dragging = {
                    let a = app::app().borrow();
                    a.drag
                        .map(|d| {
                            (pt.0 - d.start_cursor.0).abs() > DRAG_THRESHOLD
                                || (pt.1 - d.start_cursor.1).abs() > DRAG_THRESHOLD
                        })
                        .unwrap_or(false)
                };
                if dragging {
                    let mut cp = POINT::default();
                    let _ = GetCursorPos(&mut cp);
                    // 吸附开关先于可变借用求值（原因见 hooks.rs 同名处）
                    let snap_off = snap_disabled();
                    if let Some(hid) = apply_drag_step((cp.x, cp.y), snap_off) {
                        // Fences 行为：拖动/缩放时图标跟着围栏实时走，而不是松手才跳过去；
                        // 拖到顶边 / 拖离顶边会立即切换折叠态，隐藏区必须同帧提交
                        update_icon_clipping();
                        refresh_by_id(hid);
                    }
                }
            }
            WM_LBUTTONUP => {
                let clicked = mouse_up_title_click();
                let finished = { app::app().borrow_mut().drag.take().map(|d| d.fence_id) };
                let _ = ReleaseCapture();
                if clicked != 0 {
                    // 标题文字区单击（未移动）：弹出重命名框
                    if let Some(fid) = finished {
                        if fid != clicked {
                            finish_fence_drag(fid);
                        }
                    }
                    show_rename(clicked, 0);
                    return;
                }
                if let Some(fid) = finished {
                    finish_fence_drag(fid);
                }
            }
            WM_RBUTTONUP => {
                let hit = { app::app().borrow().hit_test(pt) };
                if let Some((hid, _)) = hit {
                    show_menu(hwnd, hid);
                }
            }
            _ => {}
        }
    }
}
