use super::*;

/// 拖框预览窗口在选区四周留出的透明边（给抗锯齿/描边用）
pub const SELECT_PAD: i32 = 3;

/// 底部提示条窗口在胶囊四周留出的透明边（给描边/抗锯齿用）
const BANNER_PAD: i32 = 2;
/// 底部提示条主文案：对标 Fences 7 框选散图标时的底部提示
const BANNER_TITLE: &str = "从这些图标创建桌面分区";
/// 底部提示条距所在显示器工作区底边的留白（避开任务栏）
const BANNER_BOTTOM_MARGIN: i32 = 56;
/// 底部提示条排版基准（96 DPI 下的逻辑像素，实际按所在显示器 DPI 缩放）
const BANNER_TITLE_PX: f32 = 14.0;
const BANNER_COUNT_PX: f32 = 12.0;
const BANNER_HEIGHT: f32 = 38.0;
const BANNER_PAD_X: f32 = 18.0;
const BANNER_GAP: f32 = 16.0;

/// 底部提示条文案：(主文案, 计数文案)。count 为框内散图标数（调用方只在 count > 0 时显示）
fn banner_text(count: usize) -> (&'static str, String) {
    (BANNER_TITLE, format!("含 {count} 个图标"))
}

/// 底部提示条胶囊布局（纯几何，便于单测）
#[derive(Clone, Copy, Debug, PartialEq)]
struct BannerLayout {
    pill_w: f32,
    pill_h: f32,
    pad_x: f32,
    gap: f32,
}

fn banner_layout(title_w: f32, count_w: f32, scale: f32) -> BannerLayout {
    let s = scale.clamp(0.5, 4.0);
    let pad_x = BANNER_PAD_X * s;
    let gap = BANNER_GAP * s;
    BannerLayout {
        pill_w: (pad_x * 2.0 + title_w.max(0.0) + gap + count_w.max(0.0)).ceil(),
        pill_h: (BANNER_HEIGHT * s).round().max(1.0),
        pad_x,
        gap,
    }
}

/// 按当前字体测量两段文案后求胶囊布局；字体不可用时按字宽粗估，保证胶囊尺寸仍合理
fn banner_layout_for(count: usize, scale: f32) -> BannerLayout {
    let s = scale.clamp(0.5, 4.0);
    let (title, count_txt) = banner_text(count);
    let (tw, cw) = match text::bold() {
        Some(b) => {
            let f2 = text::regular().unwrap_or(b);
            (
                text::measure(title, BANNER_TITLE_PX * s, b),
                text::measure(&count_txt, BANNER_COUNT_PX * s, f2),
            )
        }
        None => (
            title.chars().count() as f32 * BANNER_TITLE_PX * s,
            count_txt.chars().count() as f32 * BANNER_COUNT_PX * s * 0.9,
        ),
    };
    banner_layout(tw, cw, s)
}

/// 底部提示条窗口左上角坐标：在 work（l,t,r,b）内底部水平居中、距底边 BANNER_BOTTOM_MARGIN；
/// 工作区太窄/太矮时夹回工作区内（不越界）。
fn banner_origin(work: (i32, i32, i32, i32), win_w: i32, win_h: i32) -> (i32, i32) {
    let (l, t, r, b) = work;
    let max_x = (r - win_w).max(l);
    let x = (l + (r - l - win_w) / 2).clamp(l, max_x);
    let max_y = (b - win_h).max(t);
    let y = (b - win_h - BANNER_BOTTOM_MARGIN).clamp(t, max_y);
    (x, y)
}

/// 底部提示条渲染与布局挂在 `paint::Frame` 上作为命名空间：`selection` 是 paint 的私有子模块，
/// 这样 platform 层（draft.rs）无需改动 paint 门面即可调用，同时渲染逻辑与选区预览同处一文件。
impl Frame {
    /// 底部提示条窗口尺寸（含四周透明留边），scale 为所在显示器 DPI / 96
    pub fn select_banner_size(count: usize, scale: f32) -> (i32, i32) {
        let l = banner_layout_for(count, scale);
        (l.pill_w as i32 + BANNER_PAD * 2, l.pill_h as i32 + BANNER_PAD * 2)
    }

    /// 底部提示条窗口左上角坐标：work=(l,t,r,b)，底部居中、距底边 56px，夹在 work 内
    pub fn select_banner_origin(work: (i32, i32, i32, i32), win_w: i32, win_h: i32) -> (i32, i32) {
        banner_origin(work, win_w, win_h)
    }

    /// 把底部提示条画进预乘 BGRA 缓冲：stride 为行宽，只写左上 win_w×win_h 区域。
    /// 视觉沿用选区预览：深色半透明胶囊 + 细亮描边，浅色粗体主文案 + 浅蓝计数 + 小圆点分隔。
    pub fn render_select_banner(
        buf: &mut [u32],
        stride: usize,
        win_w: usize,
        win_h: usize,
        count: usize,
        scale: f32,
    ) {
        if stride == 0 || win_w == 0 || win_h == 0 || buf.len() < stride * win_h {
            return;
        }
        for row in 0..win_h {
            buf[row * stride..row * stride + win_w].fill(0);
        }
        let pad = BANNER_PAD as usize;
        let s = scale.clamp(0.5, 4.0);
        let layout = banner_layout_for(count, s);
        let pill_w = (layout.pill_w as usize).min(win_w.saturating_sub(pad * 2)).max(1);
        let pill_h = (layout.pill_h as usize).min(win_h.saturating_sub(pad * 2)).max(1);
        let (pill_x, pill_y) = (pad as f32, pad as f32);
        let (pw, ph) = (pill_w as f32, pill_h as f32);
        let radius = ph * 0.5;

        let fill = ([9, 14, 24], 0.88f32);
        let border = ([233, 241, 251], 0.30f32);
        let bw = (1.2 * s).max(1.0);
        let x0 = (pill_x - 1.0).floor().max(0.0) as usize;
        let y0 = (pill_y - 1.0).floor().max(0.0) as usize;
        let x1 = ((pill_x + pw + 1.0).ceil() as usize).min(win_w);
        let y1 = ((pill_y + ph + 1.0).ceil() as usize).min(win_h);
        for py in y0..y1 {
            let base = py * stride;
            for px in x0..x1 {
                let d = sd_round_rect(px as f32 + 0.5, py as f32 + 0.5, pill_x, pill_y, pw, ph, radius);
                blend_shape_px(&mut buf[base + px], d, fill, border, bw);
            }
        }

        let Some(font1) = text::bold() else { return };
        let font2 = text::regular().unwrap_or(font1);
        let (title, count_txt) = banner_text(count);
        let cy = pill_y + ph * 0.5;
        let tx = pill_x + layout.pad_x;
        let next_x = text::draw_text_stride(
            buf,
            stride,
            win_w,
            win_h,
            tx,
            cy,
            title,
            BANNER_TITLE_PX * s,
            [246, 249, 255],
            0.97,
            font1,
        );
        // 主文案与计数之间的小圆点分隔
        let dot_cx = next_x + layout.gap * 0.5;
        let dot_r = (1.6 * s).max(1.0);
        let dx0 = (dot_cx - dot_r - 1.0).floor().max(0.0) as usize;
        let dx1 = ((dot_cx + dot_r + 1.0).ceil() as usize).min(win_w);
        let dy0 = (cy - dot_r - 1.0).floor().max(0.0) as usize;
        let dy1 = ((cy + dot_r + 1.0).ceil() as usize).min(win_h);
        for py in dy0..dy1 {
            let base = py * stride;
            for px in dx0..dx1 {
                let dx = px as f32 + 0.5 - dot_cx;
                let dy = py as f32 + 0.5 - cy;
                let a = (0.5 - ((dx * dx + dy * dy).sqrt() - dot_r)).clamp(0.0, 1.0) * 0.55;
                if a > 0.0 {
                    over_pixel(&mut buf[base + px], [188, 212, 244], a);
                }
            }
        }
        text::draw_text_stride(
            buf,
            stride,
            win_w,
            win_h,
            next_x + layout.gap,
            cy,
            &count_txt,
            BANNER_COUNT_PX * s,
            [188, 212, 244],
            0.94,
            font2,
        );
    }
}

pub fn render_select_preview(
    buf: &mut [u32],
    stride: usize,
    sel_w: usize,
    sel_h: usize,
    _count: usize,
) {
    let pad = SELECT_PAD as usize;
    let win_w = sel_w + pad * 2;
    let win_h = sel_h + pad * 2;
    for row in 0..win_h {
        buf[row * stride..row * stride + win_w].fill(0);
    }
    if sel_w == 0 || sel_h == 0 {
        return;
    }

    let wf = sel_w as f32;
    let hf = sel_h as f32;
    let r = 12.0f32.min(wf * 0.5).min(hf * 0.5);
    let fill = ([24, 36, 50], 0.42f32);
    let border = ([233, 241, 251], 0.82f32);
    let bw = 2.0f32;

    let fill_px = premul_over(0, fill.0, fill.1);
    let border_px = premul_over(fill_px, border.0, border.1);
    let r_us = r.ceil() as usize;
    let bw_us = bw as usize;

    for row in 0..sel_h {
        let base = (pad + row) * stride;
        let straight = row >= r_us && row + r_us < sel_h;
        if straight {
            let s = base + pad;
            buf[s..s + sel_w].fill(fill_px);
            if sel_w >= 4 {
                buf[s] = border_px;
                buf[s + 1] = border_px;
                buf[s + sel_w - 2] = border_px;
                buf[s + sel_w - 1] = border_px;
            } else {
                for k in 0..sel_w {
                    buf[s + k] = border_px;
                }
            }
            continue;
        }

        let top_band = row < bw_us || row + bw_us >= sel_h;
        let middle_px = if top_band { border_px } else { fill_px };
        let strip = (r_us + 4).min(sel_w);
        if sel_w > strip * 2 {
            let s = base + pad + strip;
            buf[s..s + sel_w - strip * 2].fill(middle_px);
            // 左右圆角块逐像素算 SDF
            for x in 0..strip {
                let mut slots = [
                    (pad + x, x as f32 - pad as f32 + 0.5),
                    (pad + sel_w - 1 - x, (sel_w - 1 - x) as f32 + 0.5),
                ];
                for (dst_x, rx) in slots.iter_mut() {
                    let d = sd_round_rect(*rx, row as f32 + 0.5, 0.0, 0.0, wf, hf, r);
                    blend_shape_px(&mut buf[base + *dst_x], d, fill, border, bw);
                }
            }
        } else {
            for x in 0..win_w {
                let rx = x as f32 - pad as f32 + 0.5;
                let d = sd_round_rect(rx, row as f32 + 0.5, 0.0, 0.0, wf, hf, r);
                blend_shape_px(&mut buf[base + x], d, fill, border, bw);
            }
        }
    }

    // 左上角精简提示：只保留尺寸与 Esc 取消（「含 N 个图标」与创建提示由屏幕底部胶囊承担）
    let Some(font) = text::regular().or_else(text::bold) else { return };
    let line = format!("{sel_w} × {sel_h} · Esc 取消");
    let px = 11.5f32;
    let lh = px * 1.35;
    let tw = text::measure(&line, px, font);
    let (padx, pady) = (9.0f32, 5.0f32);
    let pw = tw + padx * 2.0;
    let ph = lh + pady * 2.0;
    if wf < pw + 24.0 || hf < ph + 24.0 {
        return;
    }
    let hx = pad as f32 + 10.0;
    let hy = pad as f32 + 10.0;
    paint_round_over(buf, stride, win_w, win_h, hx, hy, pw, ph, 8.0, [9, 14, 24], 0.84);
    text::draw_text_stride(
        buf,
        stride,
        win_w,
        win_h,
        hx + padx,
        hy + pady + lh * 0.5,
        &line,
        px,
        [214, 226, 244],
        0.94,
        font,
    );
}

// ---------------------------------------------------------------- 壁纸模糊 + 合成

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn banner_text_mentions_create_fence_and_count() {
        let (title, one) = banner_text(1);
        assert_eq!(title, "从这些图标创建桌面分区");
        assert_eq!(one, "含 1 个图标");
        let (_, many) = banner_text(27);
        assert_eq!(many, "含 27 个图标");
        assert!(many.contains("27"));
    }

    #[test]
    fn banner_layout_wraps_texts_and_scales() {
        let l = banner_layout(140.0, 80.0, 1.0);
        assert_eq!(l.pill_h, 38.0);
        assert_eq!(l.pad_x, 18.0);
        assert_eq!(l.gap, 16.0);
        // 宽度 = 左右内边距 + 主文案 + 间距 + 计数文案
        assert_eq!(l.pill_w, 18.0 * 2.0 + 140.0 + l.gap + 80.0);
        // 计数变长只增宽，不改变高度
        let wider = banner_layout(140.0, 110.0, 1.0);
        assert_eq!(wider.pill_h, l.pill_h);
        assert_eq!(wider.pill_w, l.pill_w + 30.0);
        // 2x（高 DPI）：高度/内边距/间距等比放大
        let hi = banner_layout(280.0, 160.0, 2.0);
        assert_eq!(hi.pill_h, 76.0);
        assert_eq!(hi.gap, l.gap * 2.0);
        assert_eq!(hi.pad_x, l.pad_x * 2.0);
        assert_eq!(hi.pill_w, 36.0 * 2.0 + 280.0 + hi.gap + 160.0);
    }

    #[test]
    fn banner_origin_is_bottom_centered_in_monitor_work_area() {
        // 主屏工作区 (0,0,1920,1040)：水平居中、距工作区底边 56px
        let (x, y) = banner_origin((0, 0, 1920, 1040), 400, 42);
        assert_eq!(x, 760);
        assert_eq!(y, 1040 - 42 - 56);
        // 左侧副屏（负坐标、上下错位）：在副屏自己的底部居中
        let (x, y) = banner_origin((-1600, -200, 0, 660), 400, 42);
        assert_eq!(x, -1000);
        assert_eq!(y, 660 - 42 - 56);
        // 工作区比提示条还小时夹回工作区左上角，不越界
        let (x, y) = banner_origin((0, 0, 200, 40), 400, 42);
        assert_eq!((x, y), (0, 0));
        // 恰好放得下时贴边
        let (x, y) = banner_origin((100, 50, 500, 200), 400, 42);
        assert_eq!(x, 100);
        assert_eq!(y, 200 - 42 - 56);
    }
}
