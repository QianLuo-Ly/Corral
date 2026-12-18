use super::*;

/// 欢迎页：应用简介、当前配置概况、常用操作与 12 页快捷入口。
pub(super) fn draw_welcome(st: &mut SettingsState, hdc: HDC) {
    let th = st.theme;
    let (fences, active_fences, pages, rules, layouts, quick_hidden, dblclick, peek) =
        match app::app().try_borrow() {
            Ok(a) => {
                let active = a.cfg.active_page;
                (
                    a.cfg.fences.len(),
                    a.cfg.fences.iter().filter(|f| f.page == active).count(),
                    a.page_list().len(),
                    a.cfg.rules.len(),
                    a.cfg.layouts.len(),
                    a.icons_hidden,
                    a.cfg.settings.dblclick_hide_icons,
                    a.cfg.settings.peek_enabled,
                )
            }
            Err(_) => (0, 0, 1, 0, 0, false, true, false),
        };
    let (cx, cw) = (260, 688);

    // ================================================================ 欢迎横幅
    card(st, hdc, cx, 112, cw, 172, "Corral · 桌面围栏");
    let logo = st.srect(284, 164, 56, 56);
    fill_round(hdc, logo, st.s(13), th.accent, None);
    text(
        hdc,
        "C",
        logo,
        st.s(30),
        true,
        [255, 255, 255],
        flags(DT_CENTER, DT_SINGLELINE, DT_VCENTER),
    );
    text(
        hdc,
        "欢迎使用 Corral",
        st.srect(356, 154, 360, 34),
        st.s(22),
        true,
        th.text,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    let ver = format!("v{}", env!("CARGO_PKG_VERSION"));
    let pill = st.srect(834, 160, 74, 24);
    fill_round(hdc, pill, st.s(12), th.accent_soft, None);
    text(
        hdc,
        &ver,
        pill,
        st.s(12),
        true,
        th.accent_text,
        flags(DT_CENTER, DT_SINGLELINE, DT_VCENTER),
    );
    text(
        hdc,
        "用 Rust 编写的 Windows 桌面围栏：真图标卷折、规则归类、多桌面页与文件夹门户。",
        st.srect(356, 190, 560, 22),
        st.s(12),
        false,
        th.text_dim,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
    let status = if quick_hidden {
        "当前桌面处于速隐状态：图标与未排除的围栏已隐藏。"
    } else if dblclick && peek {
        "速隐已开启 · Peek 浮空预览已开启"
    } else if dblclick {
        "速隐已开启 · Peek 浮空预览未开启"
    } else {
        "速隐已关闭（可在「隐私」页开启）"
    };
    text(
        hdc,
        status,
        st.srect(356, 214, 560, 18),
        st.s(11),
        false,
        if quick_hidden { th.accent_text } else { th.text_muted },
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
    button(st, hdc, 284, 236, 128, 34, "新建围栏", true, true, Act::Button(ButtonId::NewFence));
    button(
        st,
        hdc,
        424,
        236,
        148,
        34,
        if quick_hidden { "显示桌面图标" } else { "隐藏桌面图标" },
        false,
        true,
        Act::Button(ButtonId::ToggleIcons),
    );
    button(st, hdc, 584, 236, 132, 34, "打开配置目录", false, true, Act::Button(ButtonId::OpenConfigDir));
    text(
        hdc,
        "新建围栏后可在围栏标题上直接输入名称；拖动标题栏移动，拖动右下角缩放。",
        st.srect(728, 236, 196, 34),
        st.s(11),
        false,
        th.text_muted,
        flags(DT_LEFT, DT_WORDBREAK, DT_END_ELLIPSIS),
    );

    // ================================================================ 当前概况
    card(st, hdc, cx, 296, cw, 118, "当前概况");
    let stats: [(&str, String, &str); 4] = [
        ("围栏", format!("{fences}"), "当前页可见"),
        ("桌面页", format!("{pages}"), "含默认页"),
        ("归类规则", format!("{rules}"), "自动归档图标"),
        ("布局快照", format!("{layouts}"), "可一键切换"),
    ];
    for (i, (label, value, sub)) in stats.iter().enumerate() {
        let x = 284 + i as i32 * 160;
        if i > 0 {
            fill_rect(hdc, st.srect(x - 12, 344, 1, 58), th.sep_line);
        }
        text(
            hdc,
            value,
            st.srect(x, 342, 130, 32),
            st.s(25),
            true,
            th.accent,
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
        );
        text(
            hdc,
            label,
            st.srect(x, 374, 130, 20),
            st.s(13),
            true,
            th.text,
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
        );
        let sub_line = if i == 0 {
            format!("{sub} {active_fences} 个")
        } else {
            sub.to_string()
        };
        text(
            hdc,
            &sub_line,
            st.srect(x, 394, 140, 16),
            st.s(11),
            false,
            th.text_muted,
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
        );
    }

    // ================================================================ 快捷入口
    card(st, hdc, cx, 426, cw, 172, "快速入口");
    let links: [(Page, &str); 8] = [
        (Page::Personalize, "外观"),
        (Page::Icons, "图标效果"),
        (Page::Privacy, "隐私与速隐"),
        (Page::Pages, "桌面页面"),
        (Page::Rules, "归类规则"),
        (Page::Layout, "布局管理"),
        (Page::Portals, "文件夹门户"),
        (Page::Update, "软件更新"),
    ];
    for (i, (page, label)) in links.iter().enumerate() {
        let col = (i % 4) as i32;
        let row = (i / 4) as i32;
        button(
            st,
            hdc,
            284 + col * 160,
            470 + row * 44,
            148,
            34,
            label,
            false,
            true,
            Act::Nav(*page),
        );
    }
    text(
        hdc,
        "提示：桌面空白处按住右键拖框可框选图标新建围栏；把围栏拖到屏幕顶部会自动卷折。",
        st.srect(284, 564, 640, 18),
        st.s(11),
        false,
        th.text_muted,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );

    // 底部一句操作提示（无卡片）
    text(
        hdc,
        &format!(
            "双击桌面空白可快速隐藏 / 显示图标与围栏（{}）；双击托盘图标可打开设置。",
            if dblclick { "已开启" } else { "未开启" }
        ),
        st.srect(284, 610, 640, 18),
        st.s(11),
        false,
        th.text_muted,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
}
