use super::*;
use windows::Win32::Graphics::Gdi::DT_PATH_ELLIPSIS;

/// 更新页：普通界面只显示当前版本、检查按钮与更新状态；自定义更新源 / 访问令牌收在「高级设置」里。
pub(super) fn draw_update(st: &mut SettingsState, hdc: HDC) {
    let th = st.theme;
    let (cx, cw) = (260, 688);
    let ver = format!("v{}", env!("CORRAL_VERSION"));
    let checking = matches!(st.update, UpdateStatus::Checking);
    let busy = checking
        || matches!(
            st.update,
            UpdateStatus::Downloading { .. } | UpdateStatus::Installing { .. }
        );

    // ================================================================ 检查更新
    card(st, hdc, cx, 112, cw, 360, "检查更新");
    text(
        hdc,
        &format!("当前版本：{ver}"),
        st.srect(284, 154, 420, 24),
        st.s(14),
        true,
        th.text,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    button(
        st,
        hdc,
        792,
        148,
        132,
        34,
        if checking { "检查中…" } else { "检查更新" },
        true,
        !busy,
        Act::Button(ButtonId::CheckUpdate),
    );
    text(
        hdc,
        "检查最新版本，有新版本时可一键下载并安装。",
        st.srect(284, 184, 640, 18),
        st.s(12),
        false,
        th.text_dim,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    fill_rect(hdc, st.srect(284, 212, 640, 1), th.sep_line);

    // 按钮需要 &mut st 登记命中区，match 里只读状态：先用标志收集要画的按钮，match 之后再画
    let mut show_update_now = false;
    let mut show_download = false;
    let mut show_open = false;
    let mut run_installer = false;
    match &st.update {
        UpdateStatus::Idle => {
            text(
                hdc,
                "还没有检查过更新。点击「检查更新」看看有没有新版本。",
                st.srect(284, 230, 640, 24),
                st.s(12),
                false,
                th.text_dim,
                flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
            );
        }
        UpdateStatus::Checking => {
            text(
                hdc,
                "正在检查更新…",
                st.srect(284, 230, 640, 24),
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
                st.srect(284, 230, 640, 24),
                st.s(13),
                true,
                th.green,
                flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
            );
        }
        UpdateStatus::Failed(msg) => {
            text(
                hdc,
                msg,
                st.srect(284, 226, 640, 64),
                st.s(12),
                false,
                th.danger,
                flags(DT_LEFT, DT_WORDBREAK, DT_NOPREFIX | DT_END_ELLIPSIS),
            );
            if !st.update_advanced {
                text(
                    hdc,
                    "若使用私有更新源，请在下方「高级设置」中填写访问令牌。",
                    st.srect(284, 298, 640, 18),
                    st.s(11),
                    false,
                    th.text_muted,
                    flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
                );
            }
        }
        UpdateStatus::Available { version, notes, page_url, asset } => {
            text(
                hdc,
                &format!("发现新版本 v{version}"),
                st.srect(284, 230, 480, 22),
                st.s(14),
                true,
                th.green,
                flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
            );
            let line = if notes.trim().is_empty() {
                "可下载安装包，或打开下载页查看更新内容。".to_string()
            } else {
                notes.trim().to_string()
            };
            text(
                hdc,
                &line,
                st.srect(284, 256, 640, 58),
                st.s(12),
                false,
                th.text_dim,
                flags(DT_LEFT, DT_WORDBREAK, DT_NOPREFIX | DT_END_ELLIPSIS),
            );
            show_update_now = asset.is_some();
            show_download = asset.is_some();
            show_open = !page_url.trim().is_empty();
        }
        UpdateStatus::Downloading { version, auto } => {
            let (done, total) = update::download_progress();
            let total = total.max(1);
            let pct = ((done as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as i32;
            let mut line = format!(
                "正在下载 v{version} 安装包… {:.1} / {:.1} MB（{pct}%）",
                done as f64 / 1_048_576.0,
                total as f64 / 1_048_576.0
            );
            if *auto {
                line.push_str(" · 完成后自动安装");
            }
            text(
                hdc,
                &line,
                st.srect(284, 230, 640, 24),
                st.s(13),
                false,
                th.accent,
                flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
            );
            fill_round(hdc, st.srect(284, 266, 640, 10), st.s(5), th.track, None);
            let w = (640 * pct / 100).max(if pct > 0 { 10 } else { 0 });
            if w > 0 {
                fill_round(hdc, st.srect(284, 266, w, 10), st.s(5), th.accent, None);
            }
            text(
                hdc,
                if *auto {
                    "下载完成后会自动静默安装，Corral 退出并重新启动，无需其他操作。"
                } else {
                    "下载完成后会显示「立即更新 / 安装向导」。"
                },
                st.srect(284, 288, 640, 18),
                st.s(11),
                false,
                th.text_muted,
                flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
            );
        }
        UpdateStatus::Downloaded { version, path } => {
            text(
                hdc,
                &format!("已下载 v{version} 安装包"),
                st.srect(284, 230, 480, 22),
                st.s(14),
                true,
                th.green,
                flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
            );
            text(
                hdc,
                path,
                st.srect(284, 256, 640, 18),
                st.s(11),
                false,
                th.text_muted,
                flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_PATH_ELLIPSIS),
            );
            run_installer = true;
            text(
                hdc,
                "「立即更新」静默安装并自动重启 Corral；「安装向导」可逐步选择选项。",
                st.srect(284, 326, 640, 18),
                st.s(11),
                false,
                th.text_muted,
                flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
            );
        }
        UpdateStatus::Installing { version } => {
            text(
                hdc,
                &format!("正在安装 v{version}…"),
                st.srect(284, 230, 640, 24),
                st.s(14),
                true,
                th.accent,
                flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
            );
            text(
                hdc,
                "安装程序会先优雅退出 Corral、替换文件并自动重新启动新版本。",
                st.srect(284, 260, 640, 20),
                st.s(12),
                false,
                th.text_dim,
                flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
            );
        }
    }
    if show_update_now {
        button(st, hdc, 284, 326, 140, 34, "一键更新", true, true, Act::Button(ButtonId::UpdateNow));
    }
    if show_download {
        button(
            st,
            hdc,
            if show_update_now { 436 } else { 284 },
            326,
            112,
            34,
            "仅下载",
            !show_update_now,
            true,
            Act::Button(ButtonId::DownloadUpdate),
        );
    }
    if show_open {
        let x = if show_update_now && show_download {
            560
        } else if show_update_now || show_download {
            436
        } else {
            284
        };
        button(
            st,
            hdc,
            x,
            326,
            140,
            34,
            "打开下载页",
            !show_update_now && !show_download,
            true,
            Act::Button(ButtonId::OpenDownload),
        );
    }
    if run_installer {
        button(st, hdc, 284, 282, 150, 36, "立即更新", true, true, Act::Button(ButtonId::InstallNow));
        button(st, hdc, 446, 282, 120, 36, "安装向导", false, true, Act::Button(ButtonId::RunInstaller));
    }

    // 底部左侧：更新源状态；右侧：高级设置开关（默认收起，不把地址/令牌摆在明面上）
    let custom_source = app::app()
        .try_borrow()
        .map(|a| a.cfg.settings.update_url.trim() != crate::config::DEFAULT_UPDATE_URL)
        .unwrap_or(false);
    text(
        hdc,
        if custom_source { "更新源：自定义" } else { "更新源：默认" },
        st.srect(284, 420, 440, 18),
        st.s(11),
        false,
        th.text_muted,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    button(
        st,
        hdc,
        792,
        410,
        132,
        30,
        if st.update_advanced { "高级设置 ▴" } else { "高级设置 ▾" },
        false,
        true,
        Act::Button(ButtonId::ToggleUpdateAdvanced),
    );

    if st.update_advanced {
        card(st, hdc, cx, 486, cw, 152, "高级更新设置");
        text(
            hdc,
            "GitHub 仓库地址（也兼容自定义更新清单 JSON）",
            st.srect(284, 530, 640, 14),
            st.s(11),
            false,
            th.text_muted,
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
        );
        edit_frame(st, hdc, URL_EDIT_X, URL_EDIT_Y, URL_EDIT_W, URL_EDIT_H);
        text(
            hdc,
            "访问令牌（私有仓库必填；也可用环境变量 GITHUB_TOKEN / GH_TOKEN）",
            st.srect(284, 580, 640, 14),
            st.s(11),
            false,
            th.text_muted,
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
        );
        edit_frame(st, hdc, TOKEN_EDIT_X, TOKEN_EDIT_Y, TOKEN_EDIT_W, TOKEN_EDIT_H);
    }
}
