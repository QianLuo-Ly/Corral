//! 进程内图标位置驱动：把图标位置的权威从主进程搬进 explorer 内的 dock DLL。
//!
//! 旧路径有两份位置真相：Explorer 持有的真实位置，以及主程序用 `pins` 骗出来的绘制位置；
//! 两者不同步时 Explorer 的原生移动补间会先把目标区擦空，只能靠截像素（GHOSTS）+ 分层浮窗
//! + WM_PAINT 补画去填洞 —— 这就是「放进/移出一卡一卡、闪一下」的结构性来源。
//!
//! 驱动模式下（`SharedState.drive_mode == 1`）：
//! - 主程序把动画逐帧的目标位置写进共享内存，不再发 pins；
//! - 本 DLL 在 shell UI 线程的 16ms 定时器里，用进程内 `IFolderView2::SelectAndPositionItems`
//!   逐帧把真实图标位置推进到目标。每帧位移很小，Explorer 原生补间的起点与终点几乎重合，
//!   不再触发「先擦空、再出现」的长距离补间，也无需拦截任何系统消息；
//! - 图标始终只有一份位置，绘制回归「面板 + 裁剪」，整套截像素/浮窗/补画补丁退役。
//!
//! 任一环节不生效（拿不到进程内视图 / 位置读回持续偏离目标）时置 `drive_failed`，
//! 主程序立即切回 `drive_mode = 0` 的旧路径，不会把桌面图标留在错误位置。

use crate::*;
use std::cell::RefCell;
use windows::Win32::Foundation::POINT;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, IServiceProvider};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    IFolderView2, ILFree, IShellBrowser, IShellWindows, SID_STopLevelBrowser,
    SWC_DESKTOP, SWFO_NEEDDISPATCH, ShellWindows, SVSI_POSITIONITEM,
};
use windows::core::{IUnknown, Interface};

/// 连续多少帧写入后读回仍明显偏离目标，判定进程内驱动不可用并回退
const DRIVE_FAIL_STREAK: u32 = 20;
const DRIVE_TOLERANCE: i32 = 48;
/// 批量移动 / 逐帧驱动共用的 `SelectAndPositionItems` 标志：移动位置但不改选中态
pub(crate) const SVSI_NOSTATECHANGE: u32 = 0x8000_0000;

thread_local! {
    /// 进程内桌面 Shell 视图（只在 shell UI 线程用，不是 Send，必须 thread_local）
    static DRIVE_VIEW: RefCell<Option<IFolderView2>> = const { RefCell::new(None) };
}

static DRIVE_FAILS: AtomicU32 = AtomicU32::new(0);

/// 快路径：当前是否处于进程内位置驱动模式（只做两次 volatile 读）
pub(crate) unsafe fn drive_active() -> bool {
    unsafe {
        let p = shared_ptr();
        !p.is_null() && std::ptr::read_volatile(std::ptr::addr_of!((*p).drive_mode)) == 1
    }
}

/// 共享状态里是否还有未被 DLL 消费的位置帧（且驱动仍处于启用状态）
pub(crate) fn drive_pending(s: &SharedState) -> bool {
    s.drive_mode == 1 && s.drive_failed == 0 && s.drive_seq != s.drive_done_seq
}

/// 一帧位置推进完成后叫醒 dock 消息线程继续之前被推迟的重绘
pub(crate) unsafe fn notify_dock_redraw() {
    unsafe {
        let dw = DOCK_WND.load(Ordering::Acquire);
        let mid = MSG_ID.load(Ordering::Acquire);
        if dw != 0 && mid != 0 {
            let _ = PostMessageW(Some(HWND(dw as *mut c_void)), mid, WPARAM(0), LPARAM(0));
        }
    }
}

/// 进程内获取桌面 `IFolderView2`；成功后缓存在线程局部变量里，后续帧零 COM 创建开销。
pub(crate) unsafe fn drive_view() -> Option<IFolderView2> {
    unsafe {
        DRIVE_VIEW.with(|cell| {
            if let Some(v) = cell.borrow().as_ref() {
                return Some(v.clone());
            }
            let windows: IShellWindows =
                CoCreateInstance(&ShellWindows, None::<&IUnknown>, CLSCTX_ALL).ok()?;
            let empty: VARIANT = std::mem::zeroed();
            let mut hwnd = 0i32;
            let disp = windows
                .FindWindowSW(&empty, &empty, SWC_DESKTOP, &mut hwnd, SWFO_NEEDDISPATCH)
                .ok()?;
            let provider: IServiceProvider = disp.cast().ok()?;
            let browser: IShellBrowser = provider.QueryService(&SID_STopLevelBrowser).ok()?;
            let view = browser.QueryActiveShellView().ok()?;
            let folder: IFolderView2 = view.cast().ok()?;
            *cell.borrow_mut() = Some(folder.clone());
            Some(folder)
        })
    }
}

unsafe fn mark_failed(p: *mut SharedState) {
    unsafe {
        DRIVE_FAILS.store(0, Ordering::Relaxed);
        // 丢掉可能已失效的进程内视图缓存，主程序冷却重试时重新获取
        DRIVE_VIEW.with(|c| *c.borrow_mut() = None);
        std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).drive_failed), 1);
    }
}

/// shell UI 线程的一帧位置推进：仅在 `drive_seq` 变化时做实际 COM 调用。
pub(crate) unsafe fn drive_tick(lv: HWND) {
    unsafe {
        let p = shared_ptr();
        if p.is_null() {
            return;
        }
        let mode = std::ptr::read_volatile(std::ptr::addr_of!((*p).drive_mode));
        if mode == 0 {
            DRIVE_FAILS.store(0, Ordering::Relaxed);
            DRIVE_VIEW.with(|c| *c.borrow_mut() = None);
            return;
        }
        let seq = std::ptr::read_volatile(std::ptr::addr_of!((*p).drive_seq));
        let done = std::ptr::read_volatile(std::ptr::addr_of!((*p).drive_done_seq));
        if seq == done {
            return;
        }
        let count = std::ptr::read_volatile(std::ptr::addr_of!((*p).drive_count));
        if count == 0 {
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).drive_done_seq), seq);
            notify_dock_redraw();
            return;
        }
        let Some(view) = drive_view() else {
            mark_failed(p);
            notify_dock_redraw();
            return;
        };
        let Some(s) = read_shared() else { return };
        if s.drive_seq != seq || s.drive_mode == 0 {
            // 主程序在本次 kick 处理前又推进了新帧 / 退出了驱动：让 dock 线程按最新状态重新判断
            notify_dock_redraw();
            return;
        }
        let n = (s.drive_count as usize).min(MAX_PINS);
        let mut placed: Vec<(i32, *mut ITEMIDLIST, POINT)> = Vec::with_capacity(n);
        let mut needed = 0usize;
        for &[idx, x, y] in s.drive_items.iter().take(n) {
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
        if !placed.is_empty() {
            let pidls: Vec<*const ITEMIDLIST> = placed.iter().map(|(_, p, _)| *p as *const ITEMIDLIST).collect();
            let pts: Vec<POINT> = placed.iter().map(|(_, _, pt)| *pt).collect();
            let flags = SVSI_POSITIONITEM.0 as u32 | SVSI_NOSTATECHANGE;
            let was_off = REDRAW_OFF.load(Ordering::Acquire);
            let hr = view.SelectAndPositionItems(pidls.len() as u32, pidls.as_ptr(), Some(pts.as_ptr()), flags);
            // Explorer 的 SelectAndPositionItems 会把列表切到 WM_SETREDRAW(FALSE)，正常要等整批
            // 移动结束才恢复；逐帧驱动每帧都是一次完整位置提交，必须立刻恢复重绘并重画，否则
            // 连续拖动期间列表一直不画、图标整段冻在原位。恢复后也不走 150ms 稳定等待（那是给
            // Explorer 自身批量更新收尾用的），本帧马上允许重绘。若调用前列表本来就被 Explorer
            // 关着重绘（外部原子更新窗口），不动它，等 Explorer 自己恢复。
            if !was_off && REDRAW_OFF.load(Ordering::Acquire) {
                let _ = view.SetRedraw(true);
                REDRAW_ON_TICK.store(0, Ordering::Release);
            }
            if hr.is_err() {
                mark_failed(p);
            } else {
                // 进程内同步写入后立刻读回：偏差过大说明 Shell 覆盖/忽略了本次位置，
                // 连续多帧如此就自动回退旧路径，避免图标停在错误位置。
                let mut checked = 0usize;
                let mut mismatch = false;
                for &(idx, _, pt) in placed.iter().take(4) {
                    let mut actual = POINT::default();
                    let ok = SendMessageW(
                        lv,
                        LVM_GETITEMPOSITION,
                        Some(WPARAM(idx as usize)),
                        Some(LPARAM(&mut actual as *mut POINT as isize)),
                    )
                    .0 != 0;
                    checked += 1;
                    if !ok
                        || (actual.x - pt.x).abs() > DRIVE_TOLERANCE
                        || (actual.y - pt.y).abs() > DRIVE_TOLERANCE
                    {
                        mismatch = true;
                        break;
                    }
                }
                if checked > 0 && mismatch {
                    if DRIVE_FAILS.fetch_add(1, Ordering::AcqRel) + 1 >= DRIVE_FAIL_STREAK {
                        mark_failed(p);
                    }
                } else {
                    DRIVE_FAILS.store(0, Ordering::Relaxed);
                }
            }
        }
        for (_, pidl, _) in &placed {
            ILFree(Some(*pidl as *const ITEMIDLIST));
        }
        if placed.len() < needed {
            // 有图标拿不到 pidl（索引过期 / 桌面项刚增删）：这一帧没有完整落地，
            // 绝不能记成已消费——否则主程序会认为图标已到目标格而跳过真实位置提交，
            // 错位的图标随后会被 keep 校验判成 displaced 整项隐藏（闪没）。保持待消费状态，
            // 由主程序收尾超时走 `submit_moves` 兜底，或下一帧新 seq 重试。
            return;
        }
        std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).drive_done_seq), seq);
        // 真实图标位置已推进到这一帧：叫醒 dock 消息线程执行之前被推迟的那次重绘
        notify_dock_redraw();
    }
}
