//! 文字渲染：加载系统字体（微软雅黑优先），用 fontdue 光栅化后按预乘 alpha 混合进缓冲区。

use fontdue::{Font, FontSettings};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// 已光栅化字形缓存：键 = (字体实例地址, 字符, px 位模式)
struct Glyph {
    width: usize,
    height: usize,
    xmin: i32,
    ymin: i32,
    advance: f32,
    bitmap: Vec<u8>,
}
/// 字形缓存键：(字体实例地址, 字符, px 位模式)
type GlyphKey = (usize, char, u32);
static GLYPHS: OnceLock<Mutex<HashMap<GlyphKey, Arc<Glyph>>>> = OnceLock::new();

fn glyph(font: &Font, ch: char, px: f32) -> Arc<Glyph> {
    let key = (font as *const Font as usize, ch, px.to_bits());
    let map = GLYPHS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(mut m) = map.lock() {
        if let Some(g) = m.get(&key) {
            return g.clone();
        }
        let (metrics, bitmap) = font.rasterize(ch, px);
        let g = Arc::new(Glyph {
            width: metrics.width,
            height: metrics.height,
            xmin: metrics.xmin,
            ymin: metrics.ymin,
            advance: metrics.advance_width,
            bitmap,
        });
        // 正常界面用到的字形远少于上限；超过说明调用方在刷非常规字号，清空防止无限增长
        if m.len() >= 4096 {
            m.clear();
        }
        m.insert(key, g.clone());
        return g;
    }
    let (metrics, bitmap) = font.rasterize(ch, px);
    Arc::new(Glyph {
        width: metrics.width,
        height: metrics.height,
        xmin: metrics.xmin,
        ymin: metrics.ymin,
        advance: metrics.advance_width,
        bitmap,
    })
}

pub struct Fonts {
    pub regular: Font,
    pub bold: Option<Font>,
}

static FONTS: OnceLock<Option<Fonts>> = OnceLock::new();

fn load_font(paths: &[&str], index: u32) -> Option<Font> {
    for p in paths {
        if let Ok(bytes) = std::fs::read(p) {
            let settings = FontSettings { collection_index: index, ..Default::default() };
            if let Ok(font) = Font::from_bytes(bytes, settings) {
                return Some(font);
            }
        }
    }
    None
}

fn fonts() -> Option<&'static Fonts> {
    FONTS
        .get_or_init(|| {
            let regular = load_font(
                &[
                    "C:\\Windows\\Fonts\\msyh.ttc",
                    "C:\\Windows\\Fonts\\msyh.ttf",
                    "C:\\Windows\\Fonts\\simhei.ttf",
                    "C:\\Windows\\Fonts\\segoeui.ttf",
                ],
                0,
            )?;
            let bold = load_font(
                &["C:\\Windows\\Fonts\\msyhbd.ttc", "C:\\Windows\\Fonts\\msyhbd.ttf"],
                0,
            );
            Some(Fonts { regular, bold })
        })
        .as_ref()
}

pub fn bold() -> Option<&'static Font> {
    fonts().and_then(|f| f.bold.as_ref()).or_else(|| fonts().map(|f| &f.regular))
}

pub fn regular() -> Option<&'static Font> {
    fonts().map(|f| &f.regular)
}

/// 字符串级宽度缓存：键 = (字体实例地址, px 位模式) -> (文本 -> 宽度)。
/// 命中路径只锁一次、按 &str 查找、不分配；避免鼠标移动时 `hit_test` 反复对标题逐字锁 GLYPHS。
type MeasureCache = HashMap<(usize, u32), HashMap<String, f32>>;
static MEASURE_CACHE: OnceLock<Mutex<MeasureCache>> = OnceLock::new();

/// 按字体度量估算一行文字宽度（用于给提示胶囊/输入框定宽）
pub fn measure(text: &str, px: f32, font: &Font) -> f32 {
    let key = (font as *const Font as usize, px.to_bits());
    if let Some(cache) = MEASURE_CACHE.get()
        && let Ok(mut m) = cache.lock()
    {
        if let Some(w) = m.get(&key).and_then(|inner| inner.get(text)) {
            return *w;
        }
        let w: f32 = text.chars().map(|ch| glyph(font, ch, px).advance).sum();
        let inner = m.entry(key).or_default();
        if inner.len() >= 4096 {
            inner.clear();
        }
        inner.insert(text.to_string(), w);
        return w;
    }
    text.chars().map(|ch| glyph(font, ch, px).advance).sum()
}

/// 把文字画到预乘 alpha 的 BGRA 缓冲区。x,y 为文字左上角；返回绘制后的 x 游标。
#[allow(clippy::too_many_arguments)]
pub fn draw_text(
    buf: &mut [u32],
    bw: usize,
    bh: usize,
    x: f32,
    y: f32,
    text: &str,
    px: f32,
    color: [u8; 3],
    alpha: f32,
    font: &Font,
) -> f32 {
    draw_text_stride(buf, bw, bw, bh, x, y, text, px, color, alpha, font)
}

/// 行宽（stride）与有效画面宽度不同的版本：用于写入整屏复用的大画布局部。
#[allow(clippy::too_many_arguments)]
pub fn draw_text_stride(
    buf: &mut [u32],
    stride: usize,
    bw: usize,
    bh: usize,
    x: f32,
    y: f32,
    text: &str,
    px: f32,
    color: [u8; 3],
    alpha: f32,
    font: &Font,
) -> f32 {
    let mut cx = x;
    let baseline_off = px * 0.25; // 粗略把行框顶对齐到视觉中心
    let a_u8 = (alpha.clamp(0.0, 1.0) * 255.0).round() as u32;
    if a_u8 == 0 {
        return x + measure(text, px, font);
    }
    let (cr, cg, cb) = (color[0] as u32, color[1] as u32, color[2] as u32);
    for ch in text.chars() {
        let g = glyph(font, ch, px);
        if g.width > 0 && g.height > 0 {
            let ox = cx.round() as i32 + g.xmin;
            let oy = (y + baseline_off).round() as i32 - g.ymin - g.height as i32;
            // 把字形可见范围裁到目标缓冲内：之后逐像素不再做越界判断
            let col0 = (-ox).max(0) as usize;
            let col1 = ((bw as i32 - ox).max(0) as usize).min(g.width);
            let row0 = (-oy).max(0) as usize;
            let row1 = ((bh as i32 - oy).max(0) as usize).min(g.height);
            if col0 < col1 && row0 < row1 {
                // 整数定点混合：字形覆盖度与全局 alpha 都按 /255 缩放，免掉逐像素浮点转换与混合
                for row in row0..row1 {
                    let gy = (oy + row as i32) as usize;
                    let src_base = row * g.width;
                    let dst_base = gy * stride;
                    for col in col0..col1 {
                        let b = g.bitmap[src_base + col] as u32;
                        if b == 0 {
                            continue;
                        }
                        let a = (b * a_u8 + 127) / 255;
                        if a == 0 {
                            continue;
                        }
                        let gx = (ox + col as i32) as usize;
                        let d = buf[dst_base + gx];
                        let inv = 255 - a;
                        let da = d >> 24;
                        let r = ((cr * a + ((d >> 16) & 0xFF) * inv + 127) / 255).min(255);
                        let gg = ((cg * a + ((d >> 8) & 0xFF) * inv + 127) / 255).min(255);
                        let bl = ((cb * a + (d & 0xFF) * inv + 127) / 255).min(255);
                        let oa = (a + (da * inv + 127) / 255).min(255);
                        buf[dst_base + gx] = (oa << 24) | (r << 16) | (gg << 8) | bl;
                    }
                }
            }
        }
        cx += g.advance;
    }
    cx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measure_caches_and_matches_direct_sum() {
        let Some(font) = regular() else { return };
        let text = "Corral 围栏标题";
        let px = 15.0;
        let first = measure(text, px, font);
        let second = measure(text, px, font);
        assert_eq!(first, second);
        let direct: f32 = text.chars().map(|ch| glyph(font, ch, px).advance).sum();
        assert!((first - direct).abs() < 1e-6);
        // 空串宽度为 0，且不同 px 不串缓存
        assert_eq!(measure("", px, font), 0.0);
        assert_ne!(measure("Corral", 15.0, font), measure("Corral", 30.0, font));
    }
}
