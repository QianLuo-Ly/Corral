//! 绘制钩子辅助：覆盖 / 隐藏区域、标题行高与项位置、DIB 块位图。

use crate::*;

// ---------------------------------------------------------------- 绘制钩子（shell UI 线程）

/// 所有面板可见区域合并成的区域（设备坐标，用于盖住非归属桌面图标）
pub(crate) unsafe fn cover_region(snap: &Snap, out_wo: POINT) -> HRGN {
    unsafe {
        let rgn = CreateRectRgn(0, 0, 0, 0);
        if rgn.0.is_null() {
            return rgn;
        }
        // 复用一个临时 region 做并集：不每块覆盖矩形都 CreateRectRgn / DeleteObject 一次
        let tmp = CreateRectRgn(0, 0, 0, 0);
        for i in 0..snap.cover_count {
            let c = snap.cover[i];
            let l = c[0] - out_wo.x;
            let t = c[1] - out_wo.y;
            if !tmp.0.is_null() {
                let _ = SetRectRgn(tmp, l, t, l + c[2], t + c[3]);
                let _ = CombineRgn(Some(rgn), Some(rgn), Some(tmp), RGN_OR);
            } else {
                let one = CreateRectRgn(l, t, l + c[2], t + c[3]);
                if !one.0.is_null() {
                    let _ = CombineRgn(Some(rgn), Some(rgn), Some(one), RGN_OR);
                    let _ = DeleteObject(HGDIOBJ(one.0));
                }
            }
        }
        if !tmp.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(tmp.0));
        }
        rgn
    }
}

/// 所有隐藏矩形（折叠 / 卷帘未展开区）合并成的区域（设备坐标，用于把归属图标裁到可见区）
pub(crate) unsafe fn hidden_region(snap: &Snap, out_wo: POINT) -> HRGN {
    unsafe {
        let rgn = CreateRectRgn(0, 0, 0, 0);
        if rgn.0.is_null() {
            return rgn;
        }
        let tmp = CreateRectRgn(0, 0, 0, 0);
        for i in 0..snap.hidden_count {
            let h = snap.hidden[i];
            let l = h[0] - out_wo.x;
            let t = h[1] - out_wo.y;
            if !tmp.0.is_null() {
                let _ = SetRectRgn(tmp, l, t, l + h[2], t + h[3]);
                let _ = CombineRgn(Some(rgn), Some(rgn), Some(tmp), RGN_OR);
            } else {
                let one = CreateRectRgn(l, t, l + h[2], t + h[3]);
                if !one.0.is_null() {
                    let _ = CombineRgn(Some(rgn), Some(rgn), Some(one), RGN_OR);
                    let _ = DeleteObject(HGDIOBJ(one.0));
                }
            }
        }
        if !tmp.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(tmp.0));
        }
        rgn
    }
}

/// 把一块矩形并入已有 region，复用临时 region 避免逐块分配 GDI 对象
pub(crate) unsafe fn add_rect_rgn_reuse(rgn: HRGN, tmp: HRGN, r: RECT) {
    unsafe {
        if r.right <= r.left || r.bottom <= r.top {
            return;
        }
        if !tmp.0.is_null() {
            let _ = SetRectRgn(tmp, r.left, r.top, r.right, r.bottom);
            let _ = CombineRgn(Some(rgn), Some(rgn), Some(tmp), RGN_OR);
        } else {
            add_rect_rgn(rgn, r);
        }
    }
}

pub(crate) fn shift_rect(r: RECT, dx: i32, dy: i32) -> RECT {
    RECT { left: r.left + dx, top: r.top + dy, right: r.right + dx, bottom: r.bottom + dy }
}

pub(crate) const LVM_GETITEMPOSITION: u32 = 0x1010;
pub(crate) const LVM_GETITEMRECT: u32 = 0x100E;

/// 桌面图标标题字体的一行高度（像素）。Explorer 自己给图标标签换行排版，长文件名会画出很多行；
/// 按格子裁剪时对齐到整数行边界，避免把最后一行切成半截字。
pub(crate) unsafe fn icon_title_line_h() -> i32 {
    static LINE_H: AtomicI32 = AtomicI32::new(0);
    let cached = LINE_H.load(Ordering::Relaxed);
    if cached > 0 {
        return cached;
    }
    let mut line = 17i32;
    unsafe {
        use windows::Win32::Graphics::Gdi::{
            CreateFontIndirectW, GetTextMetricsW, LOGFONTW, TEXTMETRICW,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            SPI_GETICONTITLELOGFONT, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
        };
        let mut lf = LOGFONTW::default();
        let ok = SystemParametersInfoW(
            SPI_GETICONTITLELOGFONT,
            std::mem::size_of::<LOGFONTW>() as u32,
            Some(&mut lf as *mut LOGFONTW as *mut core::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok();
        if ok {
            let font = CreateFontIndirectW(&lf);
            if !font.0.is_null() {
                let dc = GetDC(None);
                if !dc.0.is_null() {
                    let old = SelectObject(dc, HGDIOBJ(font.0));
                    let mut tm = TEXTMETRICW::default();
                    if GetTextMetricsW(dc, &mut tm).as_bool() {
                        let h = tm.tmHeight + tm.tmExternalLeading;
                        if h > 0 {
                            line = h;
                        }
                    }
                    SelectObject(dc, old);
                    let _ = ReleaseDC(None, dc);
                }
                let _ = DeleteObject(HGDIOBJ(font.0));
            }
        }
    }
    LINE_H.store(line, Ordering::Relaxed);
    line
}

/// 某一项的标签区域上沿（ListView 客户区坐标）：LVM_GETITEMRECT 入参 rc.left = LVIR_LABEL(2)
pub(crate) unsafe fn item_label_top(lv: HWND, spec: usize) -> Option<i32> {
    unsafe {
        let mut rc = RECT { left: 2, top: 0, right: 0, bottom: 0 };
        let ok = SendMessageW(
            lv,
            LVM_GETITEMRECT,
            Some(WPARAM(spec)),
            Some(LPARAM(&mut rc as *mut RECT as isize)),
        )
        .0 != 0;
        (ok && rc.bottom > rc.top).then_some(rc.top)
    }
}

/// 把共享内存里的一张 0xFFRRGGBB 图像按裁剪框 blit 到 hdc（只画 clip 内那部分）
pub(crate) unsafe fn draw_dib_rect(hdc: HDC, base: *const u8, off: u32, img_w: i32, img_h: i32, dx: i32, dy: i32, clip: &RECT) {
    unsafe {
        if off == 0 || img_w <= 0 || img_h <= 0 || img_w > 4096 || img_h > 4096 {
            return;
        }
        let l = dx.max(clip.left);
        let t = dy.max(clip.top);
        let r = (dx + img_w).min(clip.right);
        let b = (dy + img_h).min(clip.bottom);
        if l >= r || t >= b {
            return;
        }
        let sx = (l - dx) as usize;
        let sy = (t - dy) as usize;
        let sw = r - l;
        let sh = b - t;
        let bmi = bmi_32bpp(img_w, img_h);
        let pixels = base
            .add(off as usize)
            .add(sy * img_w as usize * 4 + sx * 4);
        let _ = StretchDIBits(
            hdc,
            l,
            t,
            sw,
            sh,
            0,
            0,
            sw,
            sh,
            Some(pixels as *const c_void),
            &bmi,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
    }
}