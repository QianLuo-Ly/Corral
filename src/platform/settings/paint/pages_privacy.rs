use super::*;

/// 列表最多显示的行数（4 行 × 40px 间距 + 34px 行高，底部仍留一行提示）
const MAX_ROWS: usize = 4;
const ROWS_Y: i32 = 424;
const ROW_PITCH: i32 = 40;
const ROW_H: i32 = 34;

/// 卡片标题里的排除统计（纯函数，便于单测）
pub(super) fn exclude_summary(total: usize, excluded: usize) -> String {
    format!("从速隐排除的围栏（{excluded}/{total}）")
}

/// 隐私页围栏开关行：(围栏 id, 显示名, 是否从速隐排除)
type PrivacyFence = (u32, String, bool);
/// 隐私页渲染状态：(速隐开关, Peek 开关, 首次提示已读, 图标当前速隐中, 围栏列表)
type PrivacyState = (bool, bool, bool, bool, Vec<PrivacyFence>);

/// 隐私页：双击桌面空白恢复显示 + Peek 浮空 + 首次速隐提示重置 +
/// 逐围栏「从速隐排除」开关列表。
pub(super) fn draw_privacy(st: &mut SettingsState, hdc: HDC) {
    let th = st.theme;
    let (dbl, peek, hint_done, quick_hidden, fences): PrivacyState = match app::app().try_borrow() {
        Ok(a) => (
            a.cfg.settings.dblclick_hide_icons,
            a.cfg.settings.peek_enabled,
            a.cfg.settings.quick_hide_hint_done,
            a.icons_hidden,
            a.cfg
                .fences
                .iter()
                .map(|f| (f.id, fence_label(&f.title), f.exclude_quick_hide))
                .collect(),
        ),
        Err(_) => (true, false, false, false, Vec::new()),
    };
    let excluded_n = fences.iter().filter(|f| f.2).count();
    let (cx, cw) = (260, 688);

    // ================================================================ 速隐开关
    card(st, hdc, cx, 112, cw, 230, "快速隐藏（速隐）");
    // 右上角当前状态小标
    let pill = st.srect(836, 124, 88, 24);
    fill_round(
        hdc,
        pill,
        st.s(12),
        if quick_hidden { th.accent_soft } else { th.row_bg },
        Some(if quick_hidden { th.accent } else { th.row_border }),
    );
    text(
        hdc,
        if quick_hidden { "当前：速隐中" } else { "当前：正常显示" },
        pill,
        st.s(11),
        true,
        if quick_hidden { th.accent_text } else { th.text_muted },
        flags(DT_CENTER, DT_SINGLELINE, DT_VCENTER),
    );
    toggle_row(
        st,
        hdc,
        158,
        "双击桌面空白恢复显示图标与围栏",
        "仅在速隐中生效：双击桌面空白恢复显示，不会触发隐藏；隐藏请在托盘或围栏右键菜单选择「快速隐藏桌面」。",
        dbl,
        Act::Toggle(ToggleId::DblclickHide),
    );
    toggle_row(
        st,
        hdc,
        230,
        "Peek 浮空预览",
        "图标隐藏后，鼠标靠近屏幕边缘或围栏位置时浮出半透明预览，快速查看图标。",
        peek,
        Act::Toggle(ToggleId::PeekEnabled),
    );
    button(
        st,
        hdc,
        284,
        296,
        190,
        32,
        "重新显示首次速隐提示",
        false,
        true,
        Act::Button(ButtonId::ResetQuickHideHint),
    );
    let hint = if hint_done {
        "首次速隐提示已确认；点击左侧按钮后，下次速隐会再次弹出「我的图标哪里去了？」。"
    } else {
        "首次速隐提示尚未确认：下次速隐时会自动弹出「我的图标哪里去了？」提示窗。"
    };
    text(
        hdc,
        hint,
        st.srect(488, 292, 436, 40),
        st.s(11),
        false,
        if hint_done { th.text_muted } else { th.accent_text },
        flags(DT_LEFT, DT_WORDBREAK, DT_END_ELLIPSIS),
    );

    // ================================================================ 从速隐排除
    card(st, hdc, cx, 354, cw, 270, &exclude_summary(fences.len(), excluded_n));
    let desc = if fences.is_empty() {
        "还没有围栏。新建围栏后可在这里勾选是否从速隐中排除。"
    } else {
        "勾选的围栏在速隐时保持显示；点击整行切换，修改立即写盘。"
    };
    text(
        hdc,
        desc,
        st.srect(284, 394, 448, 20),
        st.s(12),
        false,
        th.text_dim,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
    if fences.len() > MAX_ROWS {
        text(
            hdc,
            &format!("共 {} 个，显示前 {MAX_ROWS} 个", fences.len()),
            st.srect(736, 394, 188, 20),
            st.s(11),
            false,
            th.text_muted,
            flags(DT_RIGHT, DT_SINGLELINE, DT_VCENTER),
        );
    }
    if fences.is_empty() {
        text(
            hdc,
            "空桌面也可以先在「页面」页创建桌面页，再回欢迎页新建围栏。",
            st.srect(284, 440, 640, 24),
            st.s(13),
            false,
            th.text_dim,
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
        );
    }
    for (i, (fid, label, excluded)) in fences.iter().take(MAX_ROWS).enumerate() {
        let y = ROWS_Y + i as i32 * ROW_PITCH;
        let r = st.srect(284, y, 640, ROW_H);
        let act = Act::QuickHideExclude(*fid);
        let hov = hovered(st, act);
        let (fill, border) = if *excluded {
            (th.accent_soft, Some(th.accent))
        } else if hov {
            (th.row_hover, Some(th.chip_hover_border))
        } else {
            (th.row_bg, Some(th.row_border))
        };
        fill_round(hdc, r, st.s(8), fill, border);
        checkbox(st, hdc, 298, y + 7, *excluded, act);
        text(
            hdc,
            label,
            RECT { left: r.left + st.s(46), top: r.top, right: r.left + st.s(360), bottom: r.bottom },
            st.s(13),
            true,
            th.text,
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
        );
        let (state, col) = if *excluded {
            ("速隐时保持显示", th.accent_text)
        } else {
            ("随速隐隐藏", th.text_muted)
        };
        text(
            hdc,
            state,
            RECT { left: r.left + st.s(370), top: r.top, right: r.right - st.s(14), bottom: r.bottom },
            st.s(12),
            *excluded,
            col,
            flags(DT_RIGHT, DT_SINGLELINE, DT_VCENTER),
        );
        // 整行可点击（后压入的命中优先，覆盖行内其它区域）
        push_hit(st, r, act);
    }
    if !fences.is_empty() {
        let foot = if excluded_n > 0 {
            format!("提示：{excluded_n} 个围栏已从速隐排除，速隐时它们会保留在桌面上。")
        } else {
            "提示：当前没有围栏被排除，速隐时会隐藏全部围栏与桌面图标。".to_string()
        };
        text(
            hdc,
            &foot,
            st.srect(284, 588, 640, 18),
            st.s(11),
            false,
            th.text_muted,
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclude_summary_reports_counts() {
        assert_eq!(exclude_summary(0, 0), "从速隐排除的围栏（0/0）");
        assert_eq!(exclude_summary(7, 2), "从速隐排除的围栏（2/7）");
    }

    #[test]
    fn privacy_rows_fit_inside_card() {
        let card_bottom = 354 + 270;
        let last_bottom = ROWS_Y + (MAX_ROWS as i32 - 1) * ROW_PITCH + ROW_H;
        assert!(last_bottom <= card_bottom, "最后一行 {last_bottom} 超出卡片底部 {card_bottom}");
    }
}
