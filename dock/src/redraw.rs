//! 重绘驱动：无效区累积、延迟补画、消息窗口过程。

use crate::*;
use std::sync::atomic::{AtomicU32, Ordering};

// ---------------------------------------------------------------- 重绘 & 消息窗口（DLL 自己的线程）

/// Explorer 早期加载时等待 DefView / ListView 就绪的子类化重试定时器
pub(crate) const INSTALL_RETRY_TIMER_ID: usize = 0x494E;
static INSTALL_RETRY_LEFT: AtomicU32 = AtomicU32::new(600); // 最多重试 60 秒

/// 把「钉住图标」的真实项矩形与平移后的目标矩形都标成无效。
///
/// ListView 只绘制与无效区相交的项：拖动围栏时真实图标位置一直停在拖动起点，画面靠钉子
/// 平移到目标位置。如果只无效化目标区（面板新位置），ListView 认为真实位置的项不在
/// 重绘范围内，直接跳过它 —— 快捷方式整颗消失，直到松手后真实位置被提交才重新出现。
/// 这里在同一进程内用 LVM_GETITEMRECT 拿到项矩形：真实位置让 ListView 把该项纳入绘制，
/// 目标位置让平移后的像素落在本次 WM_PAINT 的裁剪区内。
pub(crate) unsafe fn add_rect_rgn(rgn: HRGN, r: RECT) {
    unsafe {
        if r.right <= r.left || r.bottom <= r.top {
            return;
        }
        let one = CreateRectRgn(r.left, r.top, r.right, r.bottom);
        if !one.0.is_null() {
            let _ = CombineRgn(Some(rgn), Some(rgn), Some(one), RGN_OR);
            let _ = DeleteObject(HGDIOBJ(one.0));
        }
    }
}

/// 把「钉住图标」的真实项矩形与平移后的目标矩形并进更新区 region。
pub(crate) unsafe fn add_pinned_items_to_rgn(lv: HWND, s: &SharedState, rgn: HRGN) {
    unsafe {
        let tmp = CreateRectRgn(0, 0, 0, 0);
        let pc = (s.pin_count as usize).min(MAX_PINS);
        for pin in &s.pins[..pc] {
            let idx = pin[0];
            if idx < 0 {
                continue;
            }
            // LVM_GETITEMRECT：rc.left 作为入参指定矩形类型，0 = LVIR_BOUNDS（图标 + 文字整项）
            let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            let ok = SendMessageW(
                lv,
                LVM_GETITEMRECT,
                Some(WPARAM(idx as usize)),
                Some(LPARAM(&mut rc as *mut RECT as isize)),
            )
            .0 != 0;
            if !ok || rc.right <= rc.left || rc.bottom <= rc.top {
                continue;
            }
            add_rect_rgn_reuse(rgn, tmp, rc);
            let mut pt = POINT::default();
            let got_pos = SendMessageW(
                lv,
                LVM_GETITEMPOSITION,
                Some(WPARAM(idx as usize)),
                Some(LPARAM(&mut pt as *mut POINT as isize)),
            )
            .0 != 0;
            if got_pos {
                let dx = pin[1] - pt.x;
                let dy = pin[2] - pt.y;
                if dx != 0 || dy != 0 {
                    add_rect_rgn_reuse(
                        rgn,
                        tmp,
                        RECT {
                            left: rc.left + dx,
                            top: rc.top + dy,
                            right: rc.right + dx,
                            bottom: rc.bottom + dy,
                        },
                    );
                }
            }
        }
        if !tmp.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(tmp.0));
        }
    }
}



/// 记下「待补画」并在自己的消息窗口上挂 20ms 重试定时器：等 Explorer 重新打开列表重绘后再画
pub(crate) unsafe fn defer_paint() {
    unsafe {
        PAINT_DEFERRED.store(true, Ordering::Release);
        let dock = DOCK_WND.load(Ordering::Acquire);
        if dock != 0 {
            let _ = SetTimer(Some(HWND(dock as *mut c_void)), PAINT_RETRY_TIMER_ID, PAINT_RETRY_MS, None);
        }
    }
}

/// 返回 false = 本次因 Explorer 关闭了列表重绘而推迟（调用方不得回执已画）
pub(crate) unsafe fn redraw_now(lv: HWND, s: &SharedState) -> bool {
    unsafe {
        let count = if s.dirty_full != 0 { 0 } else { (s.dirty_count as usize).min(MAX_DIRTY) };
        if REDRAW_OFF.load(Ordering::Acquire) {
            defer_paint();
            return false;
        }
        if GetTickCount64().saturating_sub(REDRAW_ON_TICK.load(Ordering::Acquire)) < REDRAW_SETTLE_MS {
            defer_paint();
            return false;
        }
        if s.dirty_full != 0 || count == 0 {
            let _ = RedrawWindow(Some(lv), None, None, RDW_INVALIDATE | RDW_UPDATENOW);
            if REDRAW_OFF.load(Ordering::Acquire) {
                defer_paint();
                return false;
            }
            return true;
        }
        // 必须一次性把「脏面板块 + 被钉住项的真实矩形与目标矩形」合成同一个 region，
        // 用单次 InvalidateRgn 提交，再 UpdateWindow：
        // 逐块 RedrawWindow(RDW_INVALIDATE) 会在两次调用之间被 shell UI 线程插入一次
        // WM_PAINT —— 那一帧只擦过面板脏带、没有把钉住项算进更新区，ListView 不会给该项
        // 发 ITEMPREPAINT，图标就会整颗消失一两帧（快速拖动时的闪烁）。
        let rgn = CreateRectRgn(0, 0, 0, 0);
        if rgn.0.is_null() {
            let _ = RedrawWindow(Some(lv), None, None, RDW_INVALIDATE | RDW_UPDATENOW);
            if REDRAW_OFF.load(Ordering::Acquire) {
                defer_paint();
                return false;
            }
            return true;
        }
        let tmp_rgn = CreateRectRgn(0, 0, 0, 0);
        for r in &s.dirty[..count] {
            if r[2] > r[0] && r[3] > r[1] {
                add_rect_rgn_reuse(
                    rgn,
                    tmp_rgn,
                    RECT { left: r[0], top: r[1], right: r[2], bottom: r[3] },
                );
            }
        }
        if !tmp_rgn.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(tmp_rgn.0));
        }
        if s.pin_count > 0 {
            add_pinned_items_to_rgn(lv, s, rgn);
        }
        let _ = InvalidateRgn(lv, Some(rgn), false);
        let _ = DeleteObject(HGDIOBJ(rgn.0));
        let _ = UpdateWindow(lv);
        // 强制 UpdateWindow 期间 Explorer 恰好关掉重绘（或本来就已经关着）：结果不可信，补画
        if REDRAW_OFF.load(Ordering::Acquire) {
            defer_paint();
            return false;
        }
        true
    }
}

/// 共享状态里是否还有没被画掉的脏区
pub(crate) fn has_dirty(s: &SharedState) -> bool {
    s.dirty_full != 0 || s.dirty_count > 0
}

pub(crate) unsafe extern "system" fn msg_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_CORRAL_UNLOAD {
            // 卸载器请求：退出消息循环（dock_thread 随后清理并把自己从 explorer 卸载）
            PostQuitMessage(0);
            return LRESULT(0);
        }
        if msg == WM_TIMER && wparam.0 == INSTALL_RETRY_TIMER_ID {
            if INSTALLED.load(Ordering::Acquire) {
                let _ = KillTimer(Some(hwnd), INSTALL_RETRY_TIMER_ID);
                clear_install_hook();
            } else if INSTALL_RETRY_LEFT.fetch_sub(1, Ordering::AcqRel) > 0 {
                install_on_ui_thread();
            } else {
                let _ = KillTimer(Some(hwnd), INSTALL_RETRY_TIMER_ID);
                clear_install_hook();
            }
            return LRESULT(0);
        }
        if msg == WM_TIMER && wparam.0 == PAINT_RETRY_TIMER_ID {
            // 补画重试：Explorer 尚未恢复重绘、或刚恢复还在自己刷新就等下一拍
            let ready = !REDRAW_OFF.load(Ordering::Acquire)
                && GetTickCount64().saturating_sub(REDRAW_ON_TICK.load(Ordering::Acquire)) >= REDRAW_SETTLE_MS;
            if ready {
                let _ = KillTimer(Some(hwnd), PAINT_RETRY_TIMER_ID);
                if PAINT_DEFERRED.swap(false, Ordering::AcqRel) {
                    let _ = PostMessageW(Some(hwnd), MSG_ID.load(Ordering::Acquire), WPARAM(0), LPARAM(0));
                }
            }
            return LRESULT(0);
        }
        if msg == WM_TIMER && wparam.0 == LABEL_FIX_TIMER_ID {
            let _ = KillTimer(Some(hwnd), LABEL_FIX_TIMER_ID);
            if LABEL_FIX_PENDING.swap(false, Ordering::AcqRel) && shared_fresh() {
                let lv_raw = LV.load(Ordering::Acquire);
                if lv_raw != 0 {
                    let lv = HWND(lv_raw as *mut c_void);
                    // 只补画异常帧里真正有问题的几块（长标签溢出格子的项 / 钉住项），
                    // 走和协议脏区重绘相同的路径：InvalidateRect + UpdateWindow，
                    // ListView 会走常规双缓冲绘制（ITEMPREPAINT），长标签由它自己收成 2 行省略号
                    let rects: Vec<RECT> = match LABEL_FIX_RECTS.lock() {
                        Ok(mut g) => std::mem::take(&mut *g),
                        Err(_) => Vec::new(),
                    };
                    if !rects.is_empty() {
                        for r in &rects {
                            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(lv), Some(r), false);
                        }
                        let _ = UpdateWindow(lv);
                    }
                }
            }
            return LRESULT(0);
        }
        if msg == WM_TIMER && wparam.0 == GHOST_TIMER_ID {
            ghost_timer_tick();
            return LRESULT(0);
        }
        if msg == WM_TIMER && wparam.0 == OWNER_TIMER_ID {
            owner_watch_tick(hwnd);
            return LRESULT(0);
        }
        if msg != 0 && msg == MSG_ID.load(Ordering::Acquire) {
            // 合并积压通知：队列里还有更新的就不重复处理，但必须记下中间有没有「要重绘」的请求
            // （心跳 / 状态通知可能排在重绘请求前面，不能把它们后面的重绘请求一起吞掉）
            let mut force_redraw = wparam.0 == 0;
            let mut m = MSG::default();
            while PeekMessageW(&mut m, Some(hwnd), msg, msg, PM_REMOVE).as_bool() {
                if m.wParam.0 == 0 {
                    force_redraw = true;
                }
            }
            if SHARED.load(Ordering::Acquire) == 0 {
                open_shared();
            }
            touch_msg_tick();
            arm_owner_watch(hwnd);
            if !INSTALLED.load(Ordering::Acquire) {
                install_on_ui_thread();
            }
            // 隐藏箭头开关翻转（开始隐藏 / 恢复显示、退出清理）时整面无效化桌面列表
            {
                let lv_raw = LV.load(Ordering::Acquire);
                if lv_raw != 0 {
                    sync_hide_state(HWND(lv_raw as *mut c_void));
                }
            }
            // wparam = 1 心跳 / 2 仅状态更新：只刷新时间戳，不重绘（重绘由随后带脏区的请求触发）
            if !force_redraw {
                return LRESULT(0);
            }
            let lv_raw = LV.load(Ordering::Acquire);
            if lv_raw == 0 {
                return LRESULT(0);
            }
            let lv = HWND(lv_raw as *mut c_void);
            // 每次通知只画一遍：绘制期间 Corral 又推进了新版本时，新的通知消息已经排在队列里，
            // 由下一次消息处理合并成「直接画最新状态」。原来在这里原地 for 0..3 连续补画，
            // 每补一次都是一次跨线程同步 UpdateWindow，动画（16ms/帧）时会把 explorer 的
            // UI 线程钉在重复绘制旧帧上，鼠标输入和其它窗口跟着发卡。
            let Some(s) = read_shared() else { return LRESULT(0) };
            // 进程内位置驱动：还有没被 DLL 应用的位置帧时，先把 kick 投给 shell UI 线程推进真实图标位置。
            // 驱动模式下图标位置由 Explorer 原生绘制，面板 / 裁剪的脏区与「位置推进到哪一帧」无关，
            // 绝不能在这里 return 把本次重绘连同回执一起丢掉：那样只要主程序按 16ms 连续发帧，
            // dock 线程就会一直在「kick → 收到通知 → 又有待推进帧 → 再 kick」里打转，
            // `redraw_now` 永远轮不到，积压的脏区越滚越大，动画结束才一次性全屏刷新（卡顿 + 闪屏）。
            if INSTALLED.load(Ordering::Acquire) && (drive_pending(&s) || bulk_pending(&s)) {
                let kick = DRIVE_KICK_MSG_ID.load(Ordering::Acquire);
                if kick != 0 {
                    let _ = PostMessageW(Some(lv), kick, WPARAM(0), LPARAM(0));
                }
            }
            let ver = s.version;
            if has_dirty(&s) && !redraw_now(lv, &s) {
                // 推迟的请求不能回执：回执会让 Corral 清掉脏区，等重绘恢复后定时器再补画
                return LRESULT(0);
            }
            if ver != 0 {
                PAINTED_VER.store(ver, Ordering::Release);
                write_painted(ver);
                write_last_clip_tick();
                let Some(s) = read_shared() else { return LRESULT(0) };
                let ack = s.ack_hwnd;
                let id = ACK_MSG_ID.load(Ordering::Acquire);
                if ack != 0 && id != 0 {
                    let _ = PostMessageW(
                        Some(HWND(ack as *mut c_void)),
                        id,
                        WPARAM(ver as usize),
                        LPARAM(0),
                    );
                }
            }
            return LRESULT(0);
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}