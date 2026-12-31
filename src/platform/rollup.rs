use super::*;

/// 系统光标句柄缓存：缩放边 / 移动光标会在悬停移动时反复切换，LoadCursorW 每次都是系统调用
unsafe fn cached_sys_cursor(id: PCWSTR, slot: &AtomicIsize) -> HCURSOR {
    unsafe {
        let v = slot.load(Ordering::Relaxed);
        if v != 0 {
            return HCURSOR(v as *mut std::ffi::c_void);
        }
        match LoadCursorW(None, id) {
            Ok(c) => {
                slot.store(c.0 as isize, Ordering::Relaxed);
                c
            }
            Err(_) => HCURSOR(std::ptr::null_mut()),
        }
    }
}

pub(crate) unsafe fn set_edge_cursor(edges: u8) -> HCURSOR {
    unsafe {
        use corral_dock_protocol::{
            CURSOR_KIND_SIZE_NESW, CURSOR_KIND_SIZE_NS, CURSOR_KIND_SIZE_NWSE, CURSOR_KIND_SIZE_WE,
        };
        static C_NWSE: AtomicIsize = AtomicIsize::new(0);
        static C_NESW: AtomicIsize = AtomicIsize::new(0);
        static C_WE: AtomicIsize = AtomicIsize::new(0);
        static C_NS: AtomicIsize = AtomicIsize::new(0);
        let horiz = edges & (EDGE_L | EDGE_R) != 0;
        let vert = edges & (EDGE_T | EDGE_B) != 0;
        let (id, slot, kind) = if horiz && vert {
            if (edges & EDGE_L != 0 && edges & EDGE_T != 0) || (edges & EDGE_R != 0 && edges & EDGE_B != 0) {
                (IDC_SIZENWSE, &C_NWSE, CURSOR_KIND_SIZE_NWSE)
            } else {
                (IDC_SIZENESW, &C_NESW, CURSOR_KIND_SIZE_NESW)
            }
        } else if horiz {
            (IDC_SIZEWE, &C_WE, CURSOR_KIND_SIZE_WE)
        } else {
            (IDC_SIZENS, &C_NS, CURSOR_KIND_SIZE_NS)
        };
        let c = cached_sys_cursor(id, slot);
        if !c.0.is_null() {
            SetCursor(Some(c));
        }
        // 光标实际落在 explorer 的桌面列表 / DefView 上：本线程 SetCursor 改不了屏幕光标，
        // 把形状发布给 explorer 内的 DLL，由它在 shell UI 线程的 WM_SETCURSOR 里设置
        crate::dock::set_hover_cursor(kind);
        c
    }
}

/// 标题栏空白区悬停 / 拖动中的移动光标（十字箭头）
pub(crate) unsafe fn set_move_cursor() -> HCURSOR {
    unsafe {
        static C_ALL: AtomicIsize = AtomicIsize::new(0);
        let c = cached_sys_cursor(IDC_SIZEALL, &C_ALL);
        if !c.0.is_null() {
            SetCursor(Some(c));
        }
        crate::dock::set_hover_cursor(corral_dock_protocol::CURSOR_KIND_SIZE_ALL);
        c
    }
}

/// 清掉悬停 / 拖动光标：恢复系统默认箭头（围栏窗口自己的光标状态 + 发布给 explorer 内 DLL 的形状）
pub(crate) fn clear_hover_cursor() {
    HOVER_CURSOR.store(0, Ordering::Relaxed);
    crate::dock::set_hover_cursor(corral_dock_protocol::CURSOR_KIND_NONE);
}

/// 贴顶围栏的悬停交互：鼠标移到围栏标题/区域上展开，移开就卷起。
/// `drag` = 正在按住左键拖动图标：此时折叠卷折条带一层缓冲带，指针靠近条就展开，
/// 方便把图标拖进格子；松手后调用方传 false，按正常悬停判定保持/收起，不会卡死展开。
/// 只在状态真的变化时重排图标 + 重绘，避免每帧刷新。
pub(crate) unsafe fn update_rollup(pt: (i32, i32), drag: bool) {
    unsafe {
        if ROLLUP_PIN.load(Ordering::Relaxed) >= 0 {
            // 调试钉住中（corral.exe --hover <id>）：忽略真实鼠标，直到 --hover 0 解除
            return;
        }
        // 一次借用同时读设置与做命中；未开启卷帘直接归零（下面 swap 无变化即返回）
        let hovered = match app::app().try_borrow() {
            Ok(a) => {
                if !a.cfg.settings.rollup_enabled {
                    0
                } else {
                    let pad = a.cfg.settings.rollup_hover_pad.clamp(0, 40);
                    // 命中区域与两段式选择（精确命中优先于外扩命中）见 `pick_rollup_target`
                    app::pick_rollup_target(&a.cfg.fences, pt, pad, drag, |f| {
                        !a.fence_quick_hidden(f) && !a.fence_page_hidden(f) && !a.fence_tab_hidden(f)
                    })
                }
            }
            Err(_) => return,
        };
        apply_rollup_hover(hovered);
    }
}

/// 调试悬停钉住的围栏 id（<0 = 未钉住）。钉住期间真实鼠标不再改变卷帘状态，
/// 便于在无人值守的情况下录屏验证动画。
pub(crate) static ROLLUP_PIN: AtomicIsize = AtomicIsize::new(-1);

/// 把贴顶围栏的卷帘状态切到「鼠标停在 id 上」（0 = 不在任何贴顶围栏上）
pub(crate) unsafe fn apply_rollup_hover(hovered: u32) {
    unsafe {
        let open = ROLLUP_OPEN.swap(hovered, Ordering::Relaxed);
        if open == hovered {
            return;
        }
        let changed = match app::app().try_borrow_mut() {
            Ok(mut a) => a.refresh_rollup(hovered),
            Err(_) => {
                // 重入（跨进程 SetWindowPos/RedrawWindow 会让消息钩子插进来）：
                // 这次先不改状态，下一次 15ms 光标定时器会重新走到这里
                ROLLUP_OPEN.store(open, Ordering::Relaxed);
                return;
            }
        };
        if changed.is_empty() {
            return;
        }
        // 本函数可能运行在低层鼠标钩子回调里：绝不能同步渲染面板。
        // 只更新状态并投递刷新消息，由围栏窗口的主消息循环执行
        // update_icon_clipping + refresh（同一帧把面板像素、几何与裁剪一起提交）。
        // 动画期间由托盘窗口的 16ms 定时器驱动逐帧刷新。
        ensure_rollup_timer();
        for (id, _) in changed {
            post_to_fence(id, WM_APP_REFRESH);
        }
    }
}

/// 每帧推进贴顶围栏卷起/展开动画；动画结束那一刻把整块围栏刷干净。
pub(crate) unsafe fn tick_rollup_anims() {
    unsafe {
        let empty = { app::app().borrow().rollup_anims.is_empty() };
        if empty {
            // 没有动画在跑：停掉 16ms 定时器，空闲时不唤醒 CPU
            kill_rollup_timer();
            return;
        }
        let (ongoing, finished): (Vec<u32>, Vec<u32>) = {
            let a = app::app().borrow();
            let mut ongoing = Vec::new();
            let mut finished = Vec::new();
            for (&id, anim) in &a.rollup_anims {
                if anim.done() {
                    finished.push(id);
                } else {
                    ongoing.push(id);
                }
            }
            (ongoing, finished)
        };
        // 同一帧里：更新图标隐藏矩形 → 围栏窗口自绘每个面板的新一帧（本地出帧，无需等回执）
        update_icon_clipping();
        for id in &ongoing {
            refresh_by_id(*id);
        }
        if finished.is_empty() {
            crate::dock::flush();
            return;
        }
        let all_done = {
            let mut a = app::app().borrow_mut();
            for id in &finished {
                a.rollup_anims.remove(id);
            }
            a.rollup_anims.is_empty()
        };
        // 动画收尾：发布最终帧（整段高度已到位），再把整块围栏并入本轮脏区一次刷干净。
        // 不要在收尾路径里做全量图标同步（跨进程读桌面图标，几十毫秒）：那会把面板卡在
        // 倒数第二帧、残影多留一截再突然跳变——观感就是收尾一顿 + 图标残留。同步交给
        // 1.5s 定时器照常轮询即可。
        update_icon_clipping();
        for &id in &finished {
            refresh_by_id(id);
        }
        // 收尾把围栏整块并进桌面重画：折叠/展开动画结束后，面板窗口已缩到最终高度，
        // 让 Explorer 把图标隐藏区按最终高度完整重判一次（只在动画结束时做一次）
        let cleanup: Vec<RECT> = {
            let a = app::app().borrow();
            finished
                .iter()
                .filter_map(|id| a.fence(*id).map(|f| { let vh = a.visible_h(f); RECT { left: f.x, top: f.y, right: f.x + f.w, bottom: f.y + vh } }))
                .collect()
        };
        if !cleanup.is_empty() {
            let _ = crate::dock::request_redraw(crate::dock::Dirty::Rects(cleanup));
        }
        crate::dock::flush();
        if all_done {
            kill_rollup_timer();
        }
    }
}
