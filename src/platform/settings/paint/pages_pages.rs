use super::*;

/// 页面列表卡片（固定高度，最多显示 6 行；超出部分给出提示）
const LIST_Y: i32 = 112;
const LIST_H: i32 = 368;
const ROWS_Y: i32 = 166;
const ROW_PITCH: i32 = 44;
const ROW_H: i32 = 38;
const MAX_ROWS: usize = 6;
/// 页面管理卡片：名称编辑框 + 重命名 / 新建 / 删除按钮
const MANAGE_Y: i32 = 492;
const MANAGE_H: i32 = 146;
/// 页数上限（默认页 + 自定义页，与 `app::pages::MAX_PAGES` 一致）
const PAGE_LIMIT: usize = 16;

pub(super) fn draw_pages(st: &mut SettingsState, hdc: HDC) {
    let th = st.theme;
    let (pages, active, counts): (Vec<(u32, String)>, u32, Vec<usize>) = match app::app().try_borrow() {
        Ok(a) => {
            let pages = a.page_list();
            let counts = pages
                .iter()
                .map(|(pid, _)| a.cfg.fences.iter().filter(|f| f.page == *pid).count())
                .collect();
            (pages, a.cfg.active_page, counts)
        }
        Err(_) => (Vec::new(), 0, Vec::new()),
    };
    // 名称编辑框跟随当前页：切页 / 新建 / 删除后下一次绘制自动刷新为当前页名称
    if st.page_edit != 0 && st.page_edit_for != Some(active) {
        let name = pages
            .iter()
            .find(|(pid, _)| *pid == active)
            .map(|(_, n)| n.clone())
            .unwrap_or_default();
        unsafe { write_edit_text(hwnd_from(st.page_edit), &name) };
        st.page_edit_for = Some(active);
    }
    let (cx, cw) = (260, 688);

    // ---- 卡片一：桌面页面列表（点击整行即切换） ----
    card(st, hdc, cx, LIST_Y, cw, LIST_H, &format!("桌面页面（{}）", pages.len()));
    for (i, (pid, name)) in pages.iter().take(MAX_ROWS).enumerate() {
        let y = ROWS_Y + i as i32 * ROW_PITCH;
        let r = st.srect(284, y, 640, ROW_H);
        let is_active = *pid == active;
        let act = Act::PageSwitch(*pid);
        let hov = hovered(st, act);
        let (fill, border) = if is_active {
            (th.accent_soft, Some(th.accent))
        } else if hov {
            (th.row_hover, Some(th.chip_hover_border))
        } else {
            (th.row_bg, Some(th.row_border))
        };
        fill_round(hdc, r, st.s(8), fill, border);
        let dot_x = r.left + st.s(18);
        let mid_y = (r.top + r.bottom) / 2;
        fill_circle(
            hdc,
            dot_x,
            mid_y,
            st.s(4),
            if is_active { th.accent } else { th.row_border },
            None,
        );
        text(
            hdc,
            name,
            RECT { left: r.left + st.s(34), top: r.top, right: r.left + st.s(420), bottom: r.bottom },
            st.s(13),
            is_active,
            if is_active { th.text } else { th.text_soft },
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
        );
        let n_fences = counts.get(i).copied().unwrap_or(0);
        let right_text = if is_active {
            format!("当前页 · {n_fences} 个围栏")
        } else {
            format!("{n_fences} 个围栏")
        };
        text(
            hdc,
            &right_text,
            RECT { left: r.left + st.s(430), top: r.top, right: r.right - st.s(14), bottom: r.bottom },
            st.s(12),
            false,
            if is_active { th.accent_text } else { th.text_muted },
            flags(DT_RIGHT, DT_SINGLELINE, DT_VCENTER),
        );
        push_hit(st, r, act);
    }
    if pages.len() > MAX_ROWS {
        let more = format!("还有 {} 个页面未显示（列表最多显示 {} 个）。", pages.len() - MAX_ROWS, MAX_ROWS);
        text(
            hdc,
            &more,
            st.srect(284, LIST_Y + LIST_H - 28, 620, 16),
            st.s(11),
            false,
            th.text_muted,
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
        );
    }

    // ---- 卡片二：页面管理（重命名当前页 / 新建页面 / 删除当前页） ----
    card(st, hdc, cx, MANAGE_Y, cw, MANAGE_H, "页面管理");
    text(
        hdc,
        "当前页名称",
        st.srect(284, PAGE_EDIT_Y, 88, PAGE_EDIT_H),
        st.s(12),
        false,
        th.text_dim,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    edit_frame(st, hdc, PAGE_EDIT_X, PAGE_EDIT_Y, PAGE_EDIT_W, PAGE_EDIT_H);
    button(
        st,
        hdc,
        PAGE_EDIT_X + PAGE_EDIT_W + 12,
        PAGE_EDIT_Y,
        100,
        PAGE_EDIT_H,
        "重命名",
        false,
        st.page_edit != 0,
        Act::PageRename,
    );
    button(
        st,
        hdc,
        284,
        MANAGE_Y + 94,
        120,
        34,
        "新建页面",
        true,
        pages.len() < PAGE_LIMIT,
        Act::PageAdd,
    );
    button(
        st,
        hdc,
        416,
        MANAGE_Y + 94,
        120,
        34,
        "删除当前页",
        false,
        active != 0,
        Act::PageDelete,
    );
    let hint = if active == 0 { "默认页不可删除" } else { "删除后该页围栏迁回默认页" };
    text(
        hdc,
        hint,
        st.srect(548, MANAGE_Y + 94, 380, 34),
        st.s(12),
        false,
        th.text_muted,
        flags(DT_RIGHT, DT_SINGLELINE, DT_VCENTER),
    );
}
