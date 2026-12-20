//! 平台层 GDI 公共工具：颜色换算、32bpp DIB 描述、复用画布、分层窗口贴图、
//! 字体创建与 DPI 缩放。各浮窗 / 围栏 / 门户 / 设置页共用这一份，避免各写各的样板。

use super::*;
use windows::Win32::Graphics::Gdi::{DC_BRUSH, GetDeviceCaps, LOGPIXELSX, SetDCBrushColor};

/// `[R, G, B]` → Win32 `COLORREF`（0x00BBGGRR）
pub(crate) fn colorref(rgb: [u8; 3]) -> COLORREF {
    COLORREF((rgb[0] as u32) | ((rgb[1] as u32) << 8) | ((rgb[2] as u32) << 16))
}

/// 向白色线性提亮（t=0 原色，t=1 纯白）
pub(crate) fn lighten(base: [u8; 3], t: f32) -> [u8; 3] {
    let t = t.clamp(0.0, 1.0);
    let mix = |v: u8| (v as f32 + (255.0 - v as f32) * t).round().clamp(0.0, 255.0) as u8;
    [mix(base[0]), mix(base[1]), mix(base[2])]
}

/// 32bpp 顶向下（biHeight 为负）DIB 描述，像素内存顺序为 BGRA
pub(crate) fn bmi_32bpp(w: i32, h: i32) -> BITMAPINFO {
    BITMAPINFO {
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
    }
}

/// 预乘 alpha 的分层窗口混合参数（`AC_SRC_OVER` + `AC_SRC_ALPHA`）
pub(crate) fn blend_premul_alpha() -> BLENDFUNCTION {
    BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    }
}

/// 把已渲染好的 DIB（`dc` 选入位图）整块贴到分层窗口的 `(x, y, w, h)` 屏幕区域
pub(crate) unsafe fn present_layered(
    hwnd: HWND,
    dc: HDC,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> windows::core::Result<()> {
    unsafe {
        let dst = POINT { x, y };
        let size = SIZE { cx: w, cy: h };
        let src = POINT { x: 0, y: 0 };
        let blend = blend_premul_alpha();
        UpdateLayeredWindow(
            hwnd,
            None,
            Some(&dst),
            Some(&size),
            Some(dc),
            Some(&src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        )
    }
}

/// 确保复用画布容量不小于 (need_w, need_h)；需要重建时按 max(容量下限, 需求) 分配 DIB。
/// 容量足够时直接复用，避免鼠标移动时反复重建位图。
pub(crate) unsafe fn ensure_surface(
    guard: &mut Option<SelectSurface>,
    need_w: usize,
    need_h: usize,
    cap_w: usize,
    cap_h: usize,
) -> bool {
    unsafe {
        let need_recreate = match guard.as_ref() {
            Some(s) => s.w < need_w || s.h < need_h,
            None => true,
        };
        if !need_recreate {
            return true;
        }
        if let Some(old) = guard.take() {
            let _ = SelectObject(old.dc, HGDIOBJ(old.old as *mut c_void));
            let _ = DeleteObject(HGDIOBJ(old.bmp as *mut c_void));
            let _ = DeleteDC(old.dc);
        }
        let bw = cap_w.max(need_w).max(1);
        let bh = cap_h.max(need_h).max(1);
        let dc = CreateCompatibleDC(None);
        if dc.0.is_null() {
            return false;
        }
        let bmi = bmi_32bpp(bw as i32, bh as i32);
        let mut bits: *mut c_void = std::ptr::null_mut();
        let bmp = match CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(b) => b,
            Err(_) => {
                let _ = DeleteDC(dc);
                return false;
            }
        };
        let old = SelectObject(dc, HGDIOBJ(bmp.0));
        *guard = Some(SelectSurface {
            dc,
            bmp: bmp.0 as isize,
            old: old.0 as isize,
            bits,
            w: bw,
            h: bh,
        });
        true
    }
}

/// 创建指定字族 / 像素高度 / 字重的字体（调用方负责 `DeleteObject`）
pub(crate) unsafe fn create_font(face: &str, px: i32, weight: i32) -> HFONT {
    let face = to_wide(face);
    unsafe {
        CreateFontW(
            -px.max(8),
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            PCWSTR(face.as_ptr()),
        )
    }
}

/// 进程内共享的字体缓存：同一（字族, 像素高度, 字重）只 CreateFontW 一次，进程生命周期内复用。
/// 覆盖门户标签 / 设置页各字号 / 各处统一取字体的场景，避免各模块各写一份缓存（或漏删句柄）。
/// 调用方不得 DeleteObject 返回的句柄。
pub(crate) fn cached_font(face: &'static str, px: i32, weight: i32) -> HFONT {
    use std::collections::HashMap;
    use std::sync::Mutex;
    type FontCache = Mutex<HashMap<(&'static str, i32, i32), isize>>;
    static CACHE: std::sync::OnceLock<FontCache> = std::sync::OnceLock::new();
    let m = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&h) = g.get(&(face, px, weight)) {
        return HFONT(h as *mut c_void);
    }
    let h = unsafe { create_font(face, px, weight) };
    g.insert((face, px, weight), h.0 as isize);
    h
}

/// 缓存单色实心画刷（懒创建，进程生命周期内复用）
pub(crate) fn cached_brush(slot: &AtomicIsize, rgb: [u8; 3]) -> HBRUSH {
    let v = slot.load(Ordering::Relaxed);
    if v != 0 {
        return HBRUSH(v as *mut c_void);
    }
    let b = unsafe { CreateSolidBrush(colorref(rgb)) };
    slot.store(b.0 as isize, Ordering::Relaxed);
    b
}

/// 用 DC 自带库存画刷填充矩形（不创建 / 销毁 GDI 画刷对象）
pub(crate) fn fill_rect_rgb(hdc: HDC, r: &RECT, c: [u8; 3]) {
    unsafe {
        let brush = GetStockObject(DC_BRUSH);
        let old = SelectObject(hdc, brush);
        let _ = SetDCBrushColor(hdc, colorref(c));
        let _ = FillRect(hdc, r, HBRUSH(brush.0));
        SelectObject(hdc, old);
    }
}

/// 系统 DPI 缩放系数（96 DPI = 1.0），`max` 为上限
pub(crate) fn dpi_scale(max: f64) -> f64 {
    unsafe {
        let dc = GetDC(None);
        if dc.0.is_null() {
            return 1.0;
        }
        let dpi = GetDeviceCaps(Some(dc), LOGPIXELSX);
        ReleaseDC(None, dc);
        if dpi > 0 { (dpi as f64 / 96.0).clamp(0.75, max) } else { 1.0 }
    }
}
