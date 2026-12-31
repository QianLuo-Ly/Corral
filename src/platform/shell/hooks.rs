use crate::platform::*;
/// 已为哪一次按下（PressIcon.tick）投递过权威快照。
/// 单击/双击不抓快照（否则每次点图标都要跨进程问 Explorer 一遍，Explorer 一忙就把
/// 挂低层钩子的主线程卡住，点击/双击就变迟钝）；只有真的拖起来才抓一次。
static PRESS_SNAP_TICK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn handle_hook(msg: u32, pt: (i32, i32), wheel: i32) -> bool {
    // 调试：--nudge 模拟拖动期间不响应真实鼠标（否则真实光标移动会接管这次拖动）
    if DEBUG_NUDGE_ACTIVE.load(Ordering::Relaxed) {
        unsafe { hide_drop_highlight() };
        return false;
    }
    // 菜单 / 改名 / 速隐提示期间不接管鼠标；同一次借用里顺手取出是否正在拖围栏，
    // 避免在每次系统鼠标事件上都重复进 App 借两次
    let drag_active = {
        let a = app::app();
        match a.try_borrow() {
            Ok(a) => {
                if a.menu_open || a.renaming || a.hint_open || crate::platform::confirm_active() {
                    clear_hover_cursor();
                    // 菜单 / 改名 / 速隐提示期间不可能在拖图标：保险起见收掉可能残留的落点高亮
                    drop(a);
                    unsafe { hide_drop_highlight() };
                    return false;
                }
                a.drag.is_some()
            }
            Err(_) => return false,
        }
    };
    // 新一轮左键按下：先清掉上一轮可能残留的图标按下态（例如上一次松手时钩子恰好被系统摘掉）
    if msg == WM_LBUTTONDOWN
        && let Ok(mut d) = DRAG_ICON.lock() {
            *d = None;
        }
    // 已经由我们发起的交互（围栏拖动 / 右键拖框 / 菜单等待）必须继续接管到结束，
    // 否则鼠标划过别的窗口时拖动会断掉、状态会残留。
    let busy = drag_active
        || PENDING_MENU.load(Ordering::Relaxed) != 0
        || PENDING_DESKTOP.load(Ordering::Relaxed)
        || RIGHT_DRAG.lock().map(|r| r.down).unwrap_or(false);
    // 左键按在桌面/图标之后、松手之前：鼠标可能滑到别的顶层窗口上（比如拖进贴顶围栏时弹出的华为中转站）。
    // 这段时间必须继续处理指针事件，否则 LButtonUp 会因 over_desktop_context=false 被放走，整次拖放丢失。
    // 但它不算「围栏拖动」，贴顶围栏的悬停展开仍要照常工作。
    // `drag_icon` = 按下后指针已移动超过阈值（真实图标拖拽）：以 DRAG_ICON 的 down/up 生命周期为准，
    // 不依赖 GetAsyncKeyState（虽然 Explorer 原生拖动不会吞按键、异步状态可用，但 DRAG_ICON 已由
    // 钩子自己的 WM_LBUTTONDOWN/UP 维护，语义更直接，也不受 LBTN_SWALLOWED 影响）。
    let (icon_press, drag_icon, press_tick) = match DRAG_ICON.lock() {
        Ok(d) => match d.as_ref() {
            Some(p) => (
                true,
                (p.x - pt.0).abs() > 4 || (p.y - pt.1).abs() > 4,
                p.tick,
            ),
            None => (false, false, 0),
        },
        Err(_) => (false, false, 0),
    };
    // 贴顶围栏悬停展开 / 移开折叠（edge roll-up）
    // 与“是否桌面上下文”无关：鼠标划到别的软件上时也要把贴顶围栏卷起来。
    // 拖拽图标期间（drag_icon）即使钩子处于图标按下态 / busy 也要让卷折条悬停展开生效：
    // 指针停在折叠卷折条（含缓冲带）上就展开，拖走或松手后按正常悬停判定收起。
    if !busy || drag_icon {
        unsafe { update_rollup(pt, drag_icon) };
    }
    // 非交互态统一算一次「光标是否在桌面上下文」：既用于下面的悬停控件判定，
    // 也用于外围窗口放行，避免低层回调里重复 WindowFromPoint/GetAncestor
    let over_desktop = !busy && !icon_press && unsafe { over_desktop_context(pt) };
    // 标题栏悬停控件：进入标题栏才显示菜单/X，离开或开始交互立即隐藏。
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
                        // 锁定围栏不显示悬停控件（≡ 菜单 / × 删除）：锁定后从托盘菜单「解锁所有围栏」解锁。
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
        clear_hover_cursor();
        unsafe { hide_drop_highlight() };
        return false;
    }
    // 锁定：按围栏的 `f.locked` 精确拦截（见下方 WM_LBUTTONDOWN），单个围栏锁定不误伤未锁围栏；
    // 右键不再被 Corral 接管（一律 Explorer 原生），全局 LOCKED 只用于「全部锁定 → 禁止右键拖框新建围栏」。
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
                        if let Some(c) = app::try_app()
                            && let Ok(mut a) = c.try_borrow_mut() {
                                a.drag = None;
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
                // 标题栏悬停控件：左端菜单、右端关闭（仅悬停显示时可点）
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
            // 这里只按 HitTestedItem 记下按下点 + 内存快照里命中的图标名；
            // 真正的归属判定在松手后由主线程完成（见 resolve_desktop_drop）。
            let hint = match app::app().try_borrow() {
                Ok(a) => a.icon_cached_at(pt.0, pt.1).map(str::to_string),
                Err(_) => None,
            };
            if let Ok(mut d) = DRAG_ICON.lock() {
                *d = Some(PressIcon {
                    x: pt.0,
                    y: pt.1,
                    name: hint,
                    tick: unsafe { GetTickCount64() },
                });
                PRESS_SNAP_TICK.store(0, Ordering::Relaxed);
            }
            // 这里绝不投递跨进程快照：普通单击 / 双击打开快捷方式完全不走本程序的跨进程查询，
            // 权威快照等鼠标真的拖过阈值后（WM_MOUSEMOVE 的 drag_icon 分支）再抓一次。
            // 桌面空白双击：只「展示面板」（速隐中则恢复显示），不再触发隐藏；设置里可关闭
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
                    post_any(WM_APP_SHOW_PANELS);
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
                // 第一次真正拖起来才让主线程抓权威快照（命中名 + 选中集合）。
                // 单击 / 双击不走到这里，主线程就不会在点击瞬间被跨进程查询堵住。
                if PRESS_SNAP_TICK.swap(press_tick, Ordering::Relaxed) != press_tick {
                    post_any(WM_APP_PRESS_SNAPSHOT);
                }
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
                    // 绝不在 WH_MOUSE_LL 回调里同步渲染选区：整块分层窗口重绘 + UpdateLayeredWindow
                    // 会拖慢全系统鼠标输入、甚至触发 LowLevelHooksTimeout 被系统摘钩子。
                    // 钩子只记下最新矩形并投递主线程，由主线程异步绘制。
                    if let Ok(mut pending) = SELECTION_PENDING.lock() {
                        *pending = Some((rect, count));
                    }
                    post_any(WM_APP_SELECTION_PREVIEW);
                }
                // 正在拖框建围栏：本次移动只需要选区预览，跳过围栏悬停光标等判定，
                // 减少全局低层钩子的耗时，也避免和系统 / 围栏光标逻辑打架
                return false;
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
                            // 标题栏空白区：移动光标（十字箭头）；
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
                clear_hover_cursor();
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
                if let Some(id) = finished
                    && id != clicked {
                        post_to_fence(id, WM_APP_FINISH_DRAG);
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
                        // 松手瞬间按当前显示几何锁定目标围栏：松手后指针移开、贴顶围栏卷起
                        // 会立刻改变实时可见高度，等到 130ms 后的落位判定再解析会漏判下方格子。
                        // 同时记下是否压在回收站图标上：拖入回收站马上要删除，不做落位 / 归属改判。
                        let (target_id, recycle) = app::try_app()
                            .and_then(|c| c.try_borrow().ok())
                            .map(|a| {
                                (
                                    a.drop_target_at(pt.0, pt.1).map(|i| a.cfg.fences[i].id),
                                    // 压在被围栏面板盖住（未收编）的回收站上不算删：用户看到的是围栏
                                    over_desktop
                                        && a.drop_on_recycle_bin(pt, p.name.as_deref()),
                                )
                            })
                            .unwrap_or((None, false));
                        if let Ok(mut g) = PENDING_DESKTOP_DROP.lock() {
                            *g = Some(DropInfo {
                                press: (p.x, p.y),
                                release: pt,
                                hint: p.name,
                                tick: p.tick,
                                over_desktop,
                                recycle,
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
            // 右键统一交还 Explorer 原生：图标 → 图标菜单，围栏本体 / 桌面空白 → Windows 桌面菜单。
            // 唯一接管：解锁状态下在桌面空白处按住右键拖框新建围栏。为了区分「拖框」和「单击」，
            // 这里先吞下按下（记 RBTN_OWNED）；原地松开时由 WM_RBUTTONUP 补发一次真实右键输入，
            // 让 Explorer 自己走完整的原生右键流程（激活桌面 → WM_CONTEXTMENU → 新式菜单）。
            // 绝不能跨进程伪造 WM_CONTEXTMENU：那样 Explorer 没收到按下、桌面也没被激活，
            // 菜单上下文缺失，会出现「新建 → 文件夹」偶发 0x80004002（E_NOINTERFACE）失败。
            if LOCKED.load(Ordering::Relaxed) || !desktop_blank(pt) {
                return false;
            }
            let over_fence_or_icon = match app::app().try_borrow() {
                Ok(a) => a.visible_fence_at(pt.0, pt.1).is_some() || a.icon_tight_hit(pt.0, pt.1),
                Err(_) => return false,
            };
            if over_fence_or_icon {
                return false;
            }
            RBTN_OWNED.store(true, Ordering::Relaxed);
            PENDING_DESKTOP.store(true, Ordering::Relaxed);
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
        }
        WM_RBUTTONUP => {
            unsafe { hide_drop_highlight() };
            if !RBTN_OWNED.swap(false, Ordering::Relaxed) {
                // 未接管的右键（图标 / 围栏 / 其它窗口）：按下放行过，抬起也放行给 Explorer 原生菜单
                return false;
            }
            // 按下是我们吞的：Explorer 从未见过这次按键，抬起也必须吞掉，绝不能漏给它
            let pending = PENDING_DESKTOP.swap(false, Ordering::Relaxed);
            let state = RIGHT_DRAG.lock().ok().map(|mut rd| {
                let s = *rd;
                rd.down = false;
                rd.creating = false;
                s
            });
            unsafe { hide_selection_overlay() };
            // Esc 取消 / 看门狗清理：不再弹菜单也不再建围栏
            if !pending {
                return true;
            }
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
                // 原地松开（普通右键）：补发一次真实的右键按下 + 抬起，由系统把原生右键送到
                // 光标下的桌面视图，Explorer 走完整的原生菜单流程（含桌面激活与正确上下文）
                unsafe { replay_native_right_click() };
            }
            true
        }
        _ => false,
    }
}

/// 补发一次真实的（注入）右键点击：系统按普通硬件输入把它送到光标下的桌面视图，
/// Explorer 自己完成窗口激活、WM_CONTEXTMENU 与新式右键菜单的全套原生流程。
/// 本程序的低层钩子通过 LLMHF_INJECTED 识别并放行这对注入事件，不会再吞一次。
unsafe fn replay_native_right_click() {
    unsafe {
        mouse_event(MOUSEEVENTF_RIGHTDOWN, 0, 0, 0, 0);
        mouse_event(MOUSEEVENTF_RIGHTUP, 0, 0, 0, 0);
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
            // 注入输入（本程序补发的原生右键、其它自动化工具）：不接管、不计入按下态，
            // 原样放行给系统。LLMHF_INJECTED = 0x00000001
            if ms.flags & 0x0000_0001 != 0 {
                return CallNextHookEx(None, code, wparam, lparam);
            }
            let pt = (ms.pt.x, ms.pt.y);
            // WM_MOUSEWHEEL 的滚轮增量在高字（有符号 16 位），其余消息为 0
            let wheel = if msg == WM_MOUSEWHEEL {
                ((ms.mouseData >> 16) & 0xFFFF) as u16 as i16 as i32
            } else {
                0
            };
            // 新一轮右键按下先清掉上次的接管标记：只有本次确实被本程序吞掉才会重新置位
            if msg == WM_RBUTTONDOWN {
                RBTN_OWNED.store(false, Ordering::Relaxed);
            }
            let handled = handle_hook(msg, pt, wheel);
            // 记下按键是否被我们吞掉：被吞掉的按下不会进系统的异步键状态表
            match msg {
                WM_LBUTTONDOWN => LBTN_SWALLOWED.store(handled, Ordering::Relaxed),
                WM_LBUTTONUP => LBTN_SWALLOWED.store(false, Ordering::Relaxed),
                WM_RBUTTONDOWN => RBTN_SWALLOWED.store(handled, Ordering::Relaxed),
                WM_RBUTTONUP => {
                    RBTN_SWALLOWED.store(false, Ordering::Relaxed);
                    // 桌面右键菜单（含「排序方式」）即将弹出：开启短时高频预检，
                    // 让 Explorer 原生排序后几乎立刻归位，不再等满 1.5s 轮询。
                    // 只对桌面上下文里的右键开启：之前全系统任何右键（浏览器 / IDE / 其它软件）
                    // 都会拉开 8s 高频窗口，每 120ms 跨进程查一遍归属图标位置，持续占用 explorer。
                    if over_desktop_context(pt) {
                        begin_sort_watch();
                    }
                }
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
        if code >= 0 && crate::platform::confirm_active() {
            // 删除确认框显示期间不接管键盘（ESC / 回车交给对话框自己处理）
            return CallNextHookEx(None, code, wparam, lparam);
        }
        if code >= 0 {
            let msg = wparam.0 as u32;
            if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
                let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
                // F2 重命名：只对桌面里悬停标题的围栏生效，不干扰其他软件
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

