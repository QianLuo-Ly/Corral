//! 桌面 ListView 的裁剪 region（绘制钩子不可用时的降级通道）。
//!
//! 正常路径下图标裁剪由 explorer 里的绘制钩子按共享内存的隐藏矩形完成，不碰 `SetWindowRgn`；
//! 只有钩子还没就绪 / 注入失败时，才需要跨进程给桌面 ListView 设 region。跨进程
//! `SetWindowRgn` 在 explorer 开机或重启忙于自己的初始化时会阻塞调用线程数秒，所以这里把它
//! 放进独立的单线程按 FIFO 顺序执行：主线程只投递、绝不等待（启动路径不再被 explorer 拖住）。
//!
//! 退出路径是例外：进程即将消失，后台队列可能来不及执行，`cancel_and_clear` 会作废排队中的
//! 任务、等当前这一次写入结束，再同步清一次 region，保证桌面图标不被残留裁剪永久挖掉。

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    CombineRgn, CreateRectRgn, DeleteObject, HGDIOBJ, HRGN, RGN_DIFF, SetWindowRgn,
};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

type HiddenRect = (i32, i32, i32, i32);

enum ClipCmd {
    Clear { lv: isize },
    Apply { lv: isize, origin: (i32, i32), hidden: Vec<HiddenRect> },
}

struct ClipJob {
    generation: u64,
    cmd: ClipCmd,
}

/// 任务代次：每次作废（退出 / 钩子接管后不再需要 region）自增，后台线程跳过旧代次的任务
static GENERATION: AtomicU64 = AtomicU64::new(1);
/// 串行化 region 写入（后台线程与退出同步清理互斥）
static APPLY_LOCK: Mutex<()> = Mutex::new(());
static TX: OnceLock<Sender<ClipJob>> = OnceLock::new();

fn sender() -> &'static Sender<ClipJob> {
    TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<ClipJob>();
        let _ = std::thread::Builder::new()
            .name("corral-clip-region".into())
            .spawn(move || {
                for job in rx {
                    if job.generation != GENERATION.load(Ordering::Acquire) {
                        continue;
                    }
                    let _guard = APPLY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                    // 拿到锁后再验一次：等锁期间可能已被作废（退出路径正等着做同步清理）
                    if job.generation != GENERATION.load(Ordering::Acquire) {
                        continue;
                    }
                    unsafe {
                        match job.cmd {
                            ClipCmd::Clear { lv } => clear_region_now(HWND(lv as *mut c_void)),
                            ClipCmd::Apply { lv, origin, hidden } => {
                                apply_region_now(HWND(lv as *mut c_void), origin, &hidden)
                            }
                        }
                    }
                }
            });
        tx
    })
}

/// 同步把 `hidden`（屏幕坐标下需要挖掉的矩形）写进 ListView 的裁剪 region；空 = 清除。
///
/// region 用窗口客户区坐标，因此内部统一减去 `origin`。成功后系统接管 region 句柄所有权，
/// 失败则自行销毁。
pub(crate) unsafe fn apply_region_now(lv: HWND, origin: (i32, i32), hidden: &[HiddenRect]) {
    unsafe {
        if hidden.is_empty() {
            let _ = SetWindowRgn(lv, None, true);
            return;
        }
        let mut rc = RECT::default();
        if GetClientRect(lv, &mut rc).is_err() {
            return;
        }
        let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
        let base = CreateRectRgn(0, 0, w, h);
        if base.0.is_null() {
            return;
        }
        for &(x, y, rw, rh) in hidden {
            let l = x - origin.0;
            let t = y - origin.1;
            let r = l + rw;
            let b = t + rh;
            if r <= 0 || b <= 0 || l >= w || t >= h || r <= l || b <= t {
                continue;
            }
            let hole = CreateRectRgn(l.max(0), t.max(0), r.min(w), b.min(h));
            if !hole.0.is_null() {
                let _ = CombineRgn(
                    Some(HRGN(base.0)),
                    Some(HRGN(base.0)),
                    Some(HRGN(hole.0)),
                    RGN_DIFF,
                );
                let _ = DeleteObject(HGDIOBJ(hole.0));
            }
        }
        let ret = SetWindowRgn(lv, Some(HRGN(base.0)), true);
        if ret == 0 {
            let _ = DeleteObject(HGDIOBJ(base.0));
        }
    }
}

/// 同步清除裁剪 region
pub(crate) unsafe fn clear_region_now(lv: HWND) {
    unsafe {
        let _ = SetWindowRgn(lv, None, true);
    }
}

/// 异步排队设置裁剪 region（主线程只投递；空 = 清除）
pub(crate) fn apply_async(lv: isize, origin: (i32, i32), hidden: &[HiddenRect]) {
    if lv == 0 {
        return;
    }
    let cmd = if hidden.is_empty() {
        ClipCmd::Clear { lv }
    } else {
        ClipCmd::Apply { lv, origin, hidden: hidden.to_vec() }
    };
    let _ = sender().send(ClipJob { generation: GENERATION.load(Ordering::Acquire), cmd });
}

/// 异步排队清除裁剪 region
pub(crate) fn clear_async(lv: isize) {
    apply_async(lv, (0, 0), &[]);
}

/// 作废排队中的裁剪任务，等当前写入结束，再同步清掉 region（仅退出路径使用）
pub(crate) fn cancel_and_clear(lv: isize) {
    GENERATION.fetch_add(1, Ordering::AcqRel);
    let _guard = APPLY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if lv != 0 {
        unsafe { clear_region_now(HWND(lv as *mut c_void)) };
    }
}
