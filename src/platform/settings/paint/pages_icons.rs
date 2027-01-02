use super::*;
use crate::app::appearance;

/// 图标页：图标着色 / Chameleon / Mica / 隐藏快捷方式箭头 四个开关 + 效果预览与壁纸 / 强调色状态。
/// （前三个开关从「外观」页迁移到这里，避免同一设置在两个页面重复出现。）
pub(super) fn draw_icons(st: &mut SettingsState, hdc: HDC) {
    let th = st.theme;
    let (tinting, chameleon, mica, hide_arrows, has_wallpaper, base, fence_count) = match app::app().try_borrow() {
        Ok(a) => {
            let base = a
                .cfg
                .fences
                .first()
                .map(appearance::effective_base)
                .unwrap_or_else(|| crate::config::PALETTE[a.cfg.settings.default_color.min(crate::config::PALETTE.len() - 1)].1);
            (
                a.cfg.settings.icon_tinting,
                a.cfg.settings.chameleon,
                a.cfg.settings.mica,
                a.cfg.settings.hide_shortcut_arrows,
                a.wallpaper.is_some(),
                base,
                a.cfg.fences.len(),
            )
        }
        Err(_) => (
            false,
            false,
            false,
            true,
            false,
            crate::config::PALETTE[0].1,
            0,
        ),
    };
    let accent = crate::platform::theme::system_accent();
    let (cx, cw) = (260, 688);

    // ================================================================ 开关卡片
    card(st, hdc, cx, 112, cw, 286, "图标与材质效果");
    toggle_row(
        st,
        hdc,
        150,
        "图标着色",
        "给每颗归属图标叠一层与围栏同色的柔和底板，图标仍由桌面绘制、可正常操作。",
        tinting,
        Act::Toggle(ToggleId::IconTinting),
    );
    toggle_row(
        st,
        hdc,
        212,
        "Chameleon 变色龙",
        "图标底板取图标所在位置的壁纸平均色，再与围栏色混合，让图标底板融入壁纸。",
        chameleon,
        Act::Toggle(ToggleId::Chameleon),
    );
    toggle_row(
        st,
        hdc,
        274,
        "Mica 云母材质",
        "围栏面板底色改用高模糊、去饱和并叠加系统强调色的云母质感，适合 Windows 11。",
        mica,
        Act::Toggle(ToggleId::Mica),
    );
    toggle_row(
        st,
        hdc,
        336,
        "隐藏快捷方式箭头",
        "Corral 运行期间隐藏桌面快捷方式左下角的箭头（不改图标文件，退出或关闭开关即还原）。",
        hide_arrows,
        Act::Toggle(ToggleId::HideShortcutArrows),
    );

    // ================================================================ 预览与状态
    card(st, hdc, cx, 414, cw, 224, "效果预览与状态");
    let tinted = appearance::chameleon_mix(base, accent);
    let mica_bg = appearance::mica_blend(base, accent);
    let samples: [(&str, [u8; 3]); 3] = [
        ("围栏底色", base),
        ("Chameleon", tinted),
        ("Mica 云母", mica_bg),
    ];
    for (i, (label, color)) in samples.iter().enumerate() {
        let x = 284 + i as i32 * 150;
        let r = st.srect(x, 462, 128, 46);
        fill_round(hdc, r, st.s(8), *color, Some(th.card_border));
        // 两个小白点模拟图标，直观看出底板对图标的影响
        fill_round(hdc, st.srect(x + 16, 474, 18, 18), st.s(4), [255, 255, 255], None);
        fill_round(hdc, st.srect(x + 44, 474, 18, 18), st.s(4), [244, 247, 252], None);
        text(
            hdc,
            label,
            st.srect(x, 514, 128, 18),
            st.s(11),
            true,
            if i == 0 { th.text_dim } else { th.text_soft },
            flags(DT_CENTER, DT_SINGLELINE, DT_VCENTER),
        );
    }
    // 右侧状态：壁纸采样 + 系统强调色
    text(
        hdc,
        "桌面壁纸采样",
        st.srect(770, 456, 150, 18),
        st.s(11),
        false,
        th.text_muted,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    text(
        hdc,
        if has_wallpaper { "可用" } else { "未取得" },
        st.srect(770, 476, 150, 22),
        st.s(14),
        true,
        if has_wallpaper { th.green } else { th.danger },
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    text(
        hdc,
        "系统强调色",
        st.srect(770, 508, 90, 20),
        st.s(11),
        false,
        th.text_muted,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    fill_round(hdc, st.srect(862, 510, 18, 18), st.s(5), accent, Some(th.card_border));
    text(
        hdc,
        &format!("#{:02X}{:02X}{:02X}", accent[0], accent[1], accent[2]),
        st.srect(886, 508, 70, 20),
        st.s(11),
        false,
        th.text_dim,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );

    let note = if has_wallpaper {
        format!(
            "已读取桌面壁纸：Chameleon 取壁纸平均色混合；当前 {} 个围栏的面板都会应用 Mica / Chameleon 设置。",
            fence_count
        )
    } else {
        "未取得壁纸：Chameleon 会回退为围栏色底板；Mica 仍会叠加系统强调色。".to_string()
    };
    text(
        hdc,
        &note,
        st.srect(284, 550, 640, 20),
        st.s(12),
        false,
        th.text_dim,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
    text(
        hdc,
        "更改任一开关后立即刷新全部围栏并写入配置文件；预览色取第一个围栏的底色。",
        st.srect(284, 580, 640, 18),
        st.s(11),
        false,
        th.text_muted,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
}
