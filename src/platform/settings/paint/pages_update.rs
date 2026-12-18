use super::*;

/// 更新页：从「关于」页迁移出来的更新检查（清单地址编辑框 / 检查更新 / 打开下载页 / 状态显示），
/// 另附当前版本与更新清单格式说明。
pub(super) fn draw_update(st: &mut SettingsState, hdc: HDC) {
    let th = st.theme;
    let (cx, cw) = (260, 688);
    let ver = format!("v{}", env!("CARGO_PKG_VERSION"));

    // ================================================================ 检查更新
    card(st, hdc, cx, 112, cw, 396, "检查更新");
    text(
        hdc,
        &format!("当前版本：{ver}"),
        st.srect(284, 152, 400, 24),
        st.s(14),
        true,
        th.text,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    text(
        hdc,
        "Corral 从下面的 JSON 清单读取最新版本号、下载页与更新说明，与当前版本比较后提示是否可更新。",
        st.srect(284, 182, 640, 20),
        st.s(12),
        false,
        th.text_dim,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
    let sample = r#"示例：{"version":"0.3.0","url":"https://example.com/corral.zip","notes":"修复与改进"}"#;
    text(
        hdc,
        sample,
        st.srect(284, 206, 640, 18),
        st.s(11),
        false,
        th.text_muted,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
    fill_rect(hdc, st.srect(284, 238, 640, 1), th.sep_line);
    text(
        hdc,
        "更新清单地址（JSON）",
        st.srect(284, 266, 400, 22),
        st.s(12),
        false,
        th.text_muted,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    // URL 输入框子控件位于 (URL_EDIT_X, URL_EDIT_Y, URL_EDIT_W, URL_EDIT_H)
    edit_frame(st, hdc, URL_EDIT_X, URL_EDIT_Y, URL_EDIT_W, URL_EDIT_H);
    let checking = matches!(st.update, UpdateStatus::Checking);
    button(
        st,
        hdc,
        792,
        300,
        132,
        34,
        if checking { "检查中…" } else { "检查更新" },
        true,
        !checking,
        Act::Button(ButtonId::CheckUpdate),
    );

    match &st.update {
        UpdateStatus::Idle => {
            text(
                hdc,
                "填入返回 {\"version\":\"x.y.z\",\"url\":\"下载页\"} 的 JSON 地址，然后点击「检查更新」。",
                st.srect(284, 352, 640, 40),
                st.s(12),
                false,
                th.text_dim,
                flags(DT_LEFT, DT_WORDBREAK, DT_NOPREFIX),
            );
        }
        UpdateStatus::Checking => {
            text(
                hdc,
                "正在检查更新…",
                st.srect(284, 352, 640, 24),
                st.s(13),
                false,
                th.accent,
                flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
            );
        }
        UpdateStatus::UpToDate(msg) => {
            text(
                hdc,
                msg,
                st.srect(284, 352, 640, 24),
                st.s(13),
                true,
                th.green,
                flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
            );
        }
        UpdateStatus::Failed(msg) => {
            let full = format!("检查更新失败：{msg}");
            text(
                hdc,
                &full,
                st.srect(284, 352, 640, 64),
                st.s(12),
                false,
                th.danger,
                flags(DT_LEFT, DT_WORDBREAK, DT_NOPREFIX | DT_END_ELLIPSIS),
            );
        }
        UpdateStatus::Available { version, notes, .. } => {
            text(
                hdc,
                &format!("发现新版本 v{version}"),
                st.srect(284, 350, 480, 24),
                st.s(14),
                true,
                th.green,
                flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
            );
            let line = if notes.trim().is_empty() {
                "点击右侧按钮打开下载页面。".to_string()
            } else {
                notes.trim().to_string()
            };
            text(
                hdc,
                &line,
                st.srect(284, 378, 480, 44),
                st.s(12),
                false,
                th.text_dim,
                flags(DT_LEFT, DT_WORDBREAK, DT_NOPREFIX | DT_END_ELLIPSIS),
            );
            button(
                st,
                hdc,
                784,
                384,
                140,
                36,
                "打开下载页",
                true,
                true,
                Act::Button(ButtonId::OpenDownload),
            );
        }
    }
    text(
        hdc,
        "清单地址保存在配置文件里：切换到其它页面或关闭设置窗口时自动保存。",
        st.srect(284, 466, 640, 18),
        st.s(11),
        false,
        th.text_muted,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );

    // ================================================================ 版本说明
    card(st, hdc, cx, 524, cw, 108, "更新说明");
    text(
        hdc,
        "更新清单字段：version（最新版本号）、url（下载页地址）、notes（可选更新说明）。",
        st.srect(284, 564, 640, 18),
        st.s(12),
        false,
        th.text_dim,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
    text(
        hdc,
        "若清单 version 高于当前版本，会显示新版本号、更新说明与「打开下载页」按钮。",
        st.srect(284, 586, 640, 18),
        st.s(11),
        false,
        th.text_muted,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
    text(
        hdc,
        &format!("当前版本 {ver} · 安装包与卸载程序由项目自带的 package.ps1 生成。"),
        st.srect(284, 608, 640, 18),
        st.s(11),
        false,
        th.text_muted,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
}
