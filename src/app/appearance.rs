//! 外观增强纯逻辑：自定义色 + 色相 / 饱和度 / 亮度 → 有效底色、图标着色底板格子、
//! Chameleon 壁纸混色、Mica 云母背景变换。绘制层 / 设置页 / 渲染缓存键共用，全部无副作用。

use super::CELL_PAD_TOP;
use crate::config::FenceConfig;
use crate::wallpaper::Wallpaper;

/// 图标着色底板（围栏局部坐标，未含围栏屏幕原点）
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct TintPlate {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub color: [u8; 3],
    /// 叠在面板上的不透明度（低透明度，图标仍由 Explorer 画在上面）
    pub alpha: f32,
    pub radius: f32,
}

/// RGB（0..=255）→ HSV：h ∈ [0,360)，s ∈ [0,1]，v ∈ [0,1]
pub fn rgb_to_hsv(rgb: [u8; 3]) -> (f32, f32, f32) {
    let r = rgb[0] as f32 / 255.0;
    let g = rgb[1] as f32 / 255.0;
    let b = rgb[2] as f32 / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let h = if d <= f32::EPSILON {
        0.0
    } else if max == r {
        60.0 * (((g - b) / d) % 6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    let h = if h < 0.0 { h + 360.0 } else { h };
    let s = if max <= f32::EPSILON { 0.0 } else { d / max };
    (h, s, max)
}

/// HSV → RGB（h 任意角度，s / v 夹到 0..=1）
pub fn hsv_to_rgb(h: f32, s: f32, v: f32) -> [u8; 3] {
    let h = h.rem_euclid(360.0);
    let s = s.clamp(0.0, 1.0);
    let v = v.clamp(0.0, 1.0);
    let c = v * s;
    let hp = h / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r1, g1, b1) = match hp as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    let to = |f: f32| (f * 255.0).round().clamp(0.0, 255.0) as u8;
    [to(r1 + m), to(g1 + m), to(b1 + m)]
}

/// 对底色应用色相旋转（度）/ 饱和度系数 / 亮度系数。0 偏移时原样返回（保证零回归）。
pub fn adjust_color(base: [u8; 3], hue_shift: f32, saturation: f32, brightness: f32) -> [u8; 3] {
    let hs = if hue_shift.is_finite() { hue_shift } else { 0.0 };
    let sat = if saturation.is_finite() { saturation.clamp(0.0, 2.0) } else { 1.0 };
    let bri = if brightness.is_finite() { brightness.clamp(0.0, 2.0) } else { 1.0 };
    if hs == 0.0 && sat == 1.0 && bri == 1.0 {
        return base;
    }
    let (h, s, v) = rgb_to_hsv(base);
    let h2 = (h + hs).rem_euclid(360.0);
    let s2 = (s * sat).clamp(0.0, 1.0);
    let v2 = (v * bri).clamp(0.0, 1.0);
    hsv_to_rgb(h2, s2, v2)
}

/// 围栏有效底色：自定义颜色优先，其次预设色，再做 HSV 调整
pub fn effective_base(cfg: &FenceConfig) -> [u8; 3] {
    let base = cfg.custom_color.unwrap_or_else(|| cfg.palette().1);
    adjust_color(base, cfg.hue_shift, cfg.saturation, cfg.brightness)
}

/// 标题栏底色：与面板同色系更深一档（0.55 倍），沿用原逻辑
pub fn title_base(base: [u8; 3]) -> [u8; 3] {
    [
        (base[0] as f32 * 0.55) as u8,
        (base[1] as f32 * 0.55) as u8,
        (base[2] as f32 * 0.55) as u8,
    ]
}

/// 图标在桌面上实际绘制的可视宽度（与 app::geometry 的 60/76 换算保持一致）
pub fn icon_visual_w(desktop_cell_w: i32) -> i32 {
    (((desktop_cell_w.max(1) as f32) * (60.0 / 76.0)).round() as i32).max(1)
}

/// 图标本体水平中心相对项坐标（`icon_cell_positions` 给的格子左上角）的偏移。
/// Explorer 的项坐标是 48px（100% DPI）图标盒左上角，图标图片与标签都以 `项坐标 + 24` 为
/// 水平中心（不是可视宽 60 的中点 +30，那会偏右 6px）；随 DPI 按可视宽等比缩放。
pub fn icon_center_offset(visual_w: i32) -> i32 {
    (((visual_w.max(1) as f32) * 0.4).round() as i32).max(1)
}

/// Explorer 项在屏幕上的水平真实命中/选中框 `[x0, x1)`：
/// - `item_x` 是项坐标（48px 图标盒左上角）；
/// - 框以图标中心 `item_x + icon_center_offset(vw)` 居中，宽 = 桌面网格列宽 `desktop_cell_w`
///   （100% DPI：76px → 项坐标 -14 .. +62，正好落在原桌面网格单元内）。
///
/// 不能直接拿 `[item_x, item_x + cell_w)` 当命中框：那会整体右偏约 `(cell_w - 48)/2`
/// （100% DPI 14px），左侧标签/图标边缘漏命中、右侧一截空白又盖到邻格。
pub fn icon_item_x_range(item_x: i32, desktop_cell_w: i32, visual_w: i32) -> (i32, i32) {
    let w = desktop_cell_w.max(1);
    let cx = item_x + icon_center_offset(visual_w);
    (cx - w / 2, cx + w - w / 2)
}

/// 图标本体中心（屏幕坐标）：项坐标 + `icon_center_offset`（100% DPI 为 +24，横纵同值，
/// 因为 48px 图标盒在 60×76 的可视/网格换算下中心偏移一致）。
pub fn icon_center(item_x: i32, item_y: i32, visual_w: i32) -> (i32, i32) {
    let off = icon_center_offset(visual_w);
    (item_x + off, item_y + off)
}

/// 图标网格原点（围栏局部 x）：按整排图标的**实际可视范围**水平居中，左右留白相等。
/// 项坐标是 Explorer 图标盒左上角，可视内容中心在 `icon_center_offset(vw)`（100% DPI 为 +24），
/// 而不是 `vw/2`（+30）：可视范围是 `[cell_x + cx - vw/2, cell_x + cx + vw - vw/2]`。
/// 直接拿 `(fence_w - span)/2` 当网格原点会把整排往左偏 `vw/2 - cx`（100% DPI 6px），
/// 左边贴得近、右边空一截；这里把该偏移补回去。
pub fn grid_left_offset(fence_w: i32, cols: i32, cell_w: i32, visual_w: i32) -> i32 {
    let vw = visual_w.max(1);
    let span = (cols.max(1) - 1) * cell_w.max(1) + vw;
    let margin = (fence_w - span).max(0) / 2;
    margin + vw / 2 - icon_center_offset(vw)
}

/// 每颗归属图标着色底板的几何（围栏局部坐标），与 `icon_cell_positions` 同一套网格布局。
/// 返回 (x, y, w, h)：底板比图标可视盒略宽、占满一格高度并留间隙，圆角矩形托住图标 + 标签。
pub fn tint_plate_rects(cfg: &FenceConfig, cell_w: i32, cell_h: i32, visual_w: i32) -> Vec<(i32, i32, i32, i32)> {
    let cw = cell_w.max(1);
    let ch = cell_h.max(1);
    let vw = visual_w.max(1);
    let icon_cx = icon_center_offset(vw);
    // 与 icon_cell_positions 同一套溢出滚动几何：只给当前可见行画底板，滚出可见区的行不画
    let (cols, total_rows, vis_rows, _max_scroll) = super::scroll_metrics(cfg, cw, ch);
    let scroll = super::clamp_scroll_row(cfg.scroll_row, total_rows, vis_rows);
    let gx = grid_left_offset(cfg.w, cols, cw, vw);
    let top = cfg.content_top_offset() + CELL_PAD_TOP;
    let pw = (vw + 16).min(cw.saturating_sub(2)).max(1).min(cfg.w.max(1));
    let ph = (ch - 8).max(1).min(cfg.h.max(1));
    let mut out = Vec::with_capacity(cfg.icons.len());
    for k in 0..cfg.icons.len() {
        let k = k as i32;
        let col = k % cols;
        let row = k / cols;
        if row < scroll || row >= scroll + vis_rows {
            continue;
        }
        let cx = (gx + col * cw + icon_cx - pw / 2).clamp(0, (cfg.w - pw).max(0));
        let cy = (top + (row - scroll) * ch + (ch - ph) / 2).clamp(0, (cfg.h - ph).max(0));
        out.push((cx, cy, pw, ph));
    }
    out
}

/// 采样壁纸在 (cx, cy) 周围 3×3 个点的平均色（屏幕坐标）
pub fn sample_wall_avg(wall: &Wallpaper, cx: i32, cy: i32, rad: i32) -> [u8; 3] {
    let r = rad.max(1);
    let (mut sr, mut sg, mut sb, mut n) = (0u32, 0u32, 0u32, 0u32);
    for dy in [-r, 0, r] {
        for dx in [-r, 0, r] {
            let p = wall.at(cx + dx, cy + dy);
            sr += (p >> 16) & 0xFF;
            sg += (p >> 8) & 0xFF;
            sb += p & 0xFF;
            n += 1;
        }
    }
    [(sr / n) as u8, (sg / n) as u8, (sb / n) as u8]
}

/// Chameleon 混色：60% 壁纸采样色 + 40% 围栏有效底色
pub fn chameleon_mix(base: [u8; 3], wall: [u8; 3]) -> [u8; 3] {
    let mix = |b: u8, w: u8| -> u8 {
        ((b as f32 * 0.4) + (w as f32 * 0.6)).round().clamp(0.0, 255.0) as u8
    };
    [mix(base[0], wall[0]), mix(base[1], wall[1]), mix(base[2], wall[2])]
}

/// 生成围栏的图标着色底板列表：
/// - 两个开关都关：返回空（像素路径与旧版完全一致）；
/// - 仅 icon_tinting：低透明度围栏有效底色底板；
/// - chameleon：底板取该格中心位置的壁纸平均色并与围栏色混合（无壁纸时退回围栏色）。
pub fn build_tint_plates(
    cfg: &FenceConfig,
    icon_tinting: bool,
    chameleon: bool,
    fence_cell_w: i32,
    fence_cell_h: i32,
    desktop_cell_w: i32,
    wallpaper: Option<&Wallpaper>,
) -> Vec<TintPlate> {
    if !icon_tinting && !chameleon {
        return Vec::new();
    }
    let base = effective_base(cfg);
    let vw = icon_visual_w(desktop_cell_w);
    let rects = tint_plate_rects(cfg, fence_cell_w, fence_cell_h, vw);
    rects
        .into_iter()
        .map(|(x, y, w, h)| {
            let (color, alpha) = if chameleon {
                let wall = match wallpaper {
                    Some(wp) => {
                        let cx = cfg.x + x + w / 2;
                        let cy = cfg.y + y + h / 2;
                        let rad = (w.min(h) / 3).max(6);
                        sample_wall_avg(wp, cx, cy, rad)
                    }
                    None => base,
                };
                (chameleon_mix(base, wall), 0.30)
            } else {
                (base, 0.22)
            };
            TintPlate { x, y, w, h, color, alpha, radius: 12.0 }
        })
        .collect()
}

/// 底板列表指纹（渲染帧 / 主体合成缓存键用）：颜色、位置、透明度任一变化都会失效
pub fn tint_signature(plates: &[TintPlate]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |v: u64| {
        h ^= v;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    };
    mix(plates.len() as u64);
    for p in plates {
        mix(p.x as u32 as u64);
        mix(p.y as u32 as u64);
        mix(p.w as u32 as u64);
        mix(p.h as u32 as u64);
        mix(p.color[0] as u64 | (p.color[1] as u64) << 8 | (p.color[2] as u64) << 16);
        mix(p.alpha.to_bits() as u64);
        mix(p.radius.to_bits() as u64);
    }
    h
}

/// Mica 云母背景变换：先对模糊壁纸采样去饱和（保留 45% 饱和度），再略提亮并向
/// Windows 强调色偏移 38%，让面板底呈现 Win11 Mica 那种「壁纸色调 + 系统主题色」的雾面质感。
/// 面板本身的透明度不变，强调色只透过原来的半透明底轻微透出。
pub fn mica_blend(bg: [u8; 3], tint: [u8; 3]) -> [u8; 3] {
    let luma = 0.2126 * bg[0] as f32 + 0.7152 * bg[1] as f32 + 0.0722 * bg[2] as f32;
    let ch = |c: u8, t: u8| -> u8 {
        let ds = luma + (c as f32 - luma) * 0.45;
        let lifted = (ds * 1.18).min(255.0);
        (lifted * 0.62 + t as f32 * 0.38).round().clamp(0.0, 255.0) as u8
    };
    [ch(bg[0], tint[0]), ch(bg[1], tint[1]), ch(bg[2], tint[2])]
}

/// 当前 Windows 强调色（Mica 色调）：优先 DWM 取色（随系统强调色变化实时生效），
/// 失败时退回注册表 AccentColor / ColorizationColor，再失败用默认蓝。
pub fn system_accent() -> [u8; 3] {
    use windows::core::BOOL;
    use windows::Win32::Graphics::Dwm::DwmGetColorizationColor;
    let mut c = 0u32;
    let mut opaque = BOOL(0);
    if unsafe { DwmGetColorizationColor(&mut c, &mut opaque) }.is_ok() && (c & 0x00FF_FFFF) != 0 {
        return [((c >> 16) & 0xFF) as u8, ((c >> 8) & 0xFF) as u8, (c & 0xFF) as u8];
    }
    use std::sync::OnceLock;
    static FALLBACK: OnceLock<[u8; 3]> = OnceLock::new();
    *FALLBACK.get_or_init(|| {
        use winreg::RegKey;
        use winreg::enums::HKEY_CURRENT_USER;
        if let Ok(k) = RegKey::predef(HKEY_CURRENT_USER).open_subkey("Software\\Microsoft\\Windows\\DWM") {
            if let Ok(v) = k.get_value::<u32, _>("AccentColor") {
                // 0xAABBGGRR
                return [(v & 0xFF) as u8, ((v >> 8) & 0xFF) as u8, ((v >> 16) & 0xFF) as u8];
            }
            if let Ok(v) = k.get_value::<u32, _>("ColorizationColor") {
                // 0xAARRGGBB
                return [((v >> 16) & 0xFF) as u8, ((v >> 8) & 0xFF) as u8, (v & 0xFF) as u8];
            }
        }
        [72, 148, 255]
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PALETTE;

    fn fence(icons: usize) -> FenceConfig {
        FenceConfig {
            w: 324,
            h: 260,
            icons: (0..icons).map(|i| format!("i{i}")).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn zero_adjust_keeps_color_exactly() {
        for &(_, c) in PALETTE {
            assert_eq!(adjust_color(c, 0.0, 1.0, 1.0), c);
        }
        assert_eq!(adjust_color([200, 31, 7], 0.0, 1.0, 1.0), [200, 31, 7]);
        // 0 偏移时 effective_base 也必须与预设色完全一致
        assert_eq!(effective_base(&fence(0)), PALETTE[0].1);
    }

    #[test]
    fn hue_rotation_turns_primaries() {
        let g = adjust_color([255, 0, 0], 120.0, 1.0, 1.0);
        assert!(g[1] > 250 && g[0] < 5 && g[2] < 5, "got {g:?}");
        let b = adjust_color([255, 0, 0], -120.0, 1.0, 1.0);
        assert!(b[2] > 250 && b[0] < 5 && b[1] < 5, "got {b:?}");
        // 旋转 180° 红 → 青
        let c = adjust_color([255, 0, 0], 180.0, 1.0, 1.0);
        assert!(c[0] < 5 && c[1] > 250 && c[2] > 250, "got {c:?}");
    }

    #[test]
    fn saturation_and_brightness_boundaries() {
        let gray = adjust_color([200, 40, 40], 0.0, 0.0, 1.0);
        assert!(gray[0] == gray[1] && gray[1] == gray[2], "sat 0 should be gray: {gray:?}");
        assert_eq!(adjust_color([200, 120, 80], 0.0, 1.0, 0.0), [0, 0, 0]);
        let bright = adjust_color([100, 60, 30], 0.0, 1.0, 2.0);
        assert!(bright[0] > 190, "got {bright:?}");
        assert_eq!(adjust_color([255, 255, 255], 0.0, 2.0, 2.0), [255, 255, 255]);
        let sat2 = adjust_color([120, 80, 80], 0.0, 2.0, 1.0);
        assert!(sat2[0] >= 120 && sat2[1] < 80, "got {sat2:?}");
        // 非有限输入按中性值处理，不 panic
        assert_eq!(adjust_color([1, 2, 3], f32::NAN, f32::NAN, f32::INFINITY), [1, 2, 3]);
    }

    #[test]
    fn effective_base_prefers_custom_color_and_title_is_darker() {
        let mut f = fence(0);
        f.custom_color = Some([200, 100, 50]);
        assert_eq!(effective_base(&f), [200, 100, 50]);
        f.saturation = 0.0;
        let g = effective_base(&f);
        assert!(g[0] == g[1] && g[1] == g[2], "got {g:?}");
        assert_eq!(title_base([100, 200, 50]), [55, 110, 27]);
    }

    #[test]
    fn tint_plates_follow_icon_grid_and_flags() {
        let f = fence(5);
        // 两个开关都关：零底板（像素路径与旧版完全一致）
        assert!(build_tint_plates(&f, false, false, 91, 91, 76, None).is_empty());
        assert!(build_tint_plates(&fence(0), true, true, 91, 91, 76, None).is_empty());
        let plates = build_tint_plates(&f, true, false, 91, 91, 76, None);
        assert_eq!(plates.len(), 5);
        assert_eq!(icon_visual_w(76), 60);
        let rects = tint_plate_rects(&f, 91, 91, 60);
        assert_eq!(rects.len(), 5);
        // 3 列布局：第 0 颗与第 3 颗同列、下一行
        let (x0, y0, _, _) = rects[0];
        let (x3, y3, _, _) = rects[3];
        assert_eq!(x0, x3);
        assert_eq!(y3 - y0, 91);
        for (x, y, w, h) in rects {
            assert!(
                x >= 0 && y >= 0 && x + w <= f.w && y + h <= f.h,
                "plate out of fence: {:?}",
                (x, y, w, h)
            );
        }
        // 仅图标着色：底板用围栏有效底色
        assert!(plates.iter().all(|p| p.color == effective_base(&f)));
        // 签名对颜色变化敏感
        let sig = tint_signature(&plates);
        let mut changed = plates.clone();
        changed[0].color[0] ^= 0x40;
        assert_ne!(sig, tint_signature(&changed));
    }

    #[test]
    fn chameleon_mixes_wall_color_and_changes_signature() {
        let base = [16, 29, 40];
        let wall = [200, 150, 100];
        let mixed = chameleon_mix(base, wall);
        assert_ne!(mixed, base);
        assert_eq!(chameleon_mix(base, base), base);
        assert_eq!(mixed[0], (16.0f32 * 0.4 + 200.0f32 * 0.6).round() as u8);
        assert_eq!(mixed[1], (29.0f32 * 0.4 + 150.0f32 * 0.6).round() as u8);
        assert_eq!(mixed[2], (40.0f32 * 0.4 + 100.0f32 * 0.6).round() as u8);
        // 无壁纸时 Chameleon 底板退回围栏底色，仍生成底板
        let f = fence(3);
        let plates = build_tint_plates(&f, false, true, 91, 91, 76, None);
        assert_eq!(plates.len(), 3);
        assert!(plates.iter().all(|p| p.color == base));
    }

    #[test]
    fn mica_blend_desaturates_and_follows_tint() {
        let bg = [220, 40, 30];
        let m1 = mica_blend(bg, [72, 148, 255]);
        let m2 = mica_blend(bg, [255, 140, 60]);
        assert_ne!(m1, m2, "强调色变化必须反映到 Mica 背景");
        assert!(
            (m1[0] as i32 - m1[2] as i32).abs() < (bg[0] as i32 - bg[2] as i32).abs(),
            "Mica 应降低饱和度: {m1:?}"
        );
        let lo = mica_blend([0, 0, 0], [255, 255, 255]);
        let hi = mica_blend([255, 255, 255], [0, 0, 0]);
        assert!(lo[0] < hi[0], "暗背景应保持比亮背景暗: {lo:?} vs {hi:?}");
        // 输出始终在 0..=255（u8 天然不越界，这里再核对结果不等于原图，确实发生了变换）
        assert_ne!(m1, bg);
    }

    #[test]
    fn grid_centering_and_hit_ranges_match_icon_visual_box() {
        // 可视内容整体居中：左右留白相等（±1px 取整误差）
        for w in [324, 360, 420, 600] {
            let (cell_w, vw) = (76, 60);
            let cols = ((w - 2 * super::super::CELL_PAD_X) / cell_w).max(1);
            let offset = grid_left_offset(w, cols, cell_w, vw);
            let cx = icon_center_offset(vw);
            let left = offset + cx - vw / 2;
            let span = (cols - 1) * cell_w + vw;
            let right = w - (left + span);
            assert!((left - right).abs() <= 1, "w={w} cols={cols} left={left} right={right}");
            // 真实命中框以图标中心居中，宽度恰好等于桌面列宽
            let (x0, x1) = icon_item_x_range(offset, cell_w, vw);
            assert_eq!(x1 - x0, cell_w);
            let center = offset + icon_center_offset(vw);
            assert!((center - x0) == cell_w / 2 || (x1 - center) == cell_w / 2);
        }
        // 极端过窄围栏不应产生越出面板右侧的底板
        let mut tiny = fence(3);
        tiny.w = crate::config::MIN_W;
        tiny.scroll_row = 99;
        let rects = tint_plate_rects(&tiny, 91, 91, 60);
        assert!(rects.iter().all(|&(x, y, w, h)| x >= 0 && y >= 0 && x + w <= tiny.w && y + h <= tiny.h));
    }
}
