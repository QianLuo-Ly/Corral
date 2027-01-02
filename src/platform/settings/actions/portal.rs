//! 门户与隐私动作：Folder Portal 绑定 / 解绑、速隐排除开关。

use super::*;

/// Folder Portal：弹出文件夹选择对话框并绑定到指定围栏；完成后刷新设置窗口
pub(in crate::platform::settings) fn portal_bind(hwnd: HWND, fence_id: u32) {
    // bind_dialog 内部自行借 App 并弹模态文件夹对话框，调用期间不能持有任何 App 借用
    let bound = crate::platform::bind_dialog(fence_id);
    if bound {
        log_info!("已为围栏 #{fence_id} 绑定 Folder Portal");
    }
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, true);
    }
}

/// Folder Portal：解除指定围栏的文件夹绑定
pub(in crate::platform::settings) fn portal_unbind(hwnd: HWND, fence_id: u32) {
    crate::platform::unbind(fence_id);
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, true);
    }
}

/// 切换某围栏的「从速隐排除」：写 `exclude_quick_hide` 并落盘；
/// 若当前正处于速隐遮盖态（非 Peek 预览），立即走统一入口重算显隐。
pub(in crate::platform::settings) fn toggle_quick_hide_exclude(hwnd: HWND, fence_id: u32) {
    let covering = {
        let mut a = app::app().borrow_mut();
        let Some(f) = a.fence_mut(fence_id) else { return };
        f.exclude_quick_hide = !f.exclude_quick_hide;
        a.save();
        a.quick_hide_covering()
    };
    if covering {
        unsafe { apply_quick_hide_display() };
    }
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, true);
    }
}
