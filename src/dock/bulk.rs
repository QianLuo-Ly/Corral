//! 进程内批量移动（主程序侧）：把一批图标目标位置写进共享内存交给 explorer 内的 dock DLL，
//! 由它在 shell UI 线程用进程内 `IFolderView2` 直接落位。
//!
//! 只用于后台 desk-io 的跨进程 Shell 视图尚未就绪的启动早期（开机时 `CoCreateInstance(ShellWindows)`
//! 可能被 explorer 启动拖住十几秒）；视图就绪后 Moves 照常走后台线程。

use super::*;
use corral_dock_protocol::MAX_BULK;

/// 提交一批图标位置（屏幕坐标）。返回 true 表示 DLL 已收到请求；false 表示当前不可用
/// （钩子未就绪 / 上一批还没处理完），调用方应退回后台线程通道。
/// 同一时刻只允许一批在途；调用方负责按 `MAX_BULK` 分批。
pub(crate) fn bulk_submit(moves: &[(i32, i32, i32)]) -> bool {
    if moves.is_empty() {
        return true;
    }
    if moves.len() > MAX_BULK {
        return false;
    }
    let Ok(mut guard) = DOCK.lock() else { return false };
    let Some(d) = guard.as_mut() else { return false };
    if d.shared.is_null() || d.bulk_pending.is_some() {
        return false;
    }
    unsafe {
        if !inject_if_needed(d) {
            return false;
        }
        let Some(w) = dll_window() else { return false };
        let s = d.shared;
        let req = d.bulk_req;
        if std::ptr::read_volatile(std::ptr::addr_of!((*s).bulk_done)) != req {
            return false;
        }
        let (ox, oy) = lv_origin();
        for (i, &(idx, sx, sy)) in moves.iter().enumerate() {
            (*s).bulk_items[i] = [idx, sx - ox, sy - oy];
        }
        std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).bulk_count), moves.len() as u32);
        std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).bulk_failed), 0);
        let next = req.wrapping_add(1);
        std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).bulk_req), next);
        d.bulk_req = next;
        d.bulk_pending = Some(Instant::now());
        let _ = PostMessageW(Some(w), d.msg, WPARAM(2), LPARAM(0));
        true
    }
}

/// 查询在途批量移动是否处理完：None = 仍在处理（或没有在途），Some(ok) = 已结束。
pub(crate) fn bulk_poll() -> Option<bool> {
    let Ok(mut guard) = DOCK.lock() else { return None };
    let d = guard.as_mut()?;
    d.bulk_pending?;
    if d.shared.is_null() {
        d.bulk_pending = None;
        return Some(false);
    }
    unsafe {
        let s = d.shared;
        let done = std::ptr::read_volatile(std::ptr::addr_of!((*s).bulk_done));
        if done != d.bulk_req {
            return None;
        }
        let failed = std::ptr::read_volatile(std::ptr::addr_of!((*s).bulk_failed)) != 0;
        d.bulk_pending = None;
        Some(!failed)
    }
}

/// 在途请求迟迟没被处理（例如 kick 消息发得太早、DLL 还没完成子类化）：补发一次状态通知。
pub(crate) fn bulk_kick() {
    let Ok(mut guard) = DOCK.lock() else { return };
    let Some(d) = guard.as_mut() else { return };
    if d.bulk_pending.is_none() || d.shared.is_null() {
        return;
    }
    unsafe {
        if let Some(w) = dll_window() {
            let _ = PostMessageW(Some(w), d.msg, WPARAM(2), LPARAM(0));
        }
    }
}
