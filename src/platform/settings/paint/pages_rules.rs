use super::*;

/// 规则页围栏下拉项：(围栏 id, 显示名, 色板底色)
type FenceRow = (u32, String, [u8; 3]);
/// 规则列表行：(围栏 id, 匹配模式)
type RuleRow = (u32, String);

pub(super) fn draw_rules(st: &mut SettingsState, hdc: HDC) {
    let th = st.theme;
    let (fences, rules): (Vec<FenceRow>, Vec<RuleRow>) = match app::app().try_borrow() {
        Ok(a) => (
            a.cfg
                .fences
                .iter()
                .map(|f| (f.id, fence_label(&f.title), f.palette().1))
                .collect(),
            a.cfg.rules.iter().map(|r| (r.fence_id, r.pattern.clone())).collect(),
        ),
        Err(_) => (Vec::new(), Vec::new()),
    };
    let (cx, cw) = (260, 688);
    card(st, hdc, cx, 112, cw, 150, "添加规则");
    if fences.is_empty() {
        text(
            hdc,
            "还没有围栏。请先在桌面空白处按住右键拖框创建一个围栏，再回来添加规则。",
            st.srect(284, 176, 620, 26),
            st.s(13),
            false,
            th.text_dim,
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
        );
    } else {
        // 选择目标围栏
        let mut x = 284;
        let label = "归入";
        let lw = text_w(hdc, label, st.s(13), false) / st.scale.max(0.01) as i32 + 8;
        text(
            hdc,
            label,
            st.srect(x, 158, lw, 32),
            st.s(13),
            false,
            th.text_dim,
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
        );
        x += lw;
        for (id, name, _) in fences.iter().take(5) {
            let lab = truncate_label(name, 8);
            let w = (text_w(hdc, &lab, st.s(13), true) / st.scale.max(0.01) as i32 + 34).clamp(62, 112);
            if x + w > 924 {
                break;
            }
            chip(st, hdc, x, 158, w, 32, &lab, st.rule_fence == Some(*id), Act::RuleFence(*id));
            x += w + 8;
        }
        // 输入框由子控件绘制在 (284,202,496,34)，父窗口补一圈边框
        edit_frame(st, hdc, RULE_EDIT_X, RULE_EDIT_Y, RULE_EDIT_W, RULE_EDIT_H);
        button(st, hdc, 792, 202, 132, 34, "添加规则", true, true, Act::Button(ButtonId::AddRule));
    }

    let shown = rules.len().min(6);
    let list_h = if rules.is_empty() {
        120
    } else {
        114 + (shown as i32 - 1) * 50 + if rules.len() > shown { 2 } else { 0 }
    };
    card(st, hdc, cx, 278, cw, list_h, "已有规则");
    if rules.is_empty() {
        text(
            hdc,
            "还没有规则。选择围栏，输入如「type:image, !*.tmp」「*.lnk」或「文档」后点击「添加规则」。",
            st.srect(284, 356, 620, 24),
            st.s(13),
            false,
            th.text_dim,
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
        );
        return;
    }
    let max_rows = 6usize;
    for (i, (fid, pattern)) in rules.iter().take(max_rows).enumerate() {
        let y = 326 + i as i32 * 50;
        let act = Act::RuleDelete(i);
        let r = st.srect(284, y, 640, 42);
        let hov = hovered(st, act);
        fill_round(hdc, r, st.s(8), if hov { th.row_hover } else { th.row_bg }, Some(th.row_border));
        let color = fences
            .iter()
            .find(|f| f.0 == *fid)
            .map(|f| f.2)
            .unwrap_or(th.rule_fallback);
        fill_circle(hdc, r.left + st.s(20), (r.top + r.bottom) / 2, st.s(6), color, Some(th.rule_outline));
        let title = fences
            .iter()
            .find(|f| f.0 == *fid)
            .map(|f| f.1.clone())
            .unwrap_or_else(|| format!("已删除的围栏 #{fid}"));
        text(
            hdc,
            &title,
            RECT { left: r.left + st.s(36), top: r.top, right: r.left + st.s(160), bottom: r.bottom },
            st.s(13),
            true,
            th.text,
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
        );
        text(
            hdc,
            pattern,
            RECT { left: r.left + st.s(172), top: r.top, right: r.right - st.s(84), bottom: r.bottom },
            st.s(13),
            false,
            th.text_soft,
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
        );
        let del = st.srect(284 + 640 - 72, y + 7, 58, 28);
        fill_round(
            hdc,
            del,
            st.s(7),
            if hov { th.danger_bg_hover } else { th.danger_bg },
            Some(if hov { th.danger } else { th.danger_border }),
        );
        text(
            hdc,
            "删除",
            del,
            st.s(12),
            true,
            th.danger,
            flags(DT_CENTER, DT_SINGLELINE, DT_VCENTER),
        );
        push_hit(st, del, act);
    }
    if rules.len() > max_rows {
        let more = format!("还有 {} 条规则未显示，可继续删除前 {max_rows} 条或编辑配置文件", rules.len() - max_rows);
        text(
            hdc,
            &more,
            st.srect(284, 326 + max_rows as i32 * 50 - 6, 620, 16),
            st.s(11),
            false,
            th.text_muted,
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
        );
    }
}
