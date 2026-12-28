use super::*;
use std::cell::RefCell;
use std::sync::{Arc, Mutex};

thread_local! {
    /// 合成热路径的线程本地缓冲（拖动 / 卷帘每帧调用，复用容量免重复分配）
    static COMPOSE_COLS: RefCell<Vec<(usize, usize, u32)>> = const { RefCell::new(Vec::new()) };
    static COMPOSE_H0: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
    static COMPOSE_H1: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
}

fn pack_rgb(px: u32) -> u32 {
    px & 0x00FF_FFFF
}

/// 模糊半径（两轮盒式模糊等效高斯）与窗口大小；写成常量让除法变成编译期乘法
const BLUR_R: usize = 5;
const BLUR_WIN: i32 = (2 * BLUR_R + 1) as i32;

#[inline]
fn unpack(p: u32) -> (i32, i32, i32) {
    (((p >> 16) & 0xFF) as i32, ((p >> 8) & 0xFF) as i32, (p & 0xFF) as i32)
}

fn blur_h(src: &[u32], w: usize, h: usize) -> Vec<u32> {
    let mut out = vec![0u32; w * h];
    let last = w.max(1) as isize - 1;
    for y in 0..h {
        let row = &src[y * w..y * w + w];
        let sample = |i: isize| -> (i32, i32, i32) { unpack(row[i.clamp(0, last) as usize]) };
        let (mut sr, mut sg, mut sb) = (0i32, 0i32, 0i32);
        for dx in -(BLUR_R as isize)..=(BLUR_R as isize) {
            let (a, b, c) = sample(dx);
            sr += a;
            sg += b;
            sb += c;
        }
        for x in 0..w {
            out[y * w + x] = (((sr / BLUR_WIN) as u32) << 16)
                | (((sg / BLUR_WIN) as u32) << 8)
                | ((sb / BLUR_WIN) as u32);
            let (ar, ag, ab) = sample(x as isize - BLUR_R as isize);
            let (ir, ig, ib) = sample(x as isize + BLUR_R as isize + 1);
            sr += ir - ar;
            sg += ig - ag;
            sb += ib - ab;
        }
    }
    out
}

fn blur_v(src: &[u32], w: usize, h: usize) -> Vec<u32> {
    let mut out = vec![0u32; w * h];
    let last = h.max(1) as isize - 1;
    for x in 0..w {
        let sample = |i: isize| -> (i32, i32, i32) { unpack(src[i.clamp(0, last) as usize * w + x]) };
        let (mut sr, mut sg, mut sb) = (0i32, 0i32, 0i32);
        for dy in -(BLUR_R as isize)..=(BLUR_R as isize) {
            let (a, b, c) = sample(dy);
            sr += a;
            sg += b;
            sb += c;
        }
        for y in 0..h {
            out[y * w + x] = (((sr / BLUR_WIN) as u32) << 16)
                | (((sg / BLUR_WIN) as u32) << 8)
                | ((sb / BLUR_WIN) as u32);
            let (ar, ag, ab) = sample(y as isize - BLUR_R as isize);
            let (ir, ig, ib) = sample(y as isize + BLUR_R as isize + 1);
            sr += ir - ar;
            sg += ig - ag;
            sb += ib - ab;
        }
    }
    out
}

const BLUR_SCALE: usize = 4;

/// 整屏模糊壁纸的低分辨率缓存（按壁纸代次失效）。
/// 围栏拖动 / 缩放 / 卷帘每帧都要重新合成背景，如果每帧都对裁片重新降采样 + 模糊 +
/// 逐像素浮点插值，大围栏一帧要几十毫秒；模糊结果与围栏位置无关，整屏算一次就够。
struct ScreenBlur {
    key: u64,
    lw: usize,
    lh: usize,
    data: Vec<u32>,
}
static SCREEN_BLUR: Mutex<Option<Arc<ScreenBlur>>> = Mutex::new(None);

/// 把整屏壁纸降采样（每 4px 取一点）后做两轮盒式模糊（等效高斯）
fn build_screen_blur(wall: &Wallpaper) -> ScreenBlur {
    let sw = wall.w.max(1);
    let sh = wall.h.max(1);
    let lw = sw.div_ceil(BLUR_SCALE);
    let lh = sh.div_ceil(BLUR_SCALE);
    let mut low = vec![0u32; lw * lh];
    for y in 0..lh {
        let sy = (y * BLUR_SCALE + BLUR_SCALE / 2).min(sh - 1) as i32;
        for x in 0..lw {
            let sx = (x * BLUR_SCALE + BLUR_SCALE / 2).min(sw - 1) as i32;
            // 低分辨率图坐标是虚拟屏局部坐标，wall.at 接收全局屏幕坐标 → 加回虚拟屏原点
            low[y * lw + x] = pack_rgb(wall.at(wall.ox + sx, wall.oy + sy));
        }
    }
    let a = blur_v(&blur_h(&low, lw, lh), lw, lh);
    let b = blur_v(&blur_h(&a, lw, lh), lw, lh);
    ScreenBlur { key: wall.generation, lw, lh, data: b }
}

fn with_screen_blur<R>(wall: &Wallpaper, f: impl FnOnce(&[u32], usize, usize) -> R) -> R {
    // 壁纸每次 rebuild 都会换一个单调递增的代次：直接当代次键，省掉每次合成 4096 点采样算指纹。
    // 锁只保护取/建缓存本身：克隆 Arc 后立刻释放，合成（可能几毫秒）全程不持锁。
    let key = wall.generation;
    let cached: Arc<ScreenBlur> = {
        let mut guard = match SCREEN_BLUR.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let hit = matches!(guard.as_ref(), Some(c) if c.key == key && c.lw > 0 && c.lh > 0);
        if !hit {
            *guard = Some(Arc::new(build_screen_blur(wall)));
        }
        guard.as_ref().unwrap().clone()
    };
    f(&cached.data, cached.lw, cached.lh)
}

/// 面板背景合成风格：普通（模糊壁纸）或 Mica 云母（去饱和 + 系统强调色着色）。
/// 关闭 Mica 时 `mica = false`，像素路径与旧版完全一致。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct BackdropStyle {
    pub mica: bool,
    pub tint: [u8; 3],
}

/// 把预乘 alpha 的围栏帧合成到「模糊壁纸裁片」上，得到不透明的 GDI 像素缓冲（0xFFRRGGBB）。
/// 这样半透明深色面板压的是高斯模糊后的壁纸，呈现柔和的亚克力/云母面板质感。
/// 按 `style` 决定背景是否走 Mica 云母变换。
pub fn composite_opaque_style(frame: &Frame, wall: &Wallpaper, ox: i32, oy: i32, style: BackdropStyle) -> Vec<u32> {
    let mut out = Vec::new();
    composite_opaque_style_into(frame, wall, ox, oy, style, &mut out);
    out
}

/// 同 `composite_opaque_style`，但把结果写进调用方的 `out`（容量足够时不再分配、不整块清零）
pub fn composite_opaque_style_into(
    frame: &Frame,
    wall: &Wallpaper,
    ox: i32,
    oy: i32,
    style: BackdropStyle,
    out: &mut Vec<u32>,
) {
    composite_opaque_rows_into(frame, wall, ox, oy, 0, frame.h, style, out);
}

/// 只合成围栏帧的第 `row0..row1` 行（结果宽 = frame.w、高 = row1-row0）。
/// 卷帘动画 / 悬停控件 / 改名只改变标题带那几十行，面板主体行内容不变，调用方可复用主体缓存。
/// 背景采样按 `style` 走 Mica 云母变换（去饱和 + 强调色调）。
/// Mica 只影响半透明面板底下的壁纸采样，面板本身的透明度与叠色完全不变。
#[allow(clippy::too_many_arguments)]
pub fn composite_opaque_rows_style(
    frame: &Frame,
    wall: &Wallpaper,
    ox: i32,
    oy: i32,
    row0: usize,
    row1: usize,
    style: BackdropStyle,
) -> Vec<u32> {
    let mut out = Vec::new();
    composite_opaque_rows_into(frame, wall, ox, oy, row0, row1, style, &mut out);
    out
}

#[allow(clippy::too_many_arguments)]
fn composite_opaque_rows_into(
    frame: &Frame,
    wall: &Wallpaper,
    ox: i32,
    oy: i32,
    row0: usize,
    row1: usize,
    style: BackdropStyle,
    out: &mut Vec<u32>,
) {
    let fw = frame.w;
    let row1 = row1.min(frame.h);
    let row0 = row0.min(row1);
    let rows = row1 - row0;
    if rows == 0 || fw == 0 {
        out.clear();
        return;
    }
    with_screen_blur(wall, |low, lw, lh| {
        // 面板左上角 (ox, oy) 是全局屏幕坐标；低分辨率模糊图以虚拟屏原点 (wall.ox, wall.oy) 为 0，
        // 采样前先换成虚拟屏局部坐标，副屏负坐标 / 非主屏位置的围栏才能取到正确背景。
        let lx0 = ox - wall.ox;
        let ly0 = oy - wall.oy;
        // 固定点采样坐标：低分辨率图坐标 × 256 = (local - 2) / 4 * 256 = (local - 2) * 64
        let max_x = (lw.saturating_sub(1) * 256) as i64;
        let mut cols = COMPOSE_COLS.with(|c| std::mem::take(&mut *c.borrow_mut()));
        cols.clear();
        cols.reserve(fw);
        for x in 0..fw {
            let u = ((lx0 + x as i32 - 2) as i64 * 64).clamp(0, max_x);
            let x0 = (u >> 8) as usize;
            let wx = (u & 255) as u32;
            let x1 = (x0 + 1).min(lw - 1);
            cols.push((x0, x1, wx));
        }
        let mut h0 = COMPOSE_H0.with(|c| std::mem::take(&mut *c.borrow_mut()));
        let mut h1 = COMPOSE_H1.with(|c| std::mem::take(&mut *c.borrow_mut()));
        h0.clear();
        h0.resize(fw, 0);
        h1.clear();
        h1.resize(fw, 0);
        {
        // 每个输出行先做水平插值（行缓存：连续 4 个输出行共用同一条低分辨率行），
        // 再做垂直插值 + 与面板帧合成；相比每像素 4 点采样少一半以上的访存与乘法
        let fill_h = |low_row: &[u32], out_h: &mut [u32]| {
            for x in 0..fw {
                let (c0, c1, w) = cols[x];
                let a = low_row[c0];
                let b = low_row[c1];
                let iw = 256 - w;
                let r = ((((a >> 16) & 0xFF) * iw + ((b >> 16) & 0xFF) * w + 128) >> 8) & 0xFF;
                let g = ((((a >> 8) & 0xFF) * iw + ((b >> 8) & 0xFF) * w + 128) >> 8) & 0xFF;
                let bl = (((a & 0xFF) * iw + (b & 0xFF) * w + 128) >> 8) & 0xFF;
                out_h[x] = (r << 16) | (g << 8) | bl;
            }
        };
        let mut h0_i = usize::MAX;
        let mut h1_i = usize::MAX;
        let out_len = fw * rows;
        if out.len() == out_len {
            // 复用上一帧缓冲（拖动每帧一条新合成）：长度相同不重填、不分配
        } else if out.capacity() >= out_len {
            out.resize(out_len, 0);
        } else {
            out.clear();
            out.resize(out_len, 0);
        }
        let max_y = (lh.saturating_sub(1) * 256) as i64;
        for y in row0..row1 {
            let u = ((ly0 + y as i32 - 2) as i64 * 64).clamp(0, max_y);
            let y0 = (u >> 8) as usize;
            let wy = (u & 255) as u32;
            let y1 = (y0 + 1).min(lh - 1);
            if y0 != h0_i {
                fill_h(&low[y0 * lw..y0 * lw + lw], &mut h0);
                h0_i = y0;
            }
            if y1 != h1_i {
                fill_h(&low[y1 * lw..y1 * lw + lw], &mut h1);
                h1_i = y1;
            }
            let iwy = 256 - wy;
            let srow = y * fw;
            let drow = (y - row0) * fw;
            let sy = oy + y as i32;
            for x in 0..fw {
                let s = frame.data[srow + x];
                let sa = s >> 24;
                if sa == 0 {
                    // 面板圆角外完全透明：直接还原清晰壁纸，避免透明区露出模糊底
                    out[drow + x] = 0xFF00_0000 | (wall.at(ox + x as i32, sy) & 0x00FF_FFFF);
                    continue;
                }
                if sa == 255 {
                    out[drow + x] = s;
                    continue;
                }
                let a = h0[x];
                let b = h1[x];
                let br0 = ((((a >> 16) & 0xFF) * iwy + ((b >> 16) & 0xFF) * wy + 128) >> 8) & 0xFF;
                let bg0 = ((((a >> 8) & 0xFF) * iwy + ((b >> 8) & 0xFF) * wy + 128) >> 8) & 0xFF;
                let bb0 = (((a & 0xFF) * iwy + (b & 0xFF) * wy + 128) >> 8) & 0xFF;
                // Mica：模糊壁纸采样先去饱和再向系统强调色偏移；关闭时保持原采样
                let (br, bg, bb) = if style.mica {
                    let m = crate::app::appearance::mica_blend(
                        [br0 as u8, bg0 as u8, bb0 as u8],
                        style.tint,
                    );
                    (m[0] as u32, m[1] as u32, m[2] as u32)
                } else {
                    (br0, bg0, bb0)
                };
                let inv = 255 - sa;
                let r = (((s >> 16) & 0xFF) + (br * inv + 127) / 255).min(255);
                let g = (((s >> 8) & 0xFF) + (bg * inv + 127) / 255).min(255);
                let bl = ((s & 0xFF) + (bb * inv + 127) / 255).min(255);
                out[drow + x] = 0xFF00_0000 | (r << 16) | (g << 8) | bl;
            }
        }
        }
        COMPOSE_COLS.with(|c| *c.borrow_mut() = cols);
        COMPOSE_H0.with(|c| *c.borrow_mut() = h0);
        COMPOSE_H1.with(|c| *c.borrow_mut() = h1);
    });
}

/// 把预乘 alpha 的源帧合成到不透明画布（用于 --shot 预览）。
#[allow(clippy::too_many_arguments)]
pub fn blit_over(canvas: &mut [u32], cw: usize, ch: usize, src: &[u32], sw: usize, sh: usize, dx: i32, dy: i32) {
    for sy in 0..sh {
        let y = dy + sy as i32;
        if y < 0 || y >= ch as i32 {
            continue;
        }
        for sx in 0..sw {
            let x = dx + sx as i32;
            if x < 0 || x >= cw as i32 {
                continue;
            }
            let s = src[sy * sw + sx];
            let sa = ((s >> 24) & 0xFF) as f32 / 255.0;
            if sa <= 0.0 {
                continue;
            }
            let d = &mut canvas[y as usize * cw + x as usize];
            let inv = 1.0 - sa;
            let r = ((((s >> 16) & 0xFF) as f32 + ((*d >> 16) & 0xFF) as f32 * inv).min(255.0)) as u32;
            let g = ((((s >> 8) & 0xFF) as f32 + ((*d >> 8) & 0xFF) as f32 * inv).min(255.0)) as u32;
            let b = (((s & 0xFF) as f32 + (*d & 0xFF) as f32 * inv).min(255.0)) as u32;
            *d = 0xFF00_0000 | (r << 16) | (g << 8) | b;
        }
    }
}
