//! 进程内批量移动：开机早期主程序拿不到跨进程 Shell 视图（`CoCreateInstance(ShellWindows)`
//! 会被 explorer 启动拖住十几秒），先把「图标要摆到哪」经共享内存交给 explorer 内的本 DLL，
//! 由 shell UI 线程用进程内 `IFolderView2::SelectAndPositionItems` 直接落位。
//!
//! 通道语义（单生产者 / 单消费者，独立于 `version` seqlock）：
//! - 主程序先写 `bulk_items / bulk_count`，再 `bulk_req += 1`；
//! - 本 DLL 在 shell UI 线程读到 `bulk_req != bulk_done` 时应用整批，然后把 `bulk_done`
//!   设成 `bulk_req`（`bulk_failed != 0` 表示本次没做成，主程序退回后台 COM 视图）；
//!   在 `bulk_done == bulk_req` 之前主程序不会改这批数据。

use crate::*;
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{ILFree, SVSI_POSITIONITEM};

/// 共享状态里是否有还没处理的批量移动请求
pub(crate) fn bulk_pending(s: &SharedState) -> bool {
    s.bulk_req != s.bulk_done
}

/// shell UI 线程上执行一批进程内移动（由 subclasses 的 kick 消息触发；绝不在 dock 消息线程直接调 COM）
pub(crate) unsafe fn bulk_tick(lv: HWND) {
    unsafe {
        let p = shared_ptr();
        if p.is_null() {
            return;
        }
        let req = std::ptr::read_volatile(std::ptr::addr_of!((*p).bulk_req));
        let done = std::ptr::read_volatile(std::ptr::addr_of!((*p).bulk_done));
        if req == done {
            return;
        }
        let count = std::ptr::read_volatile(std::ptr::addr_of!((*p).bulk_count)) as usize;
        let n = count.min(corral_dock_protocol::MAX_BULK);
        let mut items: Vec<(i32, i32, i32)> = Vec::with_capacity(n);
        for i in 0..n {
            let a = std::ptr::read_volatile(std::ptr::addr_of!((*p).bulk_items[i]));
            items.push((a[0], a[1], a[2]));
        }
        // 主程序在 bulk_done == req 之前不会改写这批数据；之后才会写下一批
        let finish = |failed: bool| {
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).bulk_failed), failed as u32);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).bulk_done), req);
            notify_dock_redraw();
        };
        let Some(view) = drive_view() else {
            // explorer 还没把桌面视图对象暴露出来：让主程序退回后台 COM 视图（拿到视图后照常提交）
            finish(true);
            return;
        };
        let mut placed: Vec<(i32, *mut ITEMIDLIST, POINT)> = Vec::with_capacity(n);
        let mut needed = 0usize;
        for (idx, x, y) in items {
            if idx < 0 {
                continue;
            }
            needed += 1;
            if let Ok(pidl) = view.Item(idx)
                && !pidl.is_null()
            {
                placed.push((idx, pidl, POINT { x, y }));
            }
        }
        let mut ok = true;
        if !placed.is_empty() {
            let pidls: Vec<*const ITEMIDLIST> = placed.iter().map(|(_, p, _)| *p as *const ITEMIDLIST).collect();
            let pts: Vec<POINT> = placed.iter().map(|(_, _, pt)| *pt).collect();
            let flags = SVSI_POSITIONITEM.0 as u32 | 0x8000_0000; // SVSI_NOSTATECHANGE
            let was_off = REDRAW_OFF.load(Ordering::Acquire);
            let hr = view.SelectAndPositionItems(pidls.len() as u32, pidls.as_ptr(), Some(pts.as_ptr()), flags);
            // 同 drive_tick：SelectAndPositionItems 会把列表切到 WM_SETREDRAW(FALSE)，
            // 调用前本来没关就立刻恢复并整面重画，否则图标停在旧像素上
            if !was_off && REDRAW_OFF.load(Ordering::Acquire) {
                let _ = view.SetRedraw(true);
                REDRAW_ON_TICK.store(0, Ordering::Release);
            }
            if hr.is_err() {
                ok = false;
            }
        }
        if placed.len() < needed {
            // 有项拿不到 pidl（索引过期/桌面项刚增删）：让主程序用后台视图整批重试
            ok = false;
        }
        for (_, pidl, _) in &placed {
            let _ = ILFree(Some(*pidl as *const ITEMIDLIST));
        }
        let _ = lv;
        finish(!ok);
    }
}
