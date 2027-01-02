//! 桌面页动作：切换 / 新建 / 删除 / 重命名。

use super::*;

/// 切换到指定页：走平台层完整切页流程（收尾交互、刷新窗口 / 面板 / 裁剪 / 门户），
/// 设置窗口保持打开并把编辑框内容刷新为新当前页的名称。
pub(in crate::platform::settings) fn page_switch(hwnd: HWND, st: &mut SettingsState, id: u32) {
    let ok = unsafe { switch_active_page(id) };
    if ok {
        st.page_edit_for = None;
        st.hover = None;
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, true);
        }
    }
}

/// 新建桌面页并立即切换过去（页数达上限时无操作）
pub(in crate::platform::settings) fn page_add(hwnd: HWND, st: &mut SettingsState) {
    let id = {
        let mut a = app::app().borrow_mut();
        a.add_page()
    };
    if id != 0 {
        unsafe {
            switch_active_page(id);
        }
        st.page_edit_for = None;
        st.hover = None;
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, true);
        }
    }
}

/// 删除当前页（默认页不可删）：该页围栏迁回默认页，并切回默认页刷新桌面
pub(in crate::platform::settings) fn page_delete(hwnd: HWND, st: &mut SettingsState) {
    let active = app::app().try_borrow().ok().map(|a| a.cfg.active_page).unwrap_or(0);
    let deleted = {
        let mut a = app::app().borrow_mut();
        a.delete_page(active)
    };
    if deleted {
        unsafe {
            switch_active_page(0);
        }
        st.page_edit_for = None;
        st.hover = None;
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, true);
        }
    }
}

/// 把编辑框里的名称应用到当前页
pub(in crate::platform::settings) fn page_rename(st: &mut SettingsState) {
    if st.page_edit == 0 {
        return;
    }
    let name = unsafe { read_edit_text(hwnd_from(st.page_edit)) };
    if name.is_empty() {
        return;
    }
    let active = app::app().try_borrow().ok().map(|a| a.cfg.active_page).unwrap_or(0);
    {
        let mut a = app::app().borrow_mut();
        a.rename_page(active, &name);
    }
    st.page_edit_for = Some(active);
}
