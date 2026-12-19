//! 隐藏桌面快捷方式箭头（对标 Fences 7 的 `HideShortcutOverlays`）。
//!
//! Windows 11 的桌面 `SysListView32` 是 `LVS_OWNERDATA` 虚拟列表：Explorer 绘制每一项、
//! 以及外部用 `LVM_GETITEMSTATE` 查询项状态时，ListView 都会向父窗口 DefView 发
//! `LVN_GETDISPINFOW`，由 Shell 填回该项的图标 / 文字 / 状态。快捷方式左下角的小箭头
//! 就来自这里的 overlay 索引位（`state` 的 `LVIS_OVERLAYMASK = 0xF00`，值为
//! `SHGetIconOverlayIndexW(NULL, IDO_SHGIOI_LINK)` 返回的索引，本机 Win11 上是 2）。
//! 图标位图本身不带箭头，所以只要在通知返回给 ListView 之前把这 4 位清零，
//! Explorer 就不会画箭头；图标本体、标签、选择高亮、命中测试仍全部原生绘制。
//!
//! 这正是 Fences 的做法（它的 DesktopDock 在 DefView 钩子里把 `NMLVDISPINFOW.item.state`
//! 的 `0xF00` 位清掉）。我们已经在 `defview_subclass` 里子类化了 DefView，直接照做：
//! 先让 Explorer 自己的 DefView 处理完通知，再过滤返回数据。
//! 不改任何项的真实状态：关闭开关、Corral 退出或被强杀（心跳过期）后过滤自动失效。
//!
//! 注意：虚拟列表会把「已经拿到的项数据」缓存在内部，只重绘不会重新向 DefView 要状态。
//! 所以开关状态一变化（开始隐藏 / 恢复显示）必须整面无效化桌面列表，强制所有项重新
//! 发 `LVN_GETDISPINFO` —— 见 `sync_hide_state`。

use crate::*;
use windows::Win32::Graphics::Gdi::{RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE};
use windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS;
use windows::Win32::UI::Shell::SHGetIconOverlayIndexW;

/// `IDO_SHGIOI_LINK`：快捷方式箭头 overlay 的伪图标索引
const IDO_SHGIOI_LINK: i32 = 0x0FFF_FFFE;
/// `LVN_GETDISPINFOW = LVN_FIRST - 77`（`LVN_FIRST = -100`）；NMHDR.code 在 windows crate 里是 u32
pub(crate) const LVN_GETDISPINFOW_CODE: u32 = (-177i32) as u32;

/// 箭头 overlay 位（已左移 8 位）；0 = 取不到，不隐藏
static LINK_BITS: AtomicU32 = AtomicU32::new(0);
static PROBED: AtomicBool = AtomicBool::new(false);
/// 上一次看到的隐藏生效状态：变化时整面无效化桌面列表让图标重新查询状态
static LAST_ACTIVE: AtomicBool = AtomicBool::new(false);

/// 快捷方式箭头 overlay 位（只在第一次调用时向 Shell 查询，缓存）
unsafe fn link_bits() -> u32 {
    unsafe {
        if !PROBED.swap(true, Ordering::AcqRel) {
            let r = SHGetIconOverlayIndexW(None, IDO_SHGIOI_LINK);
            // overlay 索引只有 4 位（1..=15 有效）
            let bits = if (1..=15).contains(&r) { (r as u32) << 8 } else { 0 };
            LINK_BITS.store(bits, Ordering::Release);
        }
        LINK_BITS.load(Ordering::Acquire)
    }
}

/// 当前是否应隐藏快捷方式箭头：共享内存要求隐藏且 Corral 仍在工作（心跳新鲜）
pub(crate) unsafe fn hide_arrows_active() -> bool {
    unsafe {
        let p = shared_ptr();
        !p.is_null()
            && shared_fresh()
            && std::ptr::read_volatile(std::ptr::addr_of!((*p).hide_arrows)) != 0
    }
}

/// 隐藏状态翻转时整面无效化桌面列表（非阻塞）：虚拟列表缓存的 overlay 索引只有重新
/// 向 DefView 发通知才会刷新，单靠 `InvalidateRect` 重绘旧的缓存不会改变箭头。
/// 在 DLL 的消息线程（msg_proc）里调用，不阻塞等重绘。
pub(crate) unsafe fn sync_hide_state(lv: HWND) {
    unsafe {
        let active = hide_arrows_active() && link_bits() != 0;
        if LAST_ACTIVE.swap(active, Ordering::AcqRel) != active {
            let _ = RedrawWindow(Some(lv), None, None, RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN);
        }
    }
}

/// 过滤父窗口收到的 `LVN_GETDISPINFOW`：把快捷方式箭头的 overlay 位从返回状态里清掉。
/// 必须在 Explorer 自己的 DefView 处理完通知之后调用（此时 Shell 已经填好数据）。
/// 只在 shell UI 线程（DefView 子类过程）调用。
pub(crate) unsafe fn filter_dispinfo(lparam: LPARAM) {
    unsafe {
        let link = link_bits();
        if link == 0 || !hide_arrows_active() {
            return;
        }
        let di = &mut *(lparam.0 as *mut windows::Win32::UI::Controls::NMLVDISPINFOW);
        // 只处理请求了状态位的通知（绘制图标时 Shell 据此给出 overlay 索引）
        if di.item.stateMask.0 & 0xF00 == 0 {
            return;
        }
        let state = di.item.state.0;
        if state & 0xF00 == link {
            di.item.state = LIST_VIEW_ITEM_STATE_FLAGS(state & !0xF00);
        }
    }
}
