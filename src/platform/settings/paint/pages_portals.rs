use super::*;

const ROWS_Y: i32 = 294;
const ROW_PITCH: i32 = 44;
const ROW_H: i32 = 36;
const MAX_ROWS: usize = 7;

/// 绑定路径展示文案（纯函数，便于单测）：空 / 无路径都显示「未绑定」
pub(super) fn portal_path_label(path: Option<&str>) -> String {
    match path {
        Some(p) if !p.trim().is_empty() => p.trim().to_string(),
        _ => "未绑定".to_string(),
    }
}

/// 门户页：Folder Portals 说明 + 每个围栏的绑定状态与「绑定文件夹… / 更换… / 解除绑定」操作。
pub(super) fn draw_portals(st: &mut SettingsState, hdc: HDC) {
    let th = st.theme;
    let fences: Vec<(u32, String, Option<String>)> = match app::app().try_borrow() {
        Ok(a) => a
            .cfg
            .fences
            .iter()
            .map(|f| (f.id, fence_label(&f.title), f.portal_path.clone()))
            .collect(),
        Err(_) => Vec::new(),
    };
    let bound = fences.iter().filter(|f| f.2.as_deref().map(|p| !p.trim().is_empty()).unwrap_or(false)).count();
    let total = fences.len();
    let (cx, cw) = (260, 688);

    // ================================================================ 功能说明
    card(st, hdc, cx, 112, cw, 118, "Folder Portals 文件夹门户");
    text(
        hdc,
        "把磁盘文件夹绑定到围栏：围栏内容区直接显示该文件夹的真实图标与名称，可滚动、双击打开、右键菜单，并随围栏移动 / 缩放 / 卷折。",
        st.srect(284, 152, 640, 22),
        st.s(12),
        false,
        th.text_dim,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
    text(
        hdc,
        "绑定后该围栏原有的桌面图标归属会释放回桌面；解除绑定只停止显示文件夹，不会删除磁盘上的任何文件。",
        st.srect(284, 176, 640, 20),
        st.s(11),
        false,
        th.text_muted,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
    let (stat, stat_col) = if total == 0 {
        ("还没有围栏，请先在「欢迎」页新建围栏后再绑定文件夹。".to_string(), th.text_muted)
    } else if bound == 0 {
        (format!("共 {total} 个围栏，尚未绑定任何文件夹。"), th.text_dim)
    } else {
        (format!("已绑定 {bound} 个文件夹 / 共 {total} 个围栏。"), th.accent_text)
    };
    text(
        hdc,
        &stat,
        st.srect(284, 200, 640, 20),
        st.s(12),
        true,
        stat_col,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );

    // ================================================================ 围栏绑定列表
    card(st, hdc, cx, 246, cw, 378, &format!("围栏与绑定（已绑定 {bound}/{total}）"));
    if fences.is_empty() {
        text(
            hdc,
            "暂无围栏。新建围栏后可回到这里点击「绑定文件夹…」选择要显示的文件夹。",
            st.srect(284, 310, 640, 24),
            st.s(13),
            false,
            th.text_dim,
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
        );
        return;
    }
    for (i, (fid, label, path)) in fences.iter().take(MAX_ROWS).enumerate() {
        let y = ROWS_Y + i as i32 * ROW_PITCH;
        let r = st.srect(284, y, 640, ROW_H);
        let is_bound = path.as_deref().map(|p| !p.trim().is_empty()).unwrap_or(false);
        fill_round(
            hdc,
            r,
            st.s(8),
            if is_bound { th.accent_soft } else { th.row_bg },
            Some(if is_bound { th.accent } else { th.row_border }),
        );
        // 标题
        text(
            hdc,
            label,
            RECT { left: r.left + st.s(14), top: r.top, right: r.left + st.s(150), bottom: r.bottom },
            st.s(13),
            true,
            th.text,
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
        );
        // 已绑定的路径 / 未绑定
        let path_text = portal_path_label(path.as_deref());
        text(
            hdc,
            &path_text,
            RECT { left: r.left + st.s(158), top: r.top, right: r.left + st.s(446), bottom: r.bottom },
            st.s(12),
            false,
            if is_bound { th.text_soft } else { th.text_muted },
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS | DT_PATH_ELLIPSIS),
        );
        // 操作按钮：已绑定显示「更换… / 解除绑定」，未绑定显示「绑定文件夹…」
        if is_bound {
            button(
                st,
                hdc,
                284 + 456,
                y + 5,
                76,
                26,
                "更换…",
                false,
                true,
                Act::PortalBind(*fid),
            );
            button(
                st,
                hdc,
                284 + 540,
                y + 5,
                88,
                26,
                "解除绑定",
                false,
                true,
                Act::PortalUnbind(*fid),
            );
        } else {
            button(
                st,
                hdc,
                284 + 508,
                y + 5,
                120,
                26,
                "绑定文件夹…",
                true,
                true,
                Act::PortalBind(*fid),
            );
        }
    }
    if total > MAX_ROWS {
        text(
            hdc,
            &format!("还有 {} 个围栏未显示（仅列出前 {MAX_ROWS} 个）。", total - MAX_ROWS),
            st.srect(284, 602, 640, 16),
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
    fn portal_path_label_handles_empty_and_missing() {
        assert_eq!(portal_path_label(None), "未绑定");
        assert_eq!(portal_path_label(Some("")), "未绑定");
        assert_eq!(portal_path_label(Some("   ")), "未绑定");
        assert_eq!(portal_path_label(Some("D:/Desktop")), "D:/Desktop");
        assert_eq!(portal_path_label(Some("  C:\\Users\\me\\Docs  ")), "C:\\Users\\me\\Docs");
    }

    #[test]
    fn portal_rows_fit_inside_card() {
        let card_bottom = 246 + 378;
        let last_bottom = ROWS_Y + (MAX_ROWS as i32 - 1) * ROW_PITCH + ROW_H;
        assert!(last_bottom <= card_bottom - 20, "最后一行要给底部提示留出空间");
    }
}
