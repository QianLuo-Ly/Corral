use super::*;
use crate::app::appearance::{self, TintPlate};
use crate::config::{Settings, TITLE_CTRL_W};

/// 标题文字字号（与 `platform/rename.rs` 的标题编辑框字体一致）
pub const TITLE_FONT_PX: f32 = 15.0;
/// 空标题时的占位显示名（仅用于绘制；命中测试不把它当真实标题文字）
pub const TITLE_PLACEHOLDER: &str = "未命名围栏";

/// 标题实际可编辑的真实文字：去掉首尾空白；空标题返回 None（绘制时回退占位名）
pub fn drawn_title(title: &str) -> Option<&str> {
    let t = title.trim();
    if t.is_empty() { None } else { Some(t) }
}

/// 标题文字宽度：与 `draw_fence_decor` 共用同一字体 / 字号度量，保证命中区与绘制对齐
pub fn title_text_width(text: &str) -> f32 {
    match text::bold() {
        Some(font) => text::measure(text, TITLE_FONT_PX, font),
        // 极端无字体环境下按每字一个字号估算，至少仍能区分文字区与空白区
        None => text.chars().count() as f32 * TITLE_FONT_PX,
    }
}

/// 标题文字命中矩形（围栏局部坐标，与绘制位置一致）：水平居中于标题带，
/// 纵向覆盖整个标题带；左右悬停控件区（≡ / ×）让给 `HitKind::Title`。
/// 空标题没有真实文字（绘制的是占位名）→ 返回 None，整条标题栏按空白区处理。
pub fn title_text_hit_rect(cfg: &FenceConfig, disp_h: i32) -> Option<(i32, i32, i32, i32)> {
    let text = drawn_title(&cfg.title)?;
    let tw = title_text_width(text);
    let tx0 = ((cfg.w as f32 - tw) * 0.5).floor() as i32;
    let tx1 = ((cfg.w as f32 + tw) * 0.5).ceil() as i32;
    let x0 = tx0.max(TITLE_CTRL_W);
    let x1 = tx1.min(cfg.w - TITLE_CTRL_W);
    if x1 <= x0 {
        return None;
    }
    let title_top = if cfg.titlebar_at_bottom() { disp_h - TITLE_H } else { 0 };
    Some((x0, title_top, x1 - x0, TITLE_H))
}

pub fn render_fence(cfg: &FenceConfig, settings: &Settings) -> Frame {
    // 预览图（--shot）：没有实时壁纸与桌面网格，按默认格距生成着色底板，
    // Chameleon 无壁纸时自动退回围栏有效底色
    let plates = appearance::build_tint_plates(
        cfg,
        settings.icon_tinting,
        settings.chameleon,
        91,
        91,
        75,
        None,
    );
    render_fence_ex_with(cfg, true, None, false, &plates)
}

/// 只画面板主体（圆角 SDF + 标题栏底色 + 图标着色底板），不含标题文字与悬停控件。
/// 悬停控件 / 改名逐字刷新时只重画几十行标题带内容，主体像素直接复用这份缓存。
#[allow(dead_code)]
pub fn render_fence_base(cfg: &FenceConfig, height_override: Option<i32>) -> Frame {
    render_fence_base_ex(cfg, height_override, &[])
}

/// 同 `render_fence_base`，额外叠加图标着色 / Chameleon 底板（围栏局部坐标，低透明度圆角板，
/// 真实图标仍由 Explorer ListView 画在面板之上）。底板只画在图标内容区，不侵入标题带。
pub fn render_fence_base_ex(cfg: &FenceConfig, height_override: Option<i32>, plates: &[TintPlate]) -> Frame {
    let disp_h = height_override.unwrap_or_else(|| cfg.display_h()).max(TITLE_H);
    let win_w = (cfg.w + SHADOW_PAD * 2).max(1) as usize;
    let win_h = (disp_h + SHADOW_PAD * 2).max(1) as usize;
    let mut buf = vec![0u32; win_w * win_h];

    let fx = SHADOW_PAD as f32;
    let fy = SHADOW_PAD as f32;
    let fw = cfg.w as f32;
    let fh = disp_h as f32;
    // 有效底色：custom_color / 预设色经色相、饱和度、亮度调整后的结果
    let base = appearance::effective_base(cfg);
    let alpha = cfg.opacity.clamp(0.0, 1.0);

    // 标题栏在底部（贴顶自动 / 强制底部）时位于面板底部，其余位于顶部
    let title_bottom = cfg.titlebar_at_bottom();
    let title_top = if title_bottom { disp_h - TITLE_H } else { 0 };

    // 1. 面板本体：Fences 默认无描边/投影，磨砂壁纸在 composite_opaque 里合成。
    //    标题栏用同色系更深的一档（官方 "Darken Fence area title bars"），靠色深差区分主体，
    //    不加分隔线。两处各填一层，避免叠加导致透明度不一致。
    let title_base: [u8; 3] = appearance::title_base(base);
    let x0 = (fx - 1.0).floor().max(0.0) as usize;
    let y0 = (fy - 1.0).floor().max(0.0) as usize;
    let x1 = ((fx + fw + 1.0).ceil() as usize).min(win_w);
    let y1 = ((fy + fh + 1.0).ceil() as usize).min(win_h);
    let r_eff = RADIUS.min(fw * 0.5).min(fh * 0.5);
    // 圆角矩形内部（距边 >= 圆角半径）覆盖度恒为 1，直接整段填常量像素；
    // 只有四角与边条需要做 SDF 求值（对标 Fences 的磨砂面板，拖动时每帧都会重画）。
    let full_title = {
        let mut p = 0u32;
        over_pixel(&mut p, title_base, alpha);
        p
    };
    let full_body = {
        let mut p = 0u32;
        over_pixel(&mut p, base, alpha);
        p
    };
    for py in y0..y1 {
        let row = py * win_w;
        let in_title = (py as i32) >= (fy as i32 + title_top)
            && (py as i32) < (fy as i32 + title_top + TITLE_H);
        let fill = if in_title { title_base } else { base };
        let full_px = if in_title { full_title } else { full_body };
        let yc = py as f32 + 0.5;
        if yc >= fy + r_eff && yc <= fy + fh - r_eff {
            buf[row + x0..row + x1].fill(full_px);
            continue;
        }
        let xa = ((fx + r_eff - 0.5).ceil() as i64).clamp(x0 as i64, x1 as i64) as usize;
        let xb = ((fx + fw - r_eff - 0.5).floor() as i64).clamp(x0 as i64, x1 as i64) as usize;
        if xa < xb {
            for px in x0..xa {
                let d = sd_round_rect(px as f32 + 0.5, py as f32 + 0.5, fx, fy, fw, fh, r_eff);
                let a = cov(d) * alpha;
                if a > 0.0 {
                    over_pixel(&mut buf[row + px], fill, a);
                }
            }
            buf[row + xa..row + xb].fill(full_px);
            for px in xb..x1 {
                let d = sd_round_rect(px as f32 + 0.5, py as f32 + 0.5, fx, fy, fw, fh, r_eff);
                let a = cov(d) * alpha;
                if a > 0.0 {
                    over_pixel(&mut buf[row + px], fill, a);
                }
            }
        } else {
            for px in x0..x1 {
                let d = sd_round_rect(px as f32 + 0.5, py as f32 + 0.5, fx, fy, fw, fh, r_eff);
                let a = cov(d) * alpha;
                if a > 0.0 {
                    over_pixel(&mut buf[row + px], fill, a);
                }
            }
        }
    }

    // 2. 图标着色 / Chameleon 底板：只在图标内容区（标题带之外）叠加柔和圆角色板，
    //    折叠 / 卷帘动画时随可见内容区一起裁剪，不会画到标题条上。
    if !plates.is_empty() {
        let content_top = if title_bottom { 0usize } else { (TITLE_H + SHADOW_PAD).max(0) as usize };
        let content_bottom = if title_bottom {
            ((title_top + SHADOW_PAD).max(0)) as usize
        } else {
            win_h
        };
        for p in plates {
            paint_tint_plate(&mut buf, win_w, win_h, p, content_top, content_bottom);
        }
    }

    Frame { w: win_w, h: win_h, data: buf }
}

/// 在预乘缓冲上画一块圆角着色底板（限制在 [clip_top, clip_bottom) 行内）
fn paint_tint_plate(buf: &mut [u32], bw: usize, bh: usize, p: &TintPlate, clip_top: usize, clip_bottom: usize) {
    if p.w <= 0 || p.h <= 0 || p.alpha <= 0.0 {
        return;
    }
    let (x, y, w, h) = (p.x as f32, p.y as f32, p.w as f32, p.h as f32);
    let y0 = ((p.y - 1).max(0) as usize).max(clip_top);
    let y1 = ((p.y + p.h + 2).max(0) as usize).min(bh).min(clip_bottom);
    let x0 = (p.x - 1).max(0) as usize;
    let x1 = ((p.x + p.w + 2).max(0) as usize).min(bw);
    if y0 >= y1 || x0 >= x1 {
        return;
    }
    for py in y0..y1 {
        for px in x0..x1 {
            let d = sd_round_rect(px as f32 + 0.5, py as f32 + 0.5, x, y, w, h, p.radius);
            let a = (0.5 - d).clamp(0.0, 1.0) * p.alpha;
            if a > 0.0 {
                over_pixel(&mut buf[py * bw + px], p.color, a);
            }
        }
    }
}

/// 把标题文字与悬停控件叠到已经画好主体（`render_fence_base`）的帧上
pub fn draw_fence_decor(
    buf: &mut [u32],
    win_w: usize,
    win_h: usize,
    cfg: &FenceConfig,
    show_title: bool,
    height_override: Option<i32>,
    show_controls: bool,
) {
    let disp_h = height_override.unwrap_or_else(|| cfg.display_h()).max(TITLE_H);
    let fx = SHADOW_PAD as f32;
    let fy = SHADOW_PAD as f32;
    let fw = cfg.w as f32;
    let title_top = if cfg.titlebar_at_bottom() { disp_h - TITLE_H } else { 0 };
    if show_title {
        // 2. 标题：水平居中、白色粗体（空标题显示淡一点的占位名）
        let (title, empty) = match drawn_title(&cfg.title) {
            Some(t) => (t, false),
            None => (TITLE_PLACEHOLDER, true),
        };
        let title_alpha = if empty { 0.5 } else { 0.97 };
        if let Some(font) = text::bold() {
            let px = TITLE_FONT_PX;
            let tw = text::measure(title, px, font);
            let tx = fx + (fw - tw) * 0.5;
            // draw_text 的 y 是字形视觉垂直中心：贴顶围栏标题栏随面板下沿移动
            let ty = fy + title_top as f32 + TITLE_H as f32 * 0.5;
            text::draw_text(buf, win_w, win_h, tx, ty + 1.0, title, px, [0, 0, 0], 0.28, font);
            text::draw_text(buf, win_w, win_h, tx, ty, title, px, [242, 245, 249], title_alpha, font);
        }
    }

    // 3. Fences 标题栏控件：悬停时左端三横线菜单、右端关闭 X
    if show_controls && show_title {
        draw_title_controls(buf, win_w, win_h, cfg, height_override);
    }
}

/// 标题栏悬停控件（左端 ≡ 菜单、右端 × 关闭）：绘制与标签条共用同一套位置
fn draw_title_controls(
    buf: &mut [u32],
    win_w: usize,
    win_h: usize,
    cfg: &FenceConfig,
    height_override: Option<i32>,
) {
    let disp_h = height_override.unwrap_or_else(|| cfg.display_h()).max(TITLE_H);
    let fx = SHADOW_PAD as f32;
    let fy = SHADOW_PAD as f32;
    let fw = cfg.w as f32;
    let title_top = if cfg.titlebar_at_bottom() { disp_h - TITLE_H } else { 0 };
    let cy = (fy + title_top as f32 + TITLE_H as f32 * 0.5).round() as i32;
    let c = [206, 216, 228];
    let a = 0.72;
    let left = fx.round() as i32 + 9;
    for i in 0..3 {
        let y = cy - 4 + i * 4;
        draw_line(buf, win_w, win_h, left, y, left + 12, y, c, a);
    }
    let right = (fx + fw).round() as i32 - 19;
    draw_line(buf, win_w, win_h, right, cy - 5, right + 10, cy + 5, c, a);
    draw_line(buf, win_w, win_h, right + 10, cy - 5, right, cy + 5, c, a);
}

/// 在标题带上画标签条（Tab 组激活成员）：标签横向排列；激活标签有淡亮底 + 底部高亮下划线 + 亮色文字，
/// 非激活标签文字较暗。标签文本已由 `app::tabs::layout_tabs` 截断并带省略号。悬停控件仍由原逻辑绘制。
pub fn draw_tab_strip(
    buf: &mut [u32],
    win_w: usize,
    win_h: usize,
    cfg: &FenceConfig,
    height_override: Option<i32>,
    tabs: &[crate::app::tabs::TabRect],
    active_id: u32,
) {
    let disp_h = height_override.unwrap_or_else(|| cfg.display_h()).max(TITLE_H);
    let fx = SHADOW_PAD as f32;
    let fy = SHADOW_PAD as f32;
    let title_top = if cfg.titlebar_at_bottom() { disp_h - TITLE_H } else { 0 };
    let Some(font) = text::bold() else { return };
    let px = TITLE_FONT_PX - 1.0;
    let band_y = fy + title_top as f32;
    let cy = band_y + TITLE_H as f32 * 0.5;
    for t in tabs {
        if t.w < 4 {
            continue;
        }
        let active = t.id == active_id;
        let x0 = fx + t.x as f32;
        if active {
            // 激活标签：柔和亮底 + 底部下划线（与标题带同宽高，不侵入内容区）
            paint_round_over(
                buf,
                win_w,
                win_w,
                win_h,
                x0 + 1.0,
                band_y + 4.0,
                (t.w - 2) as f32,
                TITLE_H as f32 - 8.0,
                4.0,
                [255, 255, 255],
                0.13,
            );
            let lx0 = fx.round() as i32 + t.x + 5;
            let lx1 = (fx.round() as i32 + t.x + t.w - 5).max(lx0);
            let uy = (band_y + TITLE_H as f32 - 3.0).round() as i32;
            draw_line(buf, win_w, win_h, lx0, uy, lx1, uy, [150, 190, 255], 0.92);
            draw_line(buf, win_w, win_h, lx0, uy + 1, lx1, uy + 1, [150, 190, 255], 0.55);
        }
        let label = t.label.as_str();
        if label.is_empty() {
            continue;
        }
        let tw = text::measure(label, px, font);
        let tx = x0 + ((t.w as f32 - tw) * 0.5).max(0.0);
        let (color, alpha) = if active {
            ([244, 247, 252], 0.98)
        } else {
            ([166, 175, 190], 0.80)
        };
        text::draw_text(buf, win_w, win_h, tx, cy, label, px, color, alpha, font);
    }
}

/// 与 `draw_fence_decor` 相同，但标签组激活成员把标题文字替换为标签条（`tabs` 非空时）。
/// `active_id` 为组内当前激活成员 id（高亮对应标签）。
#[allow(clippy::too_many_arguments)]
pub fn draw_fence_decor_with_tabs(
    buf: &mut [u32],
    win_w: usize,
    win_h: usize,
    cfg: &FenceConfig,
    show_title: bool,
    height_override: Option<i32>,
    show_controls: bool,
    tabs: &[crate::app::tabs::TabRect],
    active_id: u32,
) {
    if tabs.is_empty() {
        draw_fence_decor(buf, win_w, win_h, cfg, show_title, height_override, show_controls);
        return;
    }
    if show_title {
        draw_tab_strip(buf, win_w, win_h, cfg, height_override, tabs, active_id);
    }
    if show_controls && show_title {
        draw_title_controls(buf, win_w, win_h, cfg, height_override);
    }
}

/// height_override：贴顶围栏卷起/展开动画期间的当前显示高度（运行时，不写配置）
/// show_controls：Fences 风格——鼠标悬停标题栏时在左端显示菜单、右端显示关闭按钮
///
/// 对标 Fences：面板只画半透明深色底 + 标题栏，围栏里的图标是 Explorer 桌面
/// ListView（SysListView32）的**真实项**，由 DefView 画在面板之上。卷帘靠裁剪
/// ListView 的绘制区域（rcIconClipped）隐藏图标，面板绝不自绘图标、也不搬动
/// 图标位置 —— 因此图标与面板动画天然同帧，不受 Explorer 跨进程补间影响。
#[allow(dead_code)]
pub fn render_fence_ex(
    cfg: &FenceConfig,
    show_title: bool,
    height_override: Option<i32>,
    show_controls: bool,
) -> Frame {
    render_fence_ex_with(cfg, show_title, height_override, show_controls, &[])
}

/// 同 `render_fence_ex`，额外把图标着色 / Chameleon 底板画进面板主体
pub fn render_fence_ex_with(
    cfg: &FenceConfig,
    show_title: bool,
    height_override: Option<i32>,
    show_controls: bool,
    plates: &[TintPlate],
) -> Frame {
    let mut f = render_fence_base_ex(cfg, height_override, plates);
    let (win_w, win_h) = (f.w, f.h);
    draw_fence_decor(
        &mut f.data,
        win_w,
        win_h,
        cfg,
        show_title,
        height_override,
        show_controls,
    );
    f
}
