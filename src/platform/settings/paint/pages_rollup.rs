use super::*;

pub(super) fn draw_rollup(st: &mut SettingsState, hdc: HDC) {
    let th = st.theme;
    let (enabled, pad, nf, nc) = match app::app().try_borrow() {
        Ok(a) => (
            a.cfg.settings.rollup_enabled,
            a.cfg.settings.rollup_hover_pad.clamp(0, 40),
            a.cfg.fences.iter().filter(|f| f.is_edge_top()).count(),
            a.cfg.fences.iter().filter(|f| f.is_edge_top() && f.collapsed).count(),
        ),
        Err(_) => (true, 10, 0, 0),
    };
    let (cx, cw) = (260, 688);
    card(st, hdc, cx, 112, cw, 284, "卷折设置");

    text(
        hdc,
        "启用贴顶自动卷折",
        st.srect(284, 158, 420, 24),
        st.s(14),
        true,
        th.text,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    text(
        hdc,
        "围栏拖到屏幕顶部时只保留标题栏（贴顶标题栏显示在底部），鼠标移上去展开、移开收起。",
        st.srect(284, 182, 560, 22),
        st.s(12),
        false,
        th.text_dim,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
    toggle(st, hdc, 886, 164, enabled, Act::Toggle(ToggleId::RollupEnabled));

    fill_rect(hdc, st.srect(284, 222, 640, 1), th.sep_line);

    text(
        hdc,
        "悬停感应范围",
        st.srect(284, 242, 300, 24),
        st.s(14),
        true,
        if enabled { th.text } else { th.text_muted },
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    let pv = format!("{pad} px");
    text(
        hdc,
        &pv,
        st.srect(760, 240, 60, 26),
        st.s(15),
        true,
        if enabled { th.accent } else { th.text_muted },
        flags(DT_RIGHT, DT_SINGLELINE, DT_VCENTER),
    );
    text(
        hdc,
        "鼠标距离贴顶围栏多少像素以内视为悬停（0–40 px）。数值越大越容易触发展开。",
        st.srect(284, 266, 640, 22),
        st.s(12),
        false,
        th.text_dim,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    let t = pad as f32 / 40.0;
    st.pad_track = slider(st, hdc, 292, 312, 512, t, Act::Slider(SliderKind::HoverPad));
    text(
        hdc,
        "0 px",
        st.srect(284, 332, 50, 18),
        st.s(11),
        false,
        th.text_muted,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    text(
        hdc,
        "40 px",
        st.srect(790, 332, 50, 18),
        st.s(11),
        false,
        th.text_muted,
        flags(DT_RIGHT, DT_SINGLELINE, DT_VCENTER),
    );
    let hint = if enabled {
        "关闭后所有围栏保持完整展开，不再自动收起。"
    } else {
        "自动卷折已关闭，贴顶围栏当前全部展开。"
    };
    text(
        hdc,
        hint,
        st.srect(284, 360, 640, 20),
        st.s(12),
        false,
        th.text_muted,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );

    card(st, hdc, cx, 418, cw, 112, "当前状态");
    let line = if nf == 0 {
        "还没有贴顶围栏。把围栏拖到屏幕顶端即可自动吸附为贴顶围栏。".to_string()
    } else {
        format!("当前有 {nf} 个贴顶围栏，其中 {nc} 个处于卷起状态。")
    };
    text(
        hdc,
        &line,
        st.srect(284, 462, 620, 24),
        st.s(14),
        false,
        th.text_soft,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    text(
        hdc,
        "提示：卷折动画约 0.2 秒，图标位置始终固定，只裁剪可见区域。",
        st.srect(284, 488, 620, 20),
        st.s(12),
        false,
        th.text_muted,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
}
