use crate::platform::*;
fn handle_hook(msg: u32, pt: (i32, i32), wheel: i32) -> bool {
    // 调试：--nudge 模拟拖动期间不响应真实鼠标（否则真实光标移动会接管这次拖动）
    if DEBUG_NUDGE_ACTIVE.load(Ordering::Relaxed) {
        unsafe { hide_drop_highlight() };
        return false;
    }
    {
        let a = app::app();
        match a.try_borrow() {
            Ok(a) => {
                if a.menu_open || a.renaming || a.hint_open {
                    HOVER_CURSOR.store(0, Ordering::Relaxed);
                    // 菜单 / 改名 / 速隐提示期间不可能在拖图标：保险起见收掉可能残留的落点高亮
                    drop(a);
                    unsafe { hide_drop_highlight() };
                    return false;
                }
            }
            Err(_) => return false,
        }
    }
    // 新一轮左键按下：先清掉上一轮可能残留的图标按下态（例如上一次松手时钩子恰好被系统摘掉）
    if msg == WM_LBUTTONDOWN {
        if let Ok(mut d) = DRAG_ICON.lock() {
            *d = None;
        }
    }
    // 已经由我们发起的交互（围栏拖动 / 右键拖框 / 菜单等待）必须继续接管到结束，
    // 否则鼠标划过别的窗口时拖动会断掉、状态会残留。
    let busy = {
        let a = app::app();
        match a.try_borrow() {
            Ok(a) => {
                a.drag.is_some()
                    || PENDING_MENU.load(Ordering::Relaxed) != 0
                    || PENDING_DESKTOP.load(Ordering::Relaxed)
            }
            Err(_) => false,
        }
    } || RIGHT_DRAG.lock().map(|r| r.down).unwrap_or(false);
    // 左键按在桌面/图标之后、松手之前：鼠标可能滑到别的顶层窗口上（比如拖进贴顶围栏时弹出的华为中转站）。
    // 这段时间必须继续处理指针事件，否则 LButtonUp 会因 over_desktop_context=false 被放走，整次拖放丢失。
    // 但它不算「围栏拖动」，贴顶围栏的悬停展开仍要照常工作。
    // `drag_icon` = 按下后指针已移动超过阈值（真实图标拖拽）：以 DRAG_ICON 的 down/up 生命周期为准，
    // 不依赖 GetAsyncKeyState（虽然 Explorer 原生拖动不会吞按键、异步状态可用，但 DRAG_ICON 已由
    // 钩子自己的 WM_LBUTTONDOWN/UP 维护，语义更直接，也不受 LBTN_SWALLOWED 影响）。
    let (icon_press, drag_icon) = match DRAG_ICON.lock() {
        Ok(d) => match d.as_ref() {
            Some(p) => (true, (p.x - pt.0).abs() > 4 || (p.y - pt.1).abs() > 4),
            None => (false, false),
        },
        Err(_) => (false, false),
    };
    // 贴顶围栏悬停展开 / 移开折叠（Fences 新版 edge roll-up）
    // 与“是否桌面上下文”无关：鼠标划到别的软件上时也要把贴顶围栏卷起来。
    // 拖拽图标期间（drag_icon）即使钩子处于图标按下态 / busy 也要让卷折条悬停展开生效：
    // 指针停在折叠卷折条（含缓冲带）上就展开，拖走或松手后按正常悬停判定收起。
    if !busy || drag_icon {
        unsafe { update_rollup(pt, drag_icon) };
    }
    // 非交互态统一算一次「光标是否在桌面上下文」：既用于下面的悬停控件判定，
    // 也用于外围窗口放行，避免低层回调里重复 WindowFromPoint/GetAncestor
    let over_desktop = !busy && !icon_press && unsafe { over_desktop_context(pt) };
    // Fences 标题栏悬停控件：进入标题栏才显示菜单/X，离开或开始交互立即隐藏。
    // 光标被别的程序窗口盖住时不能判定悬停（否则背景里的围栏会跟着鼠标乱刷面板）。
    let mut hover_hit: Option<(u32, HitKind)> = None;
    {
        let hover_id = if busy || icon_press || !over_desktop {
            0
        } else {
            match app::app().try_borrow() {
                Ok(a) => match a.hit_test(pt) {
                    Some((id, kind)) => {
                        hover_hit = Some((id, kind));
                        // 锁定围栏不显示悬停控件（≡ 菜单 / × 删除）：锁定后只能通过右键菜单解锁。
                        // 标题文字区 / 标签页签也算标题栏悬停，光标移到上面时控件不闪烁消失
                        if matches!(kind, HitKind::Title | HitKind::TitleText | HitKind::Tab(_))
                            && a.fence(id).map(|f| !f.locked).unwrap_or(false)
                        {
                            id
                        } else {
                            0
                        }
                    }
                    None => 0,
                },
                Err(_) => 0,
            }
        };
        let old = HOVER_TITLE.swap(hover_id, Ordering::Relaxed);
        if old != hover_id {
            // 低层鼠标钩子回调要尽快返回：把重绘投递给围栏窗口的主消息循环去做，
            // 绝不在钩子里同步渲染面板（否则会给全系统鼠标输入引入延迟）
            if old != 0 {
                post_to_fence(old, WM_APP_REFRESH);
            }
            if hover_id != 0 {
                post_to_fence(hover_id, WM_APP_REFRESH);
            }
        }
    }
    // Peek 浮空预览：速隐状态下光标移到显示器顶边感应条临时浮出，下移超出滞回带自动收起；
    // 移到别的应用窗口上时 `over_desktop=false` 也会触发收起。只在非拖拽、非按住图标时做
    // 零分配纯判定并投递主线程（绝不在钩子里同步渲染面板）；菜单 / 改名 / 提示窗 / 调试
    // 模拟拖动已在前面早退，不改变预览状态。
    if msg == WM_MOUSEMOVE && !busy && !icon_press {
        peek::note_cursor(pt, over_desktop);
    }
    if !busy && !icon_press && !over_desktop {
        // 光标在其他软件窗口上：完全放行，绝不吞事件、绝不碰它的光标
        HOVER_CURSOR.store(0, Ordering::Relaxed);
        unsafe { hide_drop_highlight() };
        return false;
    }
    // 锁定：按围栏的 `f.locked` 精确拦截（见下方 WM_LBUTTONDOWN / WM_RBUTTONDOWN），
    // 不再用全局 LOCKED 一刀切 —— 否则单个围栏锁定会误伤其他未锁围栏，
    // 或者把所有锁定围栏的右键菜单（解锁入口）也一起吞掉。
    // 全局 LOCKED 只用于「全部锁定 → 禁止拖框新建围栏」（WM_RBUTTONDOWN 桌面分支）。
        match msg {
            // 溢出滚动：指针所在展开围栏有隐藏行时按整行滚动（只改内存 scroll_row，纯几何夹紧）。
            // 同步真实图标 / 重绘 / 落盘都投递给围栏窗口主线程处理：钩子内不做跨进程搬图标与写盘。
            WM_MOUSEWHEEL => {
                if wheel == 0 || busy || icon_press || drag_icon {
                    return false;
                }
                let scrolled = match app::app().try_borrow_mut() {
                    Ok(mut a) => a.wheel_scroll_at(pt, wheel),
                    Err(_) => None,
                };
                if let Some(id) = scrolled {
                    post_to_fence(id, WM_APP_SCROLL_FENCE);
                    true
                } else {
                    false
                }
            }
            WM_LBUTTONDOWN => {
                // 新一轮交互开始：上一轮可能残留的落点高亮立即收掉
                unsafe { hide_drop_highlight() };
                TAB_SWALLOW.store(false, Ordering::Relaxed);
                // 上一轮拖动的 LButtonUp 若整个丢失（钩子被摘 / 被别的钩子吞），新的按下先收掉旧拖动，
                // 否则 drag 状态会永久卡在 Some，之后没按左键也会跟着鼠标搬围栏。
                let stale = app::try_app()
                    .and_then(|c| c.try_borrow().ok())
                    .and_then(|a| a.drag.map(|d| d.fence_id));
                if let Some(sid) = stale {
                    let same = app::try_app()
                        .and_then(|c| c.try_borrow().ok())
                        .and_then(|a| a.hit_test(pt))
                        .map(|(id, _)| id)
                        == Some(sid);
                    // 同一围栏上重新按下：begin_drag 会直接覆盖旧状态，不用提交
                    if !same {
                        if let Some(c) = app::try_app() {
                            if let Ok(mut a) = c.try_borrow_mut() {
                                a.drag = None;
                            }
                        }
                        post_to_fence(sid, WM_APP_FINISH_DRAG);
                    }
                }
            // 先做纯内存命中：落在围栏本体 / 标题 / 缩放边 = 拖动或缩放围栏，与图标拖放无关
            // （悬停判定已经算过同一点的命中结果，直接复用，别在钩子里再扫一遍全部围栏与图标）
            let hit = match hover_hit {
                Some(h) => Some(h),
                None => match app::app().try_borrow() {
                    Ok(a) => a.hit_test(pt),
                    Err(_) => return false,
                },
            };
            if std::env::var_os("CORRAL_DEBUG").is_some() {
                let desk = app::app().try_borrow().ok().map(|a| a.desk.is_some());
                eprintln!("[dbg] down pt={pt:?} hit={hit:?} desk={desk:?} over={} locked={}", unsafe { over_desktop_context(pt) }, LOCKED.load(Ordering::Relaxed));
            }
            if let Some((id, zone)) = hit {
                // 标签页签：点击切换标签组激活成员——不启动拖动、不改名、不弹菜单；
                // 锁定的围栏也允许切标签（锁定只禁移动 / 缩放 / 改名）。钩子内不同步渲染，
                // 投递消息给围栏窗口主线程执行完整切换流程，并吞掉左键按下 / 抬起。
                if let HitKind::Tab(target) = zone {
                    if let Ok(mut d) = DRAG_ICON.lock() {
                        *d = None;
                    }
                    super::mouse::title_clear();
                    let group = app::app()
                        .try_borrow()
                        .ok()
                        .and_then(|a| a.fence(id).map(|f| f.tab_group))
                        .unwrap_or(0);
                    if group != 0 {
                        post_tab_switch(group, target);
                    }
                    TAB_SWALLOW.store(true, Ordering::Relaxed);
                    return true;
                }
                // 锁定围栏：左键不接管（直接放行给 Explorer），既不拖动 / 缩放，也不进入单击改名；
                // 图标点击与拖入拖出仍由 Explorer 原生处理。
                let locked = app::app()
                    .try_borrow()
                    .map(|a| a.fence(id).map(|f| f.locked).unwrap_or(true))
                    .unwrap_or(true);
                if locked {
                    return false;
                }
                if let Ok(mut d) = DRAG_ICON.lock() {
                    *d = None;
                }
                // Fences 标题栏悬停控件：左端菜单、右端关闭（仅悬停显示时可点）
                if matches!(zone, HitKind::Title | HitKind::TitleText)
                    && HOVER_TITLE.load(Ordering::Relaxed) == id
                {
                    let ctrl = match app::app().try_borrow() {
                        Ok(a) => a
                            .fence(id)
                            .and_then(|f| a.title_control_at(f, pt.0, pt.1))
                            .unwrap_or(0),
                        Err(_) => 0,
                    };
                    if ctrl == 1 {
                        post_to_fence(id, WM_APP_MENU);
                        return true;
                    }
                    if ctrl == 2 {
                        post_to_fence(id, WM_APP_DELETE_FENCE);
                        return true;
                    }
                }
                // 标题文字区单击 = 改名候选（不启动拖动）；标题空白区 = 直接拖动；缩放边 = 缩放
                mouse_down_on_fence(id, zone, pt);
                post_refresh_for_drag();
                return true;
            }
            // 图标交互全部回归 Explorer 原生（图标是 SysListView32 的真实项）。
            // 这里只按 Fences `HitTestedItem` 记下按下点 + 内存快照里命中的图标名；
            // 真正的归属判定在松手后由主线程完成（见 resolve_desktop_drop）。
            let hint = match app::app().try_borrow() {
                Ok(a) => {
                    let (cw, ch) = (a.cell_w.max(1), a.cell_h.max(1));
                    a.icon_screen
                        .iter()
                        .find(|(_, x, y)| pt.0 >= *x && pt.0 < *x + cw && pt.1 >= *y && pt.1 < *y + ch)
                        .map(|(n, _, _)| n.clone())
                }
                Err(_) => None,
            };
            if let Ok(mut d) = DRAG_ICON.lock() {
                *d = Some(PressIcon {
                    x: pt.0,
                    y: pt.1,
                    name: hint,
                    tick: unsafe { GetTickCount64() },
                });
            }
            // 让主线程趁拖动刚开始抓一份权威快照：LVM_HITTEST 命中的图标名 + 当前选中集合
            post_any(WM_APP_PRESS_SNAPSHOT);
            // 桌面空白双击：进入/退出「快速隐藏（速隐）」，设置里可关闭
            let dbl_ok = app::app()
                .try_borrow()
                .map(|a| a.cfg.settings.dblclick_hide_icons)
                .unwrap_or(true);
            if dbl_ok && desktop_blank(pt) {
                let now = unsafe { GetTickCount64() };
                let mut is_dbl = false;
                if let Ok(mut last) = LAST_CLICK.lock() {
                    if now.saturating_sub(last.t) < 450 && (last.x - pt.0).abs() < 6 && (last.y - pt.1).abs() < 6 {
                        is_dbl = true;
                        last.t = 0;
                    } else {
                        last.t = now;
                        last.x = pt.0;
                        last.y = pt.1;
                    }
                }
                if is_dbl {
                    post_any(WM_APP_TOGGLE_ICONS);
                    return true;
                }
            }
            false
        }
        WM_MOUSEMOVE => {
            // 标题按下后移动过 → 判定为拖动，抬起时不再弹命名框
            title_mark_moved(pt);
            // 图标拖动落点高亮：真实桌面图标拖拽（按下后已移动超过阈值）悬停在展开围栏内容区上时
            // 显示 / 更新目标格高亮卡片；移出围栏、松开前、非拖拽态立即隐藏。
            // 只在目标格变化时才重贴图（App::drop_hover_at + update_drop_highlight 内部去重）。
            if drag_icon && !busy {
                unsafe { update_drop_highlight(pt) };
            } else {
                unsafe { hide_drop_highlight() };
            }
            // 右键框选拖动：实时更新选区预览（不吞事件，光标才能动）
            let sel = {
                let Ok(mut rd) = RIGHT_DRAG.lock() else { return false };
                if rd.down && PENDING_DESKTOP.load(Ordering::Relaxed) {
                    if !rd.creating
                        && ((pt.0 - rd.start.0).abs() > 6 || (pt.1 - rd.start.1).abs() > 6)
                    {
                        rd.creating = true;
                    }
                    if rd.creating {
                        // 拖框边界按虚拟屏（所有显示器并集，含副屏负坐标）而不是主屏尺寸
                        let screen = virtual_screen();
                        let alt = unsafe { (GetAsyncKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0 };
                        let snap_off = !app::app()
                            .try_borrow()
                            .map(|a| a.cfg.settings.snap_enabled)
                            .unwrap_or(true);
                        let (rect, count) = {
                            let g = match DRAFT_SNAP.lock() {
                                Ok(g) => g,
                                Err(_) => return false,
                            };
                            match g.as_ref() {
                                Some(s) => {
                                    let rect = snapped_draft(rd.start, pt, s, alt || snap_off, screen);
                                    (rect, preview_count(rect, s))
                                }
                                None => (
                                    app::App::draft_rect_from_edges(
                                        rd.start.0,
                                        rd.start.1,
                                        pt.0,
                                        pt.1,
                                        rd.start.0.min(pt.0),
                                        rd.start.1.min(pt.1),
                                        rd.start.0.max(pt.0),
                                        rd.start.1.max(pt.1),
                                        screen,
                                    ),
                                    0,
                                ),
                            }
                        };
                        rd.rect = rect;
                        Some((rect, count))
                    } else {
                        None
                    }
                } else {
                    None
                }
            };
            if let Some((rect, count)) = sel {
                let key = (rect.0, rect.1, rect.2, rect.3, count);
                let changed = match SELECT_LAST.lock() {
                    Ok(mut last) => {
                        if *last == Some(key) {
                            false
                        } else {
                            *last = Some(key);
                            true
                        }
                    }
                    Err(_) => true,
                };
                if changed {
                    unsafe { update_selection_overlay(rect, count) };
                }
            }
            let (dragging, drag_edges, drag_move, hover_edges, hover_move) = match app::app().try_borrow() {
                Ok(a) => match a.drag {
                    Some(d) => {
                        // 按下后位移超过阈值才算真正开始拖动：否则单击标题/边角时的手抖会把
                        // 围栏挪走几像素并写 pins，单击改名又跳过 finish，钉子就留在界面上
                        let moved = (pt.0 - d.start_cursor.0).abs() > DRAG_THRESHOLD
                            || (pt.1 - d.start_cursor.1).abs() > DRAG_THRESHOLD;
                        // 按下瞬间（刚过手抖阈值前）就保持该拖动类型对应的光标，
                        // 不能先落回箭头再变缩放/移动光标，否则起拖时会闪一下
                        let (edges, mv) = match d.kind {
                            DragKind::Resize(e) => (Some(e), false),
                            DragKind::Move => (None, true),
                        };
                        (moved, edges, mv, None, false)
                    }
                    None => {
                        // 无活动拖动时判定悬停缩放边 / 移动光标；悬停判定已算过命中就直接复用
                        let hit = match hover_hit {
                            Some(h) => Some(h),
                            None => a.hit_test(pt),
                        };
                        let (edges, mv) = match hit {
                            Some((id, HitKind::Resize(e))) => {
                                // 锁定围栏不显示缩放光标（不可缩放）
                                let locked = a.fence(id).map(|f| f.locked).unwrap_or(true);
                                (if locked { None } else { Some(e) }, false)
                            }
                            // 标题栏空白区：Fences 式移动光标（十字箭头）；
                            // 悬停时出现的 ≡ / × 控件区保持普通箭头，免得像拖拽热区；
                            // 锁定围栏不显示移动光标
                            Some((id, HitKind::Title)) => {
                                let locked = a.fence(id).map(|f| f.locked).unwrap_or(true);
                                if locked {
                                    (None, false)
                                } else {
                                    let ctrl = a
                                        .fence(id)
                                        .and_then(|f| a.title_control_at(f, pt.0, pt.1))
                                        .unwrap_or(0);
                                    (None, ctrl == 0)
                                }
                            }
                            // 标题文字区：只响应单击改名、不拖围栏，保持普通箭头光标
                            Some((_, HitKind::TitleText)) => (None, false),
                            _ => (None, false),
                        };
                        (false, None, false, edges, mv)
                    }
                },
                Err(_) => (false, None, false, None, false),
            };
            if let Some(e) = drag_edges.or(hover_edges) {
                let cur = unsafe { set_edge_cursor(e) }.0 as isize;
                HOVER_CURSOR.store(cur, Ordering::Relaxed);
                if cur != 0 {
                    unsafe { arm_cursor_timer() };
                }
            } else if drag_move || hover_move {
                let cur = unsafe { set_move_cursor() }.0 as isize;
                HOVER_CURSOR.store(cur, Ordering::Relaxed);
                if cur != 0 {
                    unsafe { arm_cursor_timer() };
                }
            } else {
                HOVER_CURSOR.store(0, Ordering::Relaxed);
            }
            if !dragging {
                return false;
            }
            // 吸附开关必须在拿到 App 的可变借用之前求值：snap_disabled 内部要读 App，
            // 放在 apply_drag 的实参里会在可变借用期间再借一次，真实鼠标拖动时直接 panic
            let snap_off = snap_disabled();
            // 全局钩子也负责实时搬图标（鼠标不在围栏窗口上、但在拖动中时）
            let _ = apply_drag_step(pt, snap_off);
            // 拖到顶边 / 拖离顶边会立即切换折叠态：图标隐藏区必须跟着同一帧更新，
            // 否则 pins 会把图标画在折叠条上，并在松手时被定格成 ghost
            unsafe { update_icon_clipping() };
            post_refresh_for_drag();
            // 不能吞掉移动事件，否则光标本身不会动，拖拽就卡死了
            false
        }
        WM_LBUTTONUP => {
            // 落点高亮必须在松手瞬间立即消失（不等 DropInfo 延迟落位 / slide 补间结束）
            unsafe { hide_drop_highlight() };
            // 刚才按下的是标签页签：切换已由主线程消息执行，抬起直接吞掉，避免 Explorer 选中桌面图标
            if TAB_SWALLOW.swap(false, Ordering::Relaxed) {
                if let Ok(mut d) = DRAG_ICON.lock() {
                    *d = None;
                }
                return true;
            }
            // 图标的选中 / 双击打开 / 拖出 / 跨栏转移全部由 Explorer 原生处理，
            // 本程序只负责松手后按 `HitTestedItem → ptDrop` 记录归属并摆位。
            // 单击标题文字（按下后没移动）：取消拖动候选，直接原地弹命名框
            let clicked = mouse_up_title_click();
            if clicked != 0 {
                let finished = match app::app().try_borrow_mut() {
                    Ok(mut a) => a.drag.take().map(|d| d.fence_id),
                    Err(_) => None,
                };
                if let Ok(mut d) = DRAG_ICON.lock() {
                    *d = None;
                }
                if let Some(id) = finished {
                    if id != clicked {
                        post_to_fence(id, WM_APP_FINISH_DRAG);
                    }
                }
                // 不在钩子里同步建命名窗口，投递给围栏窗口消息循环处理
                post_to_fence(clicked, WM_APP_RENAME_FENCE);
                return true;
            }
            // 松手点也应用一次：主线程渲染期间钩子会丢掉个别移动事件，
            // 不补这一下围栏/缩放会停在离光标最后位置差几像素的地方。
            // 必须在取走 drag 状态之前调 apply_drag（apply_drag 依赖 self.drag）。
            let was_dragging = app::app().try_borrow().map(|a| a.drag.is_some()).unwrap_or(false);
            if was_dragging {
                let snap_off = snap_disabled();
                let _ = apply_drag_step(pt, snap_off);
                unsafe { update_icon_clipping() };
                DRAG_DIRTY.store(false, Ordering::Relaxed);
                post_refresh_for_drag();
            }
            let finished = match app::app().try_borrow_mut() {
                Ok(mut a) => a.drag.take().map(|d| d.fence_id),
                Err(_) => None,
            };
            if let Some(id) = finished {
                if let Ok(mut d) = DRAG_ICON.lock() {
                    *d = None;
                }
                post_to_fence(id, WM_APP_FINISH_DRAG);
                true
            } else {
                // 真实桌面图标拖放结束：把按下点、松手点和按下时的图标名交给主线程。
                // 钩子内不做跨进程 IO / 写盘，避免低层钩子超时被系统静默卸载。
                // 只是单击（几乎没有移动）不算拖放，避免把图标误归到它恰好压着的围栏里。
                let press = DRAG_ICON.lock().ok().and_then(|mut d| d.take());
                if let Some(p) = press {
                    // Ctrl+拖 = 复制、Alt+拖 = 创建快捷方式：原图标都不会离开原位，
                    // 这不是「移动图标」，不能按松手点改归属（复制出来的新图标留给 Explorer 自己管）。
                    let modifier = unsafe {
                        let ctrl = (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
                        let alt = (GetAsyncKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
                        ctrl || alt
                    };
                    let moved = !modifier && ((p.x - pt.0).abs() > 4 || (p.y - pt.1).abs() > 4);
                    if moved {
                        // 松手在别的程序窗口上（例如把图标拖进微信/浏览器）时，不能按屏幕坐标
                        // 把它算进恰好被窗口盖住的围栏——交给主线程按图标真实位置判断。
                        let over_desktop = unsafe { over_desktop_context(pt) };
                        if std::env::var_os("CORRAL_DEBUG").is_some() {
                            eprintln!(
                                "[dbg] desktop_drop press=({},{}) release={pt:?} hint={:?} over_desktop={over_desktop}",
                                p.x, p.y, p.name
                            );
                        }
                        // 松手瞬间按当前显示几何锁定目标围栏：松手后指针移开、贴顶围栏卷起
                        // 会立刻改变实时可见高度，等到 130ms 后的落位判定再解析会漏判下方格子。
                        let target_id = app::try_app()
                            .and_then(|c| c.try_borrow().ok())
                            .and_then(|a| a.drop_target_at(pt.0, pt.1).map(|i| a.cfg.fences[i].id));
                        if let Ok(mut g) = PENDING_DESKTOP_DROP.lock() {
                            *g = Some(DropInfo {
                                press: (p.x, p.y),
                                release: pt,
                                hint: p.name,
                                tick: p.tick,
                                over_desktop,
                                target: target_id,
                            });
                        }
                        post_any(WM_APP_DESKTOP_DROP);
                    }
                }
                false
            }
        }
        WM_RBUTTONDOWN => {
            unsafe { hide_drop_highlight() };
            // 右键目标分层：
            // 1. 围栏本体（标题栏 / 空白 / 图标格透明边距）→ 我们的围栏菜单；
            // 2. 真实图标内容盒 → 放行给 Explorer 弹该图标的原生命令菜单；
            // 3. 桌面空白 → 我们的桌面菜单。
            // 图标格必须按实际内容盒区分，不能整格放行：右键落在格子边距时 Explorer 会当成
            // 桌面空白弹系统桌面菜单，表现为「一会系统菜单一会咱们的菜单」。
            let (menu_id, pass_icon) = match app::app().try_borrow() {
                Ok(a) => match hover_hit.or_else(|| a.hit_test(pt)) {
                    Some((id, _)) => (Some(id), false),
                    None => {
                        if a.icon_tight_hit(pt.0, pt.1) {
                            (None, true)
                        } else {
                            (a.visible_fence_at(pt.0, pt.1), false)
                        }
                    }
                },
                Err(_) => (hover_hit.map(|(id, _)| id), false),
            };
            if let Some(id) = menu_id {
                PENDING_MENU.store(id, Ordering::Relaxed);
                true
            } else if pass_icon {
                false
            } else if desktop_blank(pt) {
                // 桌面空白处右键：按住拖动 = 拖框创建分区，原地松开 = 弹桌面菜单
                PENDING_DESKTOP.store(true, Ordering::Relaxed);
                if LOCKED.load(Ordering::Relaxed) {
                    // 全部围栏已锁定：不允许拖框新建围栏，但右键单击仍弹出桌面菜单（可在此解锁）
                    return true;
                }
                if let Ok(mut snap) = DRAFT_SNAP.lock() {
                    *snap = Some(build_draft_snap());
                }
                if let Ok(mut rd) = RIGHT_DRAG.lock() {
                    rd.down = true;
                    rd.creating = false;
                    rd.start = pt;
                    rd.rect = (0, 0, 0, 0);
                }
                if let Ok(mut last) = SELECT_LAST.lock() {
                    *last = None;
                }
                true
            } else {
                false
            }
        }
        WM_RBUTTONUP => {
            unsafe { hide_drop_highlight() };
            let id = PENDING_MENU.swap(0, Ordering::Relaxed);
            if id != 0 {
                post_to_fence(id, WM_APP_MENU);
                return true;
            }
            let pending = PENDING_DESKTOP.swap(false, Ordering::Relaxed);
            let state = RIGHT_DRAG.lock().ok().map(|mut rd| {
                let s = *rd;
                rd.down = false;
                rd.creating = false;
                s
            });
            unsafe { hide_selection_overlay() };
            if pending {
                let (armed, rect) = state.map(|s| (s.creating, s.rect)).unwrap_or((false, (0, 0, 0, 0)));
                if armed && rect.2 > 0 && rect.3 > 0 {
                    if let Ok(mut g) = PENDING_RECT.lock() {
                        *g = Some(rect);
                    }
                    post_any(WM_APP_CREATE_MENU);
                } else {
                    if let Ok(mut g) = PENDING_RECT.lock() {
                        *g = None;
                    }
                    if let Ok(mut g) = DRAFT_SNAP.lock() {
                        *g = None;
                    }
                    post_any(WM_APP_DESKTOP_MENU);
                }
                true
            } else {
                false
            }
        }
        _ => false,
    }
}

/// ESC 取消当前右键拖框（仍按住右键也立即放弃，松开时不会再弹菜单）
fn cancel_right_drag() -> bool {
    let active = match RIGHT_DRAG.lock() {
        Ok(mut rd) => {
            let a = rd.down || rd.creating;
            rd.down = false;
            rd.creating = false;
            a
        }
        Err(_) => false,
    };
    if !active {
        return false;
    }
    PENDING_DESKTOP.store(false, Ordering::Relaxed);
    if let Ok(mut g) = PENDING_RECT.lock() {
        *g = None;
    }
    if let Ok(mut g) = DRAFT_SNAP.lock() {
        *g = None;
    }
    unsafe { hide_selection_overlay() };
    true
}

pub(crate) unsafe extern "system" fn mouse_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        if code >= 0 {
            // 心跳：窗口循环用它 + 光标移动判断钩子是否被系统静默摘掉，掉了就自动重装
            HOOK_LAST_EVENT.store(GetTickCount64(), Ordering::Relaxed);
            let msg = wparam.0 as u32;
            let ms = &*(lparam.0 as *const MSLLHOOKSTRUCT);
            let pt = (ms.pt.x, ms.pt.y);
            // WM_MOUSEWHEEL 的滚轮增量在高字（有符号 16 位），其余消息为 0
            let wheel = if msg == WM_MOUSEWHEEL {
                ((ms.mouseData >> 16) & 0xFFFF) as u16 as i16 as i32
            } else {
                0
            };
            let handled = handle_hook(msg, pt, wheel);
            // 记下按键是否被我们吞掉：被吞掉的按下不会进系统的异步键状态表
            match msg {
                WM_LBUTTONDOWN => LBTN_SWALLOWED.store(handled, Ordering::Relaxed),
                WM_LBUTTONUP => LBTN_SWALLOWED.store(false, Ordering::Relaxed),
                WM_RBUTTONDOWN => RBTN_SWALLOWED.store(handled, Ordering::Relaxed),
                WM_RBUTTONUP => RBTN_SWALLOWED.store(false, Ordering::Relaxed),
                _ => {}
            }
            if handled {
                return LRESULT(1);
            }
        }
        CallNextHookEx(None, code, wparam, lparam)
    }
}

pub(crate) unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        if code >= 0 {
            let msg = wparam.0 as u32;
            if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
                let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
                // Fences 官方 F2 重命名：只对桌面里悬停标题的围栏生效，不干扰其他软件
                if kb.vkCode == VK_F2.0 as u32 {
                    let id = HOVER_TITLE.load(Ordering::Relaxed);
                    if id != 0 {
                        let mut pt = POINT::default();
                        let _ = GetCursorPos(&mut pt);
                        if over_desktop_context((pt.x, pt.y)) {
                            post_to_fence(id, WM_APP_RENAME_FENCE);
                            return LRESULT(1);
                        }
                    }
                }
                if PENDING_DESKTOP.load(Ordering::Relaxed)
                    && kb.vkCode == VK_ESCAPE.0 as u32
                    && cancel_right_drag()
                {
                    return LRESULT(1);
                }
                // 图标拖动中按 Esc：Explorer 会取消本次拖放 → 落点高亮立即隐藏，
                // 并丢弃这次按下态（松手时不再按拖放处理，图标原地不动）。不吞 Esc。
                if kb.vkCode == VK_ESCAPE.0 as u32 {
                    let had_press = DRAG_ICON.lock().map(|mut d| d.take().is_some()).unwrap_or(false);
                    if had_press {
                        hide_drop_highlight();
                    }
                }
            }
        }
        CallNextHookEx(None, code, wparam, lparam)
    }
}

// ---------------------------------------------------------------- 右键菜单

