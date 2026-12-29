use super::*;

pub(super) fn draw_behavior(st: &mut SettingsState, hdc: HDC) {
    let th = st.theme;
    let (snap, restore, mode) = match app::app().try_borrow() {
        Ok(a) => (
            a.cfg.settings.snap_enabled,
            a.cfg.restore_on_exit,
            a.cfg.settings.theme,
        ),
        Err(_) => (true, false, crate::config::ThemeMode::Dark),
    };
    let autostart = autostart_enabled();

    card(st, hdc, 260, 112, 688, 120, "界面主题");
    let mut tx = 284;
    for m in crate::config::ThemeMode::ALL {
        let w = 96;
        chip(st, hdc, tx, 160, w, 32, m.label(), mode == m, Act::Theme(m));
        tx += w + 8;
    }
    let desc = match mode {
        crate::config::ThemeMode::Light => "浅色界面：设置窗口使用亮色配色，适合白天或浅色壁纸。",
        crate::config::ThemeMode::Dark => "深色界面：设置窗口使用暗色配色，与深色桌面更协调。",
        crate::config::ThemeMode::System => {
            if th.dark {
                "跟随系统：当前 Windows 为深色模式，窗口自动使用深色配色。"
            } else {
                "跟随系统：当前 Windows 为浅色模式，窗口自动使用浅色配色。"
            }
        }
    };
    text(
        hdc,
        desc,
        st.srect(284, 202, 640, 20),
        st.s(12),
        false,
        th.text_muted,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );

    card(st, hdc, 260, 248, 688, 250, "桌面交互与启动");
    toggle_row(
        st,
        hdc,
        294,
        "启用摆放吸附",
        "移动 / 缩放时吸附到其他围栏对齐线与图标网格；按住 Alt / Shift 可临时关闭。",
        snap,
        Act::Toggle(ToggleId::SnapEnabled),
    );
    toggle_row(
        st,
        hdc,
        360,
        "退出时还原桌面图标位置",
        "退出 Corral 时把图标放回首次接管前的位置（默认关闭，退出时按当前排序自动整理图标）。",
        restore,
        Act::Toggle(ToggleId::RestoreOnExit),
    );
    toggle_row(
        st,
        hdc,
        426,
        "开机自动启动",
        "登录 Windows 时随 Explorer 立即启动 Corral 并恢复围栏（Explorer 启动加载项，与桌面同帧生效；首次开关需管理员授权，未授权时回退登录时计划任务）。",
        autostart,
        Act::Toggle(ToggleId::Autostart),
    );

    card(st, hdc, 260, 512, 688, 128, "配置文件");
    let path = app::app()
        .try_borrow()
        .map(|a| a.path.display().to_string())
        .unwrap_or_default();
    text(
        hdc,
        &path,
        st.srect(284, 556, 640, 24),
        st.s(12),
        false,
        th.text_dim,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
    button(st, hdc, 284, 590, 132, 34, "打开配置目录", false, true, Act::Button(ButtonId::OpenConfigDir));
    text(
        hdc,
        "所有开关与规则修改后立即保存到这个文件并作用到桌面围栏。",
        st.srect(432, 590, 480, 34),
        st.s(12),
        false,
        th.text_muted,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
}
