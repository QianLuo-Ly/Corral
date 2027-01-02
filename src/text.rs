//! 文字渲染：用 GDI 按需光栅化系统字体（微软雅黑），按预乘 alpha 混合进缓冲区。
//!
//! 历史：以前用 fontdue 直接解析 `msyh.ttc`——`Font::from_bytes` 会一次性加载全字体
//! 两万多个 CJK 字形轮廓，实测常温柔 0.4s、开机磁盘/CPU 争抢时 2.1s，正好压在启动
//! 关键路径上（围栏首帧前要等标题字体）。改成 GDI 后「加载字体」只是 `CreateFontW`
//! 登记字族/字重（亚毫秒，零解析），只有真正画到的字符才单独光栅化一次并缓存。

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use windows::Win32::Foundation::{COLORREF, SIZE};
use windows::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CLIP_DEFAULT_PRECIS,
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, ETO_OPTIONS, ExtTextOutW, GetTextExtentPoint32W, GetTextMetricsW, HDC, HFONT,
    HGDIOBJ, OUT_DEFAULT_PRECIS, SelectObject, SetBkMode, SetTextColor, TEXTMETRICW, TRANSPARENT,
};
use windows::core::PCWSTR;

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
        let g = Arc::new(rasterize(font, ch, px));
        // 正常界面用到的字形远少于上限；超过说明调用方在刷非常规字号，清空防止无限增长
        if m.len() >= 4096 {
            m.clear();
        }
        m.insert(key, g.clone());
        return g;
    }
    Arc::new(rasterize(font, ch, px))
}

/// 字体「句柄」：只记录字重，GDI 字体对象按 (字重, 像素尺寸) 懒创建，进程内零解析成本
pub struct Font {
    weight: i32,
}

pub struct Fonts {
    pub regular: Font,
    pub bold: Option<Font>,
}

static FONTS: OnceLock<Option<Fonts>> = OnceLock::new();

fn fonts() -> Option<&'static Fonts> {
    FONTS
        .get_or_init(|| {
            crate::log_info!("字体就绪（GDI 按需光栅化，零启动解析）");
            Some(Fonts {
                regular: Font { weight: 400 },
                bold: Some(Font { weight: 700 }),
            })
        })
        .as_ref()
}

/// 某个 (字体, 像素尺寸) 对应的 GDI 字体与 DC（线程内复用；DC 不可跨线程共享）
#[derive(Clone, Copy)]
struct Face {
    dc: HDC,
    _hfont: HFONT,
    ascent: i32,
    height: i32,
}

thread_local! {
    static FACES: RefCell<HashMap<(usize, u32), Face>> = RefCell::new(HashMap::new());
}

fn create_face(font: &Font, px: f32) -> Option<Face> {
    let px_i = px.round().max(1.0) as i32;
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.0.is_null() {
            return None;
        }
        // 进程按 PerMonitorV2 感知 DPI，调用方传入的 px 已是物理像素；MM_TEXT 下 lfHeight = -px
        // 即按像素高度匹配。选 ANTIALIASED_QUALITY 取灰度覆盖度（不用 ClearType 免得带彩边）
        let face: Vec<u16> = "Microsoft YaHei".encode_utf16().chain(std::iter::once(0)).collect();
        let hfont = CreateFontW(
            -px_i,
            0,
            0,
            0,
            font.weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            0,
            PCWSTR(face.as_ptr()),
        );
        if hfont.0.is_null() {
            let _ = DeleteDC(dc);
            return None;
        }
        SelectObject(dc, HGDIOBJ(hfont.0));
        let mut tm = TEXTMETRICW::default();
        if !GetTextMetricsW(dc, &mut tm).as_bool() {
            let _ = DeleteObject(HGDIOBJ(hfont.0));
            let _ = DeleteDC(dc);
            return None;
        }
        let _ = SetBkMode(dc, TRANSPARENT);
        let _ = SetTextColor(dc, COLORREF(0x00FF_FFFF));
        Some(Face {
            dc,
            _hfont: hfont,
            ascent: tm.tmAscent.max(1),
            height: tm.tmHeight.max(1),
        })
    }
}

fn face_for(font: &Font, px: f32) -> Option<Face> {
    let key = (font as *const Font as usize, px.to_bits());
    FACES.with(|m| {
        if let Some(f) = m.borrow().get(&key) {
            return Some(*f);
        }
        let f = create_face(font, px)?;
        m.borrow_mut().insert(key, f);
        Some(f)
    })
}

fn blank(advance: f32) -> Glyph {
    Glyph { width: 0, height: 0, xmin: 0, ymin: 0, advance, bitmap: Vec::new() }
}

fn rasterize(font: &Font, ch: char, px: f32) -> Glyph {
    let Some(face) = face_for(font, px) else {
        return blank(px.max(1.0));
    };
    let mut units_buf = [0u16; 2];
    let units = ch.encode_utf16(&mut units_buf);
    unsafe {
        let mut sz = SIZE::default();
        let _ = GetTextExtentPoint32W(face.dc, units, &mut sz);
        let advance = sz.cx.max(0) as f32;
        // 画布：字形墨迹可能越过前进宽度 / 上升线（重音、标点），四周留半字身余量
        let pad = ((px * 0.5).ceil() as i32).max(4);
        let w = (sz.cx.max(px.round() as i32) + pad * 2).max(1);
        let h = (face.height + pad * 2).max(1);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let Ok(bmp) = CreateDIBSection(Some(face.dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            return blank(advance);
        };
        if bits.is_null() {
            let _ = DeleteObject(HGDIOBJ(bmp.0));
            return blank(advance);
        }
        let pixels = std::slice::from_raw_parts_mut(bits as *mut u32, (w * h) as usize);
        for p in pixels.iter_mut() {
            *p = 0;
        }
        let old = SelectObject(face.dc, HGDIOBJ(bmp.0));
        // (x, y) 为单元格左上角（默认 TA_TOP | TA_LEFT），基线 y = pad + ascent
        let _ = ExtTextOutW(
            face.dc,
            pad,
            pad,
            ETO_OPTIONS(0),
            None,
            PCWSTR(units.as_ptr()),
            units.len() as u32,
            None,
        );
        // 读回灰度覆盖度（白字画在黑底上，R=G=B=覆盖度），裁出墨迹包围盒
        let mut left = w;
        let mut right = -1;
        let mut top = h;
        let mut bottom = -1;
        for yy in 0..h {
            let row = &pixels[(yy * w) as usize..((yy + 1) * w) as usize];
            for xx in 0..w {
                if row[xx as usize] & 0xFF != 0 {
                    left = left.min(xx);
                    right = right.max(xx);
                    top = top.min(yy);
                    bottom = bottom.max(yy);
                }
            }
        }
        let g = if right < left || bottom < top {
            blank(advance)
        } else {
            let gw = (right - left + 1) as usize;
            let gh = (bottom - top + 1) as usize;
            let mut bitmap = vec![0u8; gw * gh];
            for gy in 0..gh {
                for gx in 0..gw {
                    let p = pixels[((top + gy as i32) * w + (left + gx as i32)) as usize];
                    bitmap[gy * gw + gx] = (p & 0xFF) as u8;
                }
            }
            // 与 draw_text_stride 的布局约定对应：墨迹底边距基线 `ymin`、左边距笔位 `xmin`
            Glyph {
                width: gw,
                height: gh,
                xmin: left - pad,
                ymin: (pad + face.ascent - top) - gh as i32,
                advance,
                bitmap,
            }
        };
        SelectObject(face.dc, old);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        g
    }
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
