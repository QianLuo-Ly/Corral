use super::*;
use windows::Win32::Graphics::Gdi::DT_PATH_ELLIPSIS;

/// 更新页：默认从项目 GitHub 仓库的最新 Release 检查新版本、显示更新说明并下载安装包；
/// 也兼容自定义更新清单 JSON。私有仓库可填访问令牌（PAT）。
pub(super) fn draw_update(st: &mut SettingsState, hdc: HDC) {
    let th = st.theme;
    let (cx, cw) = (260, 688);
    let ver = format!("v{}", env!("CARGO_PKG_VERSION"));

    // ================================================================ 检查更新
    card(st, hdc, cx, 112, cw, 404, "检查更新");
    text(
        hdc,
        &format!("当前版本：{ver}"),
        st.srect(284, 156, 400, 22),
        st.s(14),
        true,
        th.text,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    text(
        hdc,
        "从 GitHub 仓库的最新 Release 读取版本号、更新说明与安装包；仓库为私有时需填写访问令牌。",
        st.srect(284, 180, 640, 18),
        st.s(12),
        false,
        th.text_dim,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
    fill_rect(hdc, st.srect(284, 204, 640, 1), th.sep_line);

    text(
        hdc,
        "GitHub 仓库地址（也兼容自定义更新清单 JSON）",
        st.srect(284, 212, 640, 18),
        st.s(12),
        false,
        th.text_muted,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    // 仓库地址输入框子控件位于 (URL_EDIT_X, URL_EDIT_Y, URL_EDIT_W, URL_EDIT_H)
    edit_frame(st, hdc, URL_EDIT_X, URL_EDIT_Y, URL_EDIT_W, URL_EDIT_H);
    let checking = matches!(st.update, UpdateStatus::Checking);
    button(
        st,
        hdc,
        792,
        232,
        132,
        34,
        if checking { "检查中…" } else { "检查更新" },
        true,
        !checking,
        Act::Button(ButtonId::CheckUpdate),
    );
    text(
        hdc,
        "访问令牌（私有仓库必填；也可用环境变量 GITHUB_TOKEN / GH_TOKEN）",
        st.srect(284, 276, 640, 18),
        st.s(12),
        false,
        th.text_muted,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    // 令牌输入框子控件位于 (TOKEN_EDIT_X, TOKEN_EDIT_Y, TOKEN_EDIT_W, TOKEN_EDIT_H)
    edit_frame(st, hdc, TOKEN_EDIT_X, TOKEN_EDIT_Y, TOKEN_EDIT_W, TOKEN_EDIT_H);
    fill_rect(hdc, st.srect(284, 342, 640, 1), th.sep_line);

    // 按钮需要 &mut st 登记命中区，match 里只读状态：先用标志收集要画的按钮，match 之后再画
    let mut show_update_now = false;
    let mut show_download = false;
    let mut show_open = false;
    let mut run_installer = false;
    match &st.update {
        UpdateStatus::Idle => {
            text(
                hdc,
                "点击「检查更新」读取最新 Release，有新版本时可直接下载安装包。",
                st.srect(284, 356, 640, 24),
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
                st.srect(284, 356, 640, 24),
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
                st.srect(284, 356, 640, 24),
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
                st.srect(284, 354, 640, 64),
                st.s(12),
                false,
                th.danger,
                flags(DT_LEFT, DT_WORDBREAK, DT_NOPREFIX | DT_END_ELLIPSIS),
            );
        }
        UpdateStatus::Available { version, notes, page_url, asset } => {
            text(
                hdc,
                &format!("发现新版本 v{version}"),
                st.srect(284, 356, 480, 22),
                st.s(14),
                true,
                th.green,
                flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
            );
            let line = if notes.trim().is_empty() {
                "可下载安装包，或打开 Release 页面查看更新内容。".to_string()
            } else {
                notes.trim().to_string()
            };
            text(
                hdc,
                &line,
                st.srect(284, 382, 640, 42),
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
                st.srect(284, 354, 640, 24),
                st.s(13),
                false,
                th.accent,
                flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
            );
            fill_round(hdc, st.srect(284, 390, 640, 10), st.s(5), th.track, None);
            let w = (640 * pct / 100).max(if pct > 0 { 10 } else { 0 });
            if w > 0 {
                fill_round(hdc, st.srect(284, 390, w, 10), st.s(5), th.accent, None);
            }
            text(
                hdc,
                if *auto {
                    "下载完成后会自动静默安装，Corral 退出并重新启动，无需其他操作。"
                } else {
                    "下载完成后会显示「立即更新 / 安装向导」。"
                },
                st.srect(284, 412, 640, 18),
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
                st.srect(284, 356, 480, 22),
                st.s(14),
                true,
                th.green,
                flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
            );
            text(
                hdc,
                path,
                st.srect(284, 382, 640, 18),
                st.s(11),
                false,
                th.text_muted,
                flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_PATH_ELLIPSIS),
            );
            run_installer = true;
            text(
                hdc,
                "「立即更新」静默安装并自动重启 Corral；「安装向导」可逐步选择选项。",
                st.srect(284, 452, 640, 18),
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
                st.srect(284, 356, 640, 24),
                st.s(14),
                true,
                th.accent,
                flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
            );
            text(
                hdc,
                "安装程序会先优雅退出 Corral、替换文件并自动重新启动新版本。",
                st.srect(284, 386, 640, 20),
                st.s(12),
                false,
                th.text_dim,
                flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
            );
        }
    }
    if show_update_now {
        button(
            st,
            hdc,
            284,
            432,
            140,
            34,
            "一键更新",
            true,
            true,
            Act::Button(ButtonId::UpdateNow),
        );
    }
    if show_download {
        button(
            st,
            hdc,
            if show_update_now { 436 } else { 284 },
            432,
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
            432,
            140,
            34,
            "打开下载页",
            !show_update_now && !show_download,
            true,
            Act::Button(ButtonId::OpenDownload),
        );
    }
    if run_installer {
        button(
            st,
            hdc,
            284,
            410,
            150,
            36,
            "立即更新",
            true,
            true,
            Act::Button(ButtonId::InstallNow),
        );
        button(
            st,
            hdc,
            446,
            410,
            120,
            36,
            "安装向导",
            false,
            true,
            Act::Button(ButtonId::RunInstaller),
        );
    }
    text(
        hdc,
        "地址与令牌保存在本地配置文件：切换页面或关闭设置窗口时自动保存。",
        st.srect(284, 476, 640, 18),
        st.s(11),
        false,
        th.text_muted,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );

    // ================================================================ 发布说明
    card(st, hdc, cx, 532, cw, 100, "更新说明");
    text(
        hdc,
        "发布 Release 时把 dist\\Corral-Setup-<版本>.exe 作为资产上传，客户端即可一键检查并下载安装。",
        st.srect(284, 568, 640, 18),
        st.s(12),
        false,
        th.text_dim,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
    text(
        hdc,
        "私有仓库：在 GitHub → Settings → Developer settings 生成 PAT（只需 repo 读取权限）并填入「访问令牌」。",
        st.srect(284, 590, 640, 18),
        st.s(11),
        false,
        th.text_muted,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
    text(
        hdc,
        &format!("当前版本 {ver} · 令牌只保存在本机配置里。"),
        st.srect(284, 611, 640, 18),
        st.s(11),
        false,
        th.text_muted,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
}
