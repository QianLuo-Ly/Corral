//! CPU 光栅绘制：圆角矩形 SDF + 预乘 alpha 合成，输出可直接喂给 UpdateLayeredWindow 的 BGRA 缓冲。
//! 像素编码：u32 = A<<24 | R<<16 | G<<8 | B（小端内存布局即 B,G,R,A），RGB 为预乘值。
//!
//! 围栏视觉对照 Stardock Fences 7 默认外观：深色半透明圆角面板（壁纸在合成时先做模糊），
//! 无描边、无阴影、无箭头，标题在顶部水平居中、白色粗体。
//! 拖框创建预览则是同风格的深色半透明面板 + 细亮边 + 左上角提示胶囊。

use crate::config::{FenceConfig, RADIUS, SHADOW_PAD, TITLE_H};
use crate::text;
use crate::wallpaper::Wallpaper;

// ---- 对外 API：子模块实现统一从 paint 门面暴露 ----
pub use blur::{BackdropStyle, blit_over, composite_opaque_rows_style, composite_opaque_style, composite_opaque_style_into};
pub use fence::{
    TITLE_PLACEHOLDER, draw_fence_decor_with_tabs, drawn_title, render_fence, render_fence_base_ex,
    title_text_hit_rect, title_text_width,
};
pub use selection::{render_select_preview, SELECT_PAD};

// ---- 职能子模块 ----
mod blur;
mod fence;
mod selection;

pub struct Frame {
    pub w: usize,
    pub h: usize,
    pub data: Vec<u32>,
}

pub fn over_pixel(dst: &mut u32, color: [u8; 3], a: f32) {
    let a = a.clamp(0.0, 1.0);
    if a <= 0.0 {
        return;
    }
    let d = *dst;
    let da = ((d >> 24) & 0xFF) as f32 / 255.0;
    let dr = ((d >> 16) & 0xFF) as f32;
    let dg = ((d >> 8) & 0xFF) as f32;
    let db = (d & 0xFF) as f32;
    let inv = 1.0 - a;
    let r = (color[0] as f32 * a + dr * inv).clamp(0.0, 255.0) as u32;
    let g = (color[1] as f32 * a + dg * inv).clamp(0.0, 255.0) as u32;
    let b = (color[2] as f32 * a + db * inv).clamp(0.0, 255.0) as u32;
    let out_a = ((a + da * inv).clamp(0.0, 1.0) * 255.0) as u32;
    *dst = (out_a << 24) | (r << 16) | (g << 8) | b;
}

/// 圆角矩形有符号距离：内部为负，外部为正。
#[inline]
pub fn sd_round_rect(px: f32, py: f32, x: f32, y: f32, w: f32, h: f32, r: f32) -> f32 {
    let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
    let cx = x + w * 0.5;
    let cy = y + h * 0.5;
    let qx = (px - cx).abs() - (w * 0.5 - r);
    let qy = (py - cy).abs() - (h * 0.5 - r);
    let ax = qx.max(0.0);
    let ay = qy.max(0.0);
    (ax * ax + ay * ay).sqrt() + qx.max(qy).min(0.0) - r
}

#[inline]
fn cov(d: f32) -> f32 {
    (0.5 - d).clamp(0.0, 1.0)
}

/// 在预乘缓冲上画一条细线（标题栏悬停控件用），Bresenham + 1px 宽度。
#[allow(clippy::too_many_arguments)]
pub fn draw_line(
    buf: &mut [u32],
    bw: usize,
    bh: usize,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    color: [u8; 3],
    alpha: f32,
) {
    let mut x = x0;
    let mut y = y0;
    let dx = (x1 - x0).abs();
    let dy = -(y1 - y0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    loop {
        if x >= 0 && y >= 0 && (x as usize) < bw && (y as usize) < bh {
            over_pixel(&mut buf[y as usize * bw + x as usize], color, alpha);
        }
        if x == x1 && y == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x += sx;
        }
        if e2 <= dx {
            err += dx;
            y += sy;
        }
    }
}

/// 直接算出「不透明底色上叠 color@alpha」后的预乘像素值（用于整行快速填充）。
#[inline]
fn premul_over(base: u32, color: [u8; 3], a: f32) -> u32 {
    let mut p = base;
    over_pixel(&mut p, color, a);
    p
}

#[inline]
pub(crate) fn blend_shape_px(
    slot: &mut u32,
    d: f32,
    fill: ([u8; 3], f32),
    border: ([u8; 3], f32),
    bw: f32,
) {
    let fa = cov(d) * fill.1;
    if fa > 0.0 {
        over_pixel(slot, fill.0, fa);
    }
    let ba = cov((d + bw * 0.5).abs() - bw * 0.5) * border.1;
    if ba > 0.0 {
        over_pixel(slot, border.0, ba);
    }
}

/// 在预乘缓冲上画一个实心圆角矩形（只用于小面积提示胶囊）。
#[allow(clippy::too_many_arguments)]
fn paint_round_over(
    buf: &mut [u32],
    stride: usize,
    bw_limit: usize,
    bh_limit: usize,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    color: [u8; 3],
    alpha: f32,
) {
    let x0 = (x - 1.0).floor().max(0.0) as usize;
    let y0 = (y - 1.0).floor().max(0.0) as usize;
    let x1 = ((x + w + 1.0).ceil() as usize).min(bw_limit);
    let y1 = ((y + h + 1.0).ceil() as usize).min(bh_limit);
    for py in y0..y1 {
        for px in x0..x1 {
            let d = sd_round_rect(px as f32 + 0.5, py as f32 + 0.5, x, y, w, h, r);
            let a = cov(d) * alpha;
            if a > 0.0 {
                over_pixel(&mut buf[py * stride + px], color, a);
            }
        }
    }
}
