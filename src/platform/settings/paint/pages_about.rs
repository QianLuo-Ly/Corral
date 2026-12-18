use super::*;

/// 关于页：版本与简介、功能特性一览、配置目录与快捷导航（更新已迁移到独立的「更新」页）。
pub(super) fn draw_about(st: &mut SettingsState, hdc: HDC) {
    let th = st.theme;
    let (cx, cw) = (260, 688);

    // ================================================================ 应用信息
    card(st, hdc, cx, 112, cw, 150, "应用信息");
    let logo = st.srect(284, 156, 64, 64);
    fill_round(hdc, logo, st.s(14), th.accent, None);
    text(
        hdc,
        "C",
        logo,
        st.s(34),
        true,
        [255, 255, 255],
        flags(DT_CENTER, DT_SINGLELINE, DT_VCENTER),
    );
    let ver = format!("v{}", env!("CARGO_PKG_VERSION"));
    text(
        hdc,
        "Corral",
        st.srect(370, 150, 140, 36),
        st.s(26),
        true,
        th.text,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    let vx = 370 + text_w(hdc, "Corral", st.s(26), true) / st.scale.max(0.01) as i32 + 12;
    let pill = st.srect(vx, 158, 58, 24);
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
        "Rust 编写的 Windows 桌面围栏工具：卷折 · 规则归类 · 多桌面页 · 文件夹门户",
        st.srect(370, 190, 548, 22),
        st.s(13),
        false,
        th.text_dim,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
    text(
        hdc,
        "安装包与卸载程序由项目自带的 package.ps1 生成。",
        st.srect(370, 212, 548, 20),
        st.s(12),
        false,
        th.text_muted,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );

    // ================================================================ 功能特性
    card(st, hdc, cx, 278, cw, 204, "功能特性");
    let features: [(&str, &str); 3] = [
        ("真图标围栏与贴顶自动卷折", "关键词 / 类型 / 大小规则自动归类"),
        ("多桌面页：按场景切换围栏与图标", "Folder Portals 文件夹门户"),
        ("布局快照：保存 / 应用 / 导入导出", "图标着色 · Chameleon · Mica 云母材质"),
    ];
    for (i, (left, right)) in features.iter().enumerate() {
        let y = 324 + i as i32 * 42;
        for (col, label) in [(284, *left), (612, *right)] {
            fill_circle(hdc, st.s(col + 4), st.s(y + 11), st.s(3), th.accent, None);
            text(
                hdc,
                label,
                st.srect(col + 16, y, 300, 22),
                st.s(13),
                false,
                th.text_soft,
                flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
            );
        }
    }
    text(
        hdc,
        "桌面速隐（双击桌面空白）与 Peek 浮空预览可在「隐私」页配置，软件更新在「更新」页检查。",
        st.srect(284, 448, 640, 20),
        st.s(11),
        false,
        th.text_muted,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );

    // ================================================================ 配置与数据
    card(st, hdc, cx, 494, cw, 134, "配置与数据");
    let path = app::app()
        .try_borrow()
        .map(|a| a.path.display().to_string())
        .unwrap_or_default();
    text(
        hdc,
        &path,
        st.srect(284, 534, 640, 22),
        st.s(12),
        false,
        th.text_dim,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_PATH_ELLIPSIS),
    );
    button(st, hdc, 284, 570, 132, 34, "打开配置目录", false, true, Act::Button(ButtonId::OpenConfigDir));
    button(st, hdc, 428, 570, 120, 34, "前往更新页", false, true, Act::Nav(Page::Update));
    button(st, hdc, 560, 570, 132, 34, "隐私与速隐", false, true, Act::Nav(Page::Privacy));
    text(
        hdc,
        "所有修改即时写入配置文件。",
        st.srect(708, 570, 216, 34),
        st.s(11),
        false,
        th.text_muted,
        flags(DT_RIGHT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
}
