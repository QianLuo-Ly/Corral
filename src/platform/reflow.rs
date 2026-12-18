//! 缩放宽高导致图标换行 / 归位时的补间动画驱动。
//!
//! 与卷帘动画一样挂在托盘窗口的 16ms 定时器上按需启停：只有 `App::reflows` 非空时才跑，
//! 每拍推进插值并把图标当前位置写进 pins，补间全部结束后把 pins 落到最终格子并停表。

use super::*;

static REFLOW_TIMER_ON: AtomicBool = AtomicBool::new(false);

pub(crate) unsafe fn ensure_reflow_timer() {
    if REFLOW_TIMER_ON.load(Ordering::Relaxed) {
        return;
    }
    let tray = TRAY_HWND.load(Ordering::Relaxed);
    if tray == 0 {
        return;
    }
    unsafe {
        if SetTimer(Some(hwnd_from(tray)), TIMER_REFLOW, 16, None) != 0 {
            REFLOW_TIMER_ON.store(true, Ordering::Relaxed);
        }
    }
}

pub(crate) unsafe fn kill_reflow_timer() {
    if !REFLOW_TIMER_ON.swap(false, Ordering::AcqRel) {
        return;
    }
    let tray = TRAY_HWND.load(Ordering::Relaxed);
    if tray != 0 {
        unsafe {
            let _ = KillTimer(Some(hwnd_from(tray)), TIMER_REFLOW);
        }
    }
}

pub(crate) unsafe fn tick_reflow_anims() {
    let more = match app::app().try_borrow_mut() {
        Ok(mut a) => a.tick_reflows(),
        Err(_) => {
            // 主线程正持有借用（例如重入的消息泵）：下一拍再推进，别把定时器停掉
            unsafe { ensure_reflow_timer() };
            return;
        }
    };
    if !more {
        // 拖放滑动结束：归属裁剪 / keep 集合可能变化（拖出的图标不再需要保留在面板之上），
        // 收尾重算一次视觉裁剪并补发它带来的脏区
        unsafe { update_icon_clipping() };
    }
    // pins 变动已被 dock::set_pins 记进待画脏区，这里统一提交给 explorer 里的钩子
    crate::dock::flush();
    if !more {
        unsafe { kill_reflow_timer() };
    }
}
