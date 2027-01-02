//! 行为开关：卷折 / 吸附 / 双击隐藏 / Peek / 自启动 / 退出还原 / 图标着色 / 变色龙 / Mica / 快捷方式箭头。

use super::*;

pub(in crate::platform::settings) fn toggle_setting(_hwnd: HWND, st: &mut SettingsState, id: ToggleId) {
    let _ = st;
    match id {
        ToggleId::RollupEnabled => {
            let now = {
                let mut a = app::app().borrow_mut();
                a.cfg.settings.rollup_enabled = !a.cfg.settings.rollup_enabled;
                a.save();
                a.cfg.settings.rollup_enabled
            };
            let changed = {
                let mut a = app::app().borrow_mut();
                let hovered = if now { ROLLUP_OPEN.load(Ordering::Relaxed) } else { 0 };
                a.refresh_rollup(hovered)
            };
            unsafe { update_icon_clipping() };
            if !changed.is_empty() {
                unsafe { ensure_rollup_timer() };
            }
            for (fid, _) in &changed {
                unsafe { refresh_by_id(*fid) };
            }
            crate::dock::flush();
        }
        ToggleId::SnapEnabled => {
            let mut a = app::app().borrow_mut();
            a.cfg.settings.snap_enabled = !a.cfg.settings.snap_enabled;
            a.save();
        }
        ToggleId::DblclickHide => {
            let mut a = app::app().borrow_mut();
            a.cfg.settings.dblclick_hide_icons = !a.cfg.settings.dblclick_hide_icons;
            a.save();
        }
        ToggleId::PeekEnabled => {
            let now = {
                let mut a = app::app().borrow_mut();
                a.cfg.settings.peek_enabled = !a.cfg.settings.peek_enabled;
                a.save();
                a.cfg.settings.peek_enabled
            };
            // 关闭 Peek 时立即收起正在显示的浮空预览（不等下一次鼠标移动自愈）
            if !now {
                unsafe { crate::platform::peek::set_peek_showing(false) };
            }
        }
        ToggleId::Autostart => {
            // 开机自启写当前用户的登录时计划任务（与托盘菜单同一套 API）
            let want = !autostart_enabled();
            match set_autostart(want) {
                Ok(()) => log_info!("开机自启动已{}", if want { "开启" } else { "关闭" }),
                Err(e) => log_error!("设置开机自启动失败: {e}"),
            }
        }
        ToggleId::RestoreOnExit => {
            let mut a = app::app().borrow_mut();
            a.cfg.restore_on_exit = !a.cfg.restore_on_exit;
            a.save();
        }
        ToggleId::IconTinting => {
            {
                let mut a = app::app().borrow_mut();
                a.cfg.settings.icon_tinting = !a.cfg.settings.icon_tinting;
                a.save();
            }
            // 着色底板画在面板主体里：立即刷新所有围栏让新缓存键生效
            refresh_all();
        }
        ToggleId::Chameleon => {
            {
                let mut a = app::app().borrow_mut();
                a.cfg.settings.chameleon = !a.cfg.settings.chameleon;
                a.save();
            }
            refresh_all();
        }
        ToggleId::Mica => {
            {
                let mut a = app::app().borrow_mut();
                a.cfg.settings.mica = !a.cfg.settings.mica;
                a.save();
            }
            refresh_all();
        }
        ToggleId::HideShortcutArrows => {
            let now = {
                let mut a = app::app().borrow_mut();
                a.cfg.settings.hide_shortcut_arrows = !a.cfg.settings.hide_shortcut_arrows;
                a.save();
                a.cfg.settings.hide_shortcut_arrows
            };
            // 钩子立刻按新开关过滤 / 放行图标通知里的箭头 overlay 位，再整面重画一遍让图标更新
            crate::dock::set_hide_arrows(now);
            let _ = crate::dock::request_redraw(crate::dock::Dirty::Full);
        }
    }
}
