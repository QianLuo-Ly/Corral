//! Folder Portal 绘制：字体缓存、图标 + 标签绘制、背景合成与双缓冲。

use super::*;

// ---------------------------------------------------------------- 字体

pub(super) fn label_font(px: i32) -> HFONT {
    static F: OnceLock<Mutex<(i32, isize)>> = OnceLock::new();
    let m = F.get_or_init(|| Mutex::new((0, 0)));
    let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
    if g.0 == px && g.1 != 0 {
        return HFONT(g.1 as *mut c_void);
    }
    if g.1 != 0 {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(g.1 as *mut c_void));
        }
        g.1 = 0;
    }
    let hf = unsafe { create_font("Microsoft YaHei", px, 400) };
    g.0 = px;
    g.1 = hf.0 as isize;
    hf
}

// ---------------------------------------------------------------- 绘制

pub(super) unsafe fn draw_text_centered(hdc: HDC, text: &str, rc: RECT, flags: u32) {
    unsafe {
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        if wide.is_empty() {
            return;
        }
        let mut rc = rc;
        DrawTextW(hdc, &mut wide, &mut rc, DRAW_TEXT_FORMAT(flags));
    }
}

pub(super) fn fill_rect_solid(hdc: HDC, rc: &RECT, rgb: [u8; 3]) {
    if rc.right <= rc.left || rc.bottom <= rc.top {
        return;
    }
    fill_rect_rgb(hdc, rc, rgb);
}

/// 用与围栏面板完全相同的算法合成内容区背景（模糊壁纸 + 半透明圆角面板主体）
#[allow(clippy::too_many_arguments)]
pub(super) fn build_backdrop(
    a: &app::App,
    f: &FenceConfig,
    vis_h: i32,
    row0: i32,
    screen_y: i32,
    w: i32,
    h: i32,
    mica: bool,
    tint: [u8; 3],
) -> Vec<u32> {
    let full = paint::render_fence_base_ex(f, Some(vis_h), &[]);
    let fw = full.w;
    let ch = h.max(0) as usize;
    if fw != w.max(0) as usize || ch == 0 {
        return vec![0xFF20_2028u32; (w.max(1) * h.max(1)) as usize];
    }
    let r0 = row0.max(0) as usize;
    let avail = full.data.len() / fw;
    let mut data = vec![0u32; fw * ch];
    for y in 0..ch {
        let sy = r0 + y;
        if sy < avail {
            data[y * fw..(y + 1) * fw].copy_from_slice(&full.data[sy * fw..(sy + 1) * fw]);
        }
    }
    let sub = paint::Frame { w: fw, h: ch, data };
    match a.wallpaper.as_ref() {
        Some(wp) => {
            let style = paint::BackdropStyle { mica, tint };
            paint::composite_opaque_style(&sub, wp, f.x, screen_y, style)
        }
        None => blend_over_solid(&sub.data, fw, ch, [32, 32, 40]),
    }
}

pub(super) unsafe fn draw_content(
    mem: HDC,
    layout: &GridLayout,
    p: &Portal,
    w: i32,
    h: i32,
    base: [u8; 3],
) {
    unsafe {
        let font = label_font(layout.font_px);
        let old_font = if !font.0.is_null() { Some(SelectObject(mem, HGDIOBJ(font.0))) } else { None };
        let _ = SetBkMode(mem, TRANSPARENT);
        let _ = SetTextColor(mem, colorref([242, 245, 249]));

        // 选中 / 悬停高亮底
        if let Some(sel) = p.selected
            && sel < p.entries.len() {
                let (cx, cy) = layout.cell_xy(sel as i32, p.scroll);
                let rc = RECT {
                    left: (cx + 3).max(0),
                    top: (cy + 2).max(0),
                    right: (cx + layout.cell_w - 3).min(w),
                    bottom: (cy + layout.cell_h - 2).min(h),
                };
                fill_rect_solid(mem, &rc, lighten(base, 0.20));
            }
        if let Some(hv) = p.hover
            && Some(hv) != p.selected && hv < p.entries.len() {
                let (cx, cy) = layout.cell_xy(hv as i32, p.scroll);
                let rc = RECT {
                    left: (cx + 3).max(0),
                    top: (cy + 2).max(0),
                    right: (cx + layout.cell_w - 3).min(w),
                    bottom: (cy + layout.cell_h - 2).min(h),
                };
                fill_rect_solid(mem, &rc, lighten(base, 0.08));
            }

        if !p.readable {
            let rc = RECT { left: 8, top: (h / 2 - 12).max(0), right: (w - 8).max(9), bottom: (h / 2 + 12).min(h) };
            draw_text_centered(
                mem,
                "文件夹不存在或无法访问",
                rc,
                (DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX).0,
            );
        } else if p.entries.is_empty() {
            let rc = RECT { left: 8, top: (h / 2 - 12).max(0), right: (w - 8).max(9), bottom: (h / 2 + 12).min(h) };
            draw_text_centered(
                mem,
                "此文件夹为空",
                rc,
                (DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX).0,
            );
        } else {
            let max_units = (((layout.cell_w - 6).max(8) as f32) / (layout.font_px as f32 * 0.55))
                .floor()
                .max(3.0) as usize;
            let total_rows = layout.total_rows(p.entries.len());
            let first_row = p.scroll.max(0);
            let last_row = (p.scroll + layout.vis_rows).min(total_rows);
            let mut idx = first_row * layout.cols;
            let end = (last_row * layout.cols).min(p.entries.len() as i32);
            while idx < end {
                let (cx, cy) = layout.cell_xy(idx, p.scroll);
                if cy + layout.cell_h > 0 && cy < h {
                    let entry = &p.entries[idx as usize];
                    let full = Path::new(&p.path).join(&entry.name);
                    let full_str = full.to_string_lossy();
                    let key = icon_cache_key(&entry.name, entry.is_dir, &full_str);
                    let hicon = get_icon(&key, &full_str, entry.is_dir);
                    let ix = cx + (layout.cell_w - layout.icon) / 2;
                    let iy = cy + 6;
                    if hicon != 0 {
                        let _ = DrawIconEx(
                            mem,
                            ix,
                            iy,
                            HICON(hicon as *mut c_void),
                            layout.icon,
                            layout.icon,
                            0,
                            None,
                            DI_NORMAL,
                        );
                    }
                    let lines = wrap_label(&entry.name, max_units, 2);
                    let mut ty = iy + layout.icon + 3;
                    for line in &lines {
                        if ty >= h || ty + layout.line_h <= 0 {
                            ty += layout.line_h;
                            continue;
                        }
                        let rc = RECT {
                            left: cx + 2,
                            top: ty,
                            right: (cx + layout.cell_w - 2).max(cx + 3),
                            bottom: ty + layout.line_h,
                        };
                        draw_text_centered(
                            mem,
                            line,
                            rc,
                            (DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX).0,
                        );
                        ty += layout.line_h;
                    }
                }
                idx += 1;
            }
            // 细滚动条（内容溢出时）
            if total_rows > layout.vis_rows {
                let track_top = GRID_PAD_Y;
                let track_bottom = (h - GRID_PAD_Y).max(track_top + 8);
                let track_h = (track_bottom - track_top).max(1);
                let frac = (layout.vis_rows as f32 / total_rows as f32).clamp(0.05, 1.0);
                let thumb_h = ((track_h as f32) * frac).round().clamp(12.0, track_h as f32) as i32;
                let max_scroll = layout.max_scroll(p.entries.len()).max(1);
                let pos = ((p.scroll as f32 / max_scroll as f32) * (track_h - thumb_h) as f32).round() as i32;
                let track = RECT { left: w - 6, top: track_top, right: w - 3, bottom: track_bottom };
                fill_rect_solid(mem, &track, lighten(base, 0.10));
                let thumb = RECT {
                    left: w - 6,
                    top: track_top + pos,
                    right: w - 3,
                    bottom: track_top + pos + thumb_h,
                };
                fill_rect_solid(mem, &thumb, lighten(base, 0.42));
            }
        }

        if let Some(old) = old_font {
            SelectObject(mem, old);
        }
    }
}

pub(super) unsafe fn paint_portal(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        paint_client(hwnd, hdc);
        let _ = EndPaint(hwnd, &ps);
    }
}

pub(super) unsafe fn paint_client(hwnd: HWND, hdc: HDC) {
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
        if w <= 2 || h <= 2 {
            return;
        }
        let Some(cellc) = app::try_app() else { return };
        let Ok(a) = cellc.try_borrow() else { return };
        let fid = {
            let g = lock_mgr();
            g.portals.iter().find(|(_, p)| p.hwnd == hwnd.0 as isize).map(|(id, _)| *id)
        };
        let Some(fid) = fid else { return };
        let Some(f) = a.fence(fid) else { return };
        let (cw, ch) = (a.fence_cell_w.max(64), a.fence_cell_h.max(64));
        let layout = grid_layout(w, h, cw, ch);
        let vis_h = a
            .rollup_anims
            .get(&fid)
            .map(|x| x.current_h())
            .unwrap_or_else(|| if f.collapsed { TITLE_H } else { f.h });
        // 背景切片与围栏面板渲染器保持同一套标题带位置（render_fence_base_ex 按 titlebar_at_bottom 放标题带），
        // 这样门户背景与底下的面板像素逐像素一致
        let render_bottom_title = f.titlebar_at_bottom();
        let row0 = if render_bottom_title { 0 } else { TITLE_H };
        let screen_y = if render_bottom_title { f.y } else { f.y + TITLE_H };
        let edge = render_bottom_title;
        let mica = a.cfg.settings.mica;
        let tint = if mica { appearance::system_accent() } else { [0, 0, 0] };
        let wall_gen = a.wallpaper.as_ref().map(|wp| wp.generation).unwrap_or(0);
        let base = appearance::effective_base(f);
        let bg_key = BgKey {
            w,
            h,
            vis_h,
            row0,
            screen_y,
            edge,
            color: f.color,
            custom: f.custom_color,
            hue: f.hue_shift.to_bits(),
            sat: f.saturation.to_bits(),
            bri: f.brightness.to_bits(),
            opacity: f.opacity.to_bits(),
            mica,
            tint,
            wall_gen,
        };

        let mut g = lock_mgr();
        let Some(p) = g.portals.get_mut(&fid) else { return };
        let total_rows = layout.total_rows(p.entries.len());
        p.scroll = clamp_scroll_row(p.scroll, total_rows, layout.vis_rows);
        let cached = matches!(p.bg.as_ref(), Some((k, d)) if *k == bg_key && d.len() == (w as usize * h as usize));
        if !cached {
            let bg = build_backdrop(&a, f, vis_h, row0, screen_y, w, h, mica, tint);
            p.bg = Some((bg_key, bg));
        }
        let Some((_, bg)) = p.bg.as_ref() else { return };
        if bg.len() != (w as usize * h as usize) {
            return;
        }

        let mem = CreateCompatibleDC(Some(hdc));
        if mem.0.is_null() {
            return;
        }
        let bmp = CreateCompatibleBitmap(hdc, w, h);
        if bmp.0.is_null() {
            let _ = DeleteDC(mem);
            return;
        }
        let old_bmp = SelectObject(mem, HGDIOBJ(bmp.0));
        let bmi = bmi_32bpp(w, h);
        let _ = StretchDIBits(
            mem,
            0,
            0,
            w,
            h,
            0,
            0,
            w,
            h,
            Some(bg.as_ptr() as *const c_void),
            &bmi,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
        draw_content(mem, &layout, p, w, h, base);
        let _ = BitBlt(hdc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old_bmp);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(mem);
    }
}
