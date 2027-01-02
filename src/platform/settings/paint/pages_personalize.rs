use super::*;
use crate::app::appearance;

struct FenceView {
    id: u32,
    label: String,
    color: usize,
    opacity: f32,
    hue: f32,
    sat: f32,
    bright: f32,
    custom: Option<[u8; 3]>,
}

/// 一行滑杆：左侧名称、右侧当前值、下方轨道；返回轨道矩形（拖动命中用）
fn slider_row(
    st: &mut SettingsState,
    hdc: HDC,
    y: i32,
    label: &str,
    value: &str,
    t: f32,
    kind: SliderKind,
) -> RECT {
    let th = st.theme;
    text(
        hdc,
        label,
        st.srect(284, y, 190, 22),
        st.s(13),
        true,
        th.text_dim,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    text(
        hdc,
        value,
        st.srect(470, y - 2, 198, 26),
        st.s(14),
        true,
        th.accent,
        flags(DT_RIGHT, DT_SINGLELINE, DT_VCENTER),
    );
    slider(st, hdc, 292, y + 26, 368, t, Act::Slider(kind))
}

pub(super) fn draw_personalize(st: &mut SettingsState, hdc: HDC) {
    let th = st.theme;
    let (fences, def_color, def_opacity, icon_tinting, chameleon, mica) = match app::app().try_borrow() {
        Ok(a) => (
            a.cfg
                .fences
                .iter()
                .map(|f| FenceView {
                    id: f.id,
                    label: fence_label(&f.title),
                    color: f.color.min(PALETTE.len() - 1),
                    opacity: f.opacity.clamp(0.25, 1.0),
                    hue: f.hue_shift.clamp(-180.0, 180.0),
                    sat: f.saturation.clamp(0.0, 2.0),
                    bright: f.brightness.clamp(0.0, 2.0),
                    custom: f.custom_color,
                })
                .collect::<Vec<_>>(),
            a.cfg.settings.default_color.min(PALETTE.len() - 1),
            a.cfg.settings.default_opacity.clamp(0.25, 1.0),
            a.cfg.settings.icon_tinting,
            a.cfg.settings.chameleon,
            a.cfg.settings.mica,
        ),
        Err(_) => (Vec::new(), 0, 0.88, false, false, false),
    };
    let target = st.personal_target;
    let chosen = target.and_then(|id| fences.iter().find(|f| f.id == id));
    // 单围栏：读该围栏字段；全部围栏：颜色 / 不透明度取默认设置，HSV / 自定义色取第一块围栏
    // （「全部围栏」操作会把所有围栏写成同一个值，所以显示第一块即可保持一致）
    let (cur_color, cur_opacity, cur_hue, cur_sat, cur_bright, cur_custom, scope_label) = match chosen {
        Some(f) => (f.color, f.opacity, f.hue, f.sat, f.bright, f.custom, f.label.clone()),
        None => {
            let first = fences.first();
            (
                def_color,
                def_opacity,
                first.map_or(0.0, |f| f.hue),
                first.map_or(1.0, |f| f.sat),
                first.map_or(1.0, |f| f.bright),
                first.and_then(|f| f.custom),
                "全部围栏".to_string(),
            )
        }
    };
    let custom_base = cur_custom.unwrap_or(PALETTE[cur_color].1);
    let base = appearance::adjust_color(custom_base, cur_hue, cur_sat, cur_bright);
    let hue_deg = cur_hue.round() as i32;
    let sat_pct = (cur_sat * 100.0).round() as i32;
    let bright_pct = (cur_bright * 100.0).round() as i32;
    let pct = (cur_opacity * 100.0).round() as i32;

    // ================================================================ 左列：应用范围与外观
    let (cx, cw) = (260, 432);
    card(st, hdc, cx, 112, cw, 526, "应用范围与外观");

    // 应用范围
    text(
        hdc,
        "应用到",
        st.srect(284, 158, 58, 28),
        st.s(13),
        true,
        th.text_dim,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    let mut chip_x = 346;
    chip(st, hdc, chip_x, 156, 88, 32, "全部围栏", target.is_none(), Act::Target(u32::MAX));
    chip_x += 96;
    for f in fences.iter().take(6) {
        let label = truncate_label(&f.label, 7);
        let w = (text_w(hdc, &label, st.s(13), true) / st.scale.max(0.1) as i32 + 32).clamp(58, 94);
        if chip_x + w > 668 {
            break;
        }
        chip(st, hdc, chip_x, 156, w, 32, &label, target == Some(f.id), Act::Target(f.id));
        chip_x += w + 8;
    }

    // 背景颜色（预设色块 + 自定义颜色）
    text(
        hdc,
        "背景颜色",
        st.srect(284, 198, 200, 20),
        st.s(13),
        true,
        th.text_dim,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    for (i, (name, col)) in PALETTE.iter().enumerate() {
        let sx = 284 + i as i32 * 62;
        let r = st.srect(sx, 224, 44, 44);
        let act = Act::Color(i);
        let selected = cur_custom.is_none() && i == cur_color;
        let hov = hovered(st, act);
        let outer = if selected {
            th.accent
        } else if hov {
            [110, 122, 144]
        } else {
            [56, 63, 76]
        };
        fill_round(hdc, r, st.s(10), outer, None);
        let inset = if selected { 3 } else { 2 };
        let inner = RECT {
            left: r.left + st.s(inset),
            top: r.top + st.s(inset),
            right: r.right - st.s(inset),
            bottom: r.bottom - st.s(inset),
        };
        fill_round(hdc, inner, st.s(10 - inset), *col, None);
        let nr = st.srect(sx - 8, 270, 60, 18);
        text(
            hdc,
            name,
            nr,
            st.s(11),
            selected,
            if selected { th.text } else { th.text_dim },
            flags(DT_CENTER, DT_SINGLELINE, DT_VCENTER),
        );
        // 命中范围包含色块与名称
        push_hit(st, st.srect(sx - 6, 218, 56, 74), act);
    }
    button(st, hdc, 284, 300, 148, 32, "自定义颜色…", false, true, Act::Button(ButtonId::PickCustomColor));
    button(st, hdc, 440, 300, 148, 32, "恢复预设颜色", false, true, Act::Button(ButtonId::ResetColor));
    if let Some(c) = cur_custom {
        // 当前自定义色小色块指示
        fill_round(hdc, st.srect(602, 308, 24, 24), st.s(7), c, Some(th.card_border));
        fill_round(hdc, st.srect(608, 314, 12, 12), st.s(4), c, None);
    }

    // 四个滑杆：不透明度 / 色相 / 饱和度 / 亮度
    st.opacity_track = slider_row(
        st,
        hdc,
        342,
        "不透明度",
        &format!("{pct}%"),
        ((cur_opacity - 0.25) / 0.75).clamp(0.0, 1.0),
        SliderKind::Opacity,
    );
    let hue_txt = if hue_deg > 0 {
        format!("+{hue_deg}°")
    } else {
        format!("{hue_deg}°")
    };
    st.hue_track = slider_row(
        st,
        hdc,
        398,
        "色相偏移",
        &hue_txt,
        ((cur_hue + 180.0) / 360.0).clamp(0.0, 1.0),
        SliderKind::Hue,
    );
    st.sat_track = slider_row(
        st,
        hdc,
        454,
        "饱和度",
        &format!("{sat_pct}%"),
        (cur_sat / 2.0).clamp(0.0, 1.0),
        SliderKind::Saturation,
    );
    st.bright_track = slider_row(
        st,
        hdc,
        510,
        "亮度",
        &format!("{bright_pct}%"),
        (cur_bright / 2.0).clamp(0.0, 1.0),
        SliderKind::Brightness,
    );

    text(
        hdc,
        "拖动滑杆时实时预览，松开写盘；色相 ±180°，饱和度 / 亮度 0%–200%。",
        st.srect(284, 578, 390, 18),
        st.s(11),
        false,
        th.text_muted,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    text(
        hdc,
        "「全部围栏」会同时修改所有现有围栏；新建围栏使用默认颜色与不透明度。",
        st.srect(284, 600, 390, 18),
        st.s(11),
        false,
        th.text_muted,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );

    // ================================================================ 右列上：实时预览
    card(st, hdc, 716, 112, 232, 214, "实时预览");
    let prev = st.srect(740, 152, 184, 96);
    let wall = [42u8, 72, 104];
    let bg_wall = if mica { appearance::mica_blend(wall, crate::platform::theme::system_accent()) } else { wall };
    fill_round(hdc, prev, st.s(8), bg_wall, Some([56, 82, 112]));
    let panel = RECT {
        left: prev.left + st.s(8),
        top: prev.top + st.s(6),
        right: prev.right - st.s(8),
        bottom: prev.bottom - st.s(6),
    };
    let a = cur_opacity.clamp(0.25, 1.0);
    let blend_bg = |c: [u8; 3]| -> [u8; 3] {
        [
            (c[0] as f32 * a + bg_wall[0] as f32 * (1.0 - a)).round() as u8,
            (c[1] as f32 * a + bg_wall[1] as f32 * (1.0 - a)).round() as u8,
            (c[2] as f32 * a + bg_wall[2] as f32 * (1.0 - a)).round() as u8,
        ]
    };
    let mixed = blend_bg(base);
    let title_mix = blend_bg(appearance::title_base(base));
    fill_round(hdc, panel, st.s(4), mixed, None);
    let title_h = st.s(24);
    let title_r = RECT {
        left: panel.left + st.s(2),
        top: panel.top + st.s(2),
        right: panel.right - st.s(2),
        bottom: panel.top + title_h,
    };
    fill_round(hdc, title_r, st.s(3), title_mix, None);
    let name = match target {
        Some(_) => scope_label.clone(),
        None => "围栏预览".to_string(),
    };
    text(
        hdc,
        &name,
        title_r,
        st.s(11),
        true,
        [242, 245, 249],
        flags(DT_CENTER, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
    // 三个示意图标格；开启图标着色 / Chameleon 时先画一层与真实围栏同色的圆角底板
    let iw = st.s(30);
    let ih = st.s(30);
    let plate_color = if icon_tinting || chameleon {
        let pc = if chameleon {
            appearance::chameleon_mix(base, [176, 198, 228])
        } else {
            base
        };
        let al = if chameleon { 0.30 } else { 0.22 };
        Some([
            (mixed[0] as f32 * (1.0 - al) + pc[0] as f32 * al).round() as u8,
            (mixed[1] as f32 * (1.0 - al) + pc[1] as f32 * al).round() as u8,
            (mixed[2] as f32 * (1.0 - al) + pc[2] as f32 * al).round() as u8,
        ])
    } else {
        None
    };
    for i in 0..3 {
        let ix = panel.left + st.s(20 + i * 52);
        let iy = panel.top + title_h + st.s(10);
        if let Some(pc) = plate_color {
            let pr = RECT {
                left: ix - st.s(6),
                top: iy - st.s(4),
                right: ix + iw + st.s(6),
                bottom: iy + ih + st.s(10),
            };
            fill_round(hdc, pr, st.s(8), pc, None);
        }
        let r = RECT { left: ix, top: iy, right: ix + iw, bottom: iy + ih };
        fill_round(hdc, r, st.s(7), [255, 255, 255], None);
        let ir = RECT {
            left: r.left + st.s(7),
            top: r.top + st.s(6),
            right: r.right - st.s(7),
            bottom: r.bottom - st.s(9),
        };
        fill_round(hdc, ir, st.s(3), [96, 150, 220], None);
    }
    text(
        hdc,
        &format!("范围：{scope_label}"),
        st.srect(740, 256, 184, 20),
        st.s(12),
        true,
        th.text,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
    let color_name = match cur_custom {
        Some(c) => format!("自定义 #{:02X}{:02X}{:02X}", c[0], c[1], c[2]),
        None => PALETTE[cur_color].0.to_string(),
    };
    text(
        hdc,
        &format!("颜色：{color_name}"),
        st.srect(740, 278, 184, 20),
        st.s(12),
        false,
        th.text_dim,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
    text(
        hdc,
        &format!("不透明度：{pct}%"),
        st.srect(740, 300, 184, 20),
        st.s(12),
        false,
        th.text_dim,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );

    // ================================================================ 右列下：围栏列表（点击快速选中）
    card(st, hdc, 716, 338, 232, 300, "围栏列表");
    if fences.is_empty() {
        text(
            hdc,
            "还没有围栏。新建围栏后这里会列出每个围栏，点击即可快速选中并调整外观。",
            st.srect(740, 388, 184, 60),
            st.s(12),
            false,
            th.text_dim,
            flags(DT_LEFT, DT_WORDBREAK, DT_NOPREFIX),
        );
        return;
    }
    for (i, f) in fences.iter().take(5).enumerate() {
        let y = 384 + i as i32 * 46;
        let r = st.srect(732, y, 200, 38);
        let act = Act::Target(f.id);
        let selected = target == Some(f.id);
        let hov = hovered(st, act);
        let (fill, border) = if selected {
            (th.accent_soft, Some(th.accent))
        } else if hov {
            (th.row_hover, Some(th.chip_hover_border))
        } else {
            (th.row_bg, Some(th.row_border))
        };
        fill_round(hdc, r, st.s(7), fill, border);
        let sw = f.custom.unwrap_or(PALETTE[f.color].1);
        fill_round(
            hdc,
            RECT {
                left: r.left + st.s(10),
                top: (r.top + r.bottom) / 2 - st.s(7),
                right: r.left + st.s(24),
                bottom: (r.top + r.bottom) / 2 + st.s(7),
            },
            st.s(4),
            sw,
            Some(th.card_border),
        );
        text(
            hdc,
            &f.label,
            RECT { left: r.left + st.s(32), top: r.top, right: r.right - st.s(46), bottom: r.bottom },
            st.s(12),
            selected,
            if selected { th.text } else { th.text_soft },
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
        );
        text(
            hdc,
            &format!("{}%", (f.opacity * 100.0).round() as i32),
            RECT { left: r.right - st.s(46), top: r.top, right: r.right - st.s(8), bottom: r.bottom },
            st.s(11),
            false,
            if selected { th.accent_text } else { th.text_muted },
            flags(DT_RIGHT, DT_SINGLELINE, DT_VCENTER),
        );
        push_hit(st, r, act);
    }
    let hint = if fences.len() > 5 {
        format!("还有 {} 个围栏未列出", fences.len() - 5)
    } else {
        "点击快速选中该围栏".to_string()
    };
    text(
        hdc,
        &hint,
        st.srect(740, 612, 184, 18),
        st.s(11),
        false,
        th.text_muted,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
}
