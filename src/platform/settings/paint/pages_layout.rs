use super::*;

/// unix 秒 → "YYYY-MM-DD HH:MM"（UTC 民用历换算，days-from-civil 逆算法；不引入额外依赖）
fn fmt_unix(ts: u64) -> String {
    let days = (ts / 86_400) as i64;
    let secs = ts % 86_400;
    let (hh, mm) = (secs / 3600, (secs % 3600) / 60);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mth = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if mth <= 2 { y + 1 } else { y };
    format!("{year:04}-{mth:02}-{d:02} {hh:02}:{mm:02}")
}

/// 布局列表行布局常量（逻辑坐标）：与 `layout_card_h` 一起保证 6 条以内不越出 980×660 窗口
const ROWS_Y: i32 = 324;
const ROW_PITCH: i32 = 46;
const ROW_H: i32 = 40;
const MAX_ROWS: usize = 6;

/// 列表卡片高度：空状态 128；否则按显示行数算到底边 + 余量，超过 6 条再留一行提示
fn layout_card_h(count: usize) -> i32 {
    if count == 0 {
        128
    } else {
        let shown = count.min(MAX_ROWS) as i32;
        let rows_bottom = ROWS_Y + (shown - 1) * ROW_PITCH + ROW_H;
        rows_bottom - 274 + 12 + if count > MAX_ROWS { 18 } else { 0 }
    }
}

pub(super) fn draw_layout(st: &mut SettingsState, hdc: HDC) {
    let th = st.theme;
    // (名称, 时间文本, 是否自动备份)
    let (fence_count, layouts): (usize, Vec<(String, String, bool)>) = match app::app().try_borrow() {
        Ok(a) => (
            a.cfg.fences.len(),
            a.cfg
                .layouts
                .iter()
                .map(|l| {
                    let time = if l.saved_at == 0 { "—".to_string() } else { fmt_unix(l.saved_at) };
                    (l.name.clone(), time, l.name == crate::app::profiles::BACKUP_NAME)
                })
                .collect(),
        ),
        Err(_) => (0, Vec::new()),
    };
    let (cx, cw) = (260, 688);

    // ---- 卡片一：保存 / 导出 / 导入 ----
    card(st, hdc, cx, 112, cw, 150, "保存与导入导出");
    text(
        hdc,
        "把当前所有围栏保存为快照，或导出 / 导入布局 JSON 文件。",
        st.srect(284, 158, 420, 22),
        st.s(12),
        false,
        th.text_dim,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
    button(st, hdc, 284, 194, 148, 34, "保存当前布局", true, true, Act::LayoutSave);
    button(st, hdc, 444, 194, 116, 34, "导出布局…", false, true, Act::LayoutExport);
    button(st, hdc, 572, 194, 116, 34, "导入布局…", false, true, Act::LayoutImport);
    let count_text = format!("当前 {fence_count} 个围栏");
    text(
        hdc,
        &count_text,
        st.srect(704, 194, 220, 34),
        st.s(12),
        false,
        th.text_muted,
        flags(DT_RIGHT, DT_SINGLELINE, DT_VCENTER),
    );

    // ---- 卡片二：已保存的布局列表（最多显示 6 条） ----
    let ch = layout_card_h(layouts.len());
    card(st, hdc, cx, 274, cw, ch, &format!("已保存的布局（{}）", layouts.len()));
    if layouts.is_empty() {
        text(
            hdc,
            "还没有保存的布局。点击上方「保存当前布局」记录当前桌面，之后可随时一键恢复。",
            st.srect(284, 354, 620, 24),
            st.s(13),
            false,
            th.text_dim,
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
        );
        return;
    }
    for (i, (name, time, is_backup)) in layouts.iter().take(MAX_ROWS).enumerate() {
        let y = ROWS_Y + i as i32 * ROW_PITCH;
        let r = st.srect(284, y, 640, ROW_H);
        fill_round(hdc, r, st.s(8), th.row_bg, Some(th.row_border));
        // 名称
        text(
            hdc,
            name,
            RECT { left: r.left + st.s(16), top: r.top, right: r.left + st.s(196), bottom: r.bottom },
            st.s(13),
            true,
            if *is_backup { th.accent_text } else { th.text },
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
        );
        // 保存时间
        text(
            hdc,
            time,
            RECT { left: r.left + st.s(204), top: r.top, right: r.left + st.s(340), bottom: r.bottom },
            st.s(12),
            false,
            th.text_dim,
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
        );
        // 备份标记 / 说明
        if *is_backup {
            text(
                hdc,
                "自动备份",
                RECT { left: r.left + st.s(348), top: r.top, right: r.left + st.s(440), bottom: r.bottom },
                st.s(11),
                false,
                th.text_muted,
                flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
            );
        }
        // 应用按钮
        button(st, hdc, 284 + 640 - 150, y + 6, 64, 28, "应用", false, true, Act::LayoutApply(i));
        // 删除按钮（危险色，与规则页删除一致）
        let del_act = Act::LayoutDelete(i);
        let del = st.srect(284 + 640 - 78, y + 6, 64, 28);
        let hov = hovered(st, del_act);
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
        push_hit(st, del, del_act);
    }
    if layouts.len() > MAX_ROWS {
        let more = format!("还有 {} 条布局未显示，删除前面的布局后可查看。", layouts.len() - MAX_ROWS);
        text(
            hdc,
            &more,
            st.srect(284, ROWS_Y + MAX_ROWS as i32 * ROW_PITCH - 6, 620, 16),
            st.s(11),
            false,
            th.text_muted,
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
        );
    }
}
