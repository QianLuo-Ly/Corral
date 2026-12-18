use super::*;
pub(crate) fn post_refresh_for_drag() {
    let id = { app::app().borrow().drag.map(|d| d.fence_id) };
    if let Some(id) = id {
        if !DRAG_DIRTY.swap(true, Ordering::Relaxed) {
            post_to_fence(id, WM_APP_REFRESH);
        }
    }
}

// ---------------------------------------------------------------- 右键拖框选择框（创建分区预览）

/// 开始拖框时抓一份桌面快照：未归属图标中心（预览计数）+ 可吸附线（图标格、围栏边、屏幕边）
pub(crate) fn build_draft_snap() -> DraftSnap {
    // 吸附参考线用虚拟屏边界（所有显示器并集，含副屏负坐标），而非仅主屏
    let (vx, vy, vw, vh) = virtual_screen();
    let a = app::app().borrow();
    let cw = a.cell_w.max(1);
    let ch = a.cell_h.max(1);
    let mut snap = DraftSnap {
        free_centers: Vec::new(),
        xs: vec![vx, vx + vw],
        ys: vec![vy, vy + vh],
    };
    for f in &a.cfg.fences {
        snap.xs.push(f.x);
        snap.xs.push(f.x + f.w);
        snap.ys.push(f.y);
        snap.ys.push(f.y + f.display_h());
    }
    for (name, sx, sy) in &a.icon_screen {
        snap.xs.push(*sx);
        snap.xs.push(*sx + cw);
        snap.ys.push(*sy);
        snap.ys.push(*sy + ch);
        let owned = a.cfg.fences.iter().any(|f| f.icons.iter().any(|n| n == name));
        if !owned {
            snap.free_centers.push((*sx + cw / 2, *sy + ch / 2));
        }
    }
    snap
}

fn snap_edge(v: i32, lines: &[i32], dist: i32) -> i32 {
    let mut best = v;
    let mut bd = dist + 1;
    for &l in lines {
        let d = (v - l).abs();
        if d < bd {
            bd = d;
            best = l;
        }
    }
    if bd <= dist { best } else { v }
}

/// 先在原始框的四条边上找最近吸附线（屏幕边 / 已有围栏边 / 图标格线，阈值 8px，按住 Alt 关闭），
/// 再交给 App 补足最小尺寸并限制在虚拟屏内。`screen` 为虚拟屏 (x, y, w, h)。
pub(crate) fn snapped_draft(
    a: (i32, i32),
    b: (i32, i32),
    snap: &DraftSnap,
    alt: bool,
    screen: (i32, i32, i32, i32),
) -> (i32, i32, i32, i32) {
    let mut l = a.0.min(b.0);
    let mut r = a.0.max(b.0);
    let mut t = a.1.min(b.1);
    let mut bo = a.1.max(b.1);
    if !alt {
        let sl = snap_edge(l, &snap.xs, 8);
        let sr = snap_edge(r, &snap.xs, 8);
        let st = snap_edge(t, &snap.ys, 8);
        let sb = snap_edge(bo, &snap.ys, 8);
        if sr > sl {
            l = sl;
            r = sr;
        }
        if sb > st {
            t = st;
            bo = sb;
        }
    }
    app::App::draft_rect_from_edges(a.0, a.1, b.0, b.1, l, t, r, bo, screen)
}

pub(crate) fn preview_count(rect: (i32, i32, i32, i32), snap: &DraftSnap) -> usize {
    let (x, y, w, h) = rect;
    snap.free_centers
        .iter()
        .filter(|(cx, cy)| *cx >= x && *cx < x + w && *cy >= y && *cy < y + h)
        .count()
}

// ---------------------------------------------------------------- 底部提示条（框选散图标）

/// 屏幕底部「从这些图标创建桌面分区」提示条窗口句柄（与选区窗同用 selection_class，但独立定位）
static BANNER_HWND: AtomicIsize = AtomicIsize::new(0);
/// 最近一次渲染的提示条状态：(work l, t, r, b, count, dpi)，鼠标高频移动时据此跳过重复贴图
static BANNER_LAST: Mutex<Option<(i32, i32, i32, i32, usize, u32)>> = Mutex::new(None);
/// 提示条专用小画布（复用 DIB，容量按 64px/16px 向上取整，避免计数位数变化反复重建）
static BANNER_SURF: Mutex<Option<SelectSurface>> = Mutex::new(None);

/// 创建/复用屏幕最上层的底部提示条窗口
unsafe fn ensure_banner_window() -> Option<HWND> {
    unsafe {
        let cur = BANNER_HWND.load(Ordering::Relaxed);
        if cur != 0 && IsWindow(Some(hwnd_from(cur))).as_bool() {
            return Some(hwnd_from(cur));
        }
        let hinst = HINSTANCE(GetModuleHandleW(None).ok()?.0);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            selection_class(),
            w!("CorralSelectBanner"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(hinst),
            None,
        )
        .ok()?;
        BANNER_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 1, 1, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        Some(hwnd)
    }
}

/// 把提示条渲染进复用的小 DIB，再用 UpdateLayeredWindow 贴到 (x, y) 处的 win_w×win_h 区域
unsafe fn present_banner(hwnd: HWND, x: i32, y: i32, win_w: i32, win_h: i32, count: usize, scale: f32) {
    unsafe {
        let w = win_w as usize;
        let h = win_h as usize;
        if w == 0 || h == 0 {
            return;
        }
        let mut guard = match BANNER_SURF.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        let cap_w = w.next_multiple_of(64).max(64);
        let cap_h = h.next_multiple_of(16).max(16);
        if !ensure_surface(&mut guard, w, h, cap_w, cap_h) {
            return;
        }
        let s = match guard.as_ref() {
            Some(s) => s,
            None => return,
        };
        let buf = std::slice::from_raw_parts_mut(s.bits as *mut u32, s.w * s.h);
        paint::Frame::render_select_banner(buf, s.w, w, h, count, scale);
        let dst = POINT { x, y };
        let size = SIZE { cx: win_w, cy: win_h };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = UpdateLayeredWindow(
            hwnd,
            None,
            Some(&dst),
            Some(&size),
            Some(s.dc),
            Some(&src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
    }
}

unsafe fn hide_banner() {
    unsafe {
        let h = BANNER_HWND.load(Ordering::Relaxed);
        if h != 0 {
            let _ = ShowWindow(hwnd_from(h), SW_HIDE);
        }
        if let Ok(mut last) = BANNER_LAST.lock() {
            *last = None;
        }
    }
}

/// 框选含散图标（count > 0）时，在选区所在显示器工作区底部居中显示提示条；
/// count == 0 或选区为空时隐藏。同一 (工作区, count, DPI) 只贴图一次，避免鼠标移动时重复渲染。
unsafe fn update_selection_banner(rect: (i32, i32, i32, i32), count: usize) {
    unsafe {
        if count == 0 || rect.2 <= 0 || rect.3 <= 0 {
            hide_banner();
            return;
        }
        let (x, y, w, h) = rect;
        let ms = monitors();
        let (work, dpi) = match monitor_for_rect(&ms, (x, y, x + w, y + h)).and_then(|i| ms.get(i)) {
            Some(m) => (m.work, m.dpi),
            None => (work_area(), 96),
        };
        let key = (work.0, work.1, work.2, work.3, count, dpi);
        let cur = BANNER_HWND.load(Ordering::Relaxed);
        let same = match BANNER_LAST.lock() {
            Ok(g) => *g == Some(key),
            Err(_) => false,
        };
        if same && cur != 0 && IsWindow(Some(hwnd_from(cur))).as_bool() {
            return;
        }
        let Some(hwnd) = ensure_banner_window() else {
            return;
        };
        let scale = (dpi as f32 / 96.0).clamp(1.0, 2.0);
        let (win_w, win_h) = paint::Frame::select_banner_size(count, scale);
        if win_w <= 0 || win_h <= 0 {
            hide_banner();
            return;
        }
        let (bx, by) = paint::Frame::select_banner_origin(work, win_w, win_h);
        present_banner(hwnd, bx, by, win_w, win_h, count, scale);
        let _ = ShowWindow(hwnd, SW_SHOWNA);
        if let Ok(mut last) = BANNER_LAST.lock() {
            *last = Some(key);
        }
    }
}

/// 创建/复用屏幕最上层的半透明预览窗口
unsafe fn ensure_select_window() -> Option<HWND> {
    unsafe {
        let cur = SELECT_HWND.load(Ordering::Relaxed);
        if cur != 0 && IsWindow(Some(hwnd_from(cur))).as_bool() {
            return Some(hwnd_from(cur));
        }
        let hinst = HINSTANCE(GetModuleHandleW(None).ok()?.0);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            selection_class(),
            w!("CorralSelect"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(hinst),
            None,
        )
        .ok()?;
        SELECT_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 1, 1, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        Some(hwnd)
    }
}

/// 确保复用画布容量不小于 (need_w, need_h)；需要重建时按 max(容量下限, 需求) 分配 DIB。
/// 容量足够时直接复用，避免鼠标移动时反复重建位图。
unsafe fn ensure_surface(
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
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: bw as i32,
                biHeight: -(bh as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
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

/// 把预览面板渲染进复用的整屏 DIB，再用 UpdateLayeredWindow 贴到选区位置（同时更新窗口位置与尺寸）
unsafe fn present_selection(hwnd: HWND, rect: (i32, i32, i32, i32), count: usize) {
    unsafe {
        let (x, y, w, h) = rect;
        if w <= 0 || h <= 0 {
            return;
        }
        let pad = paint::SELECT_PAD;
        let win_w = (w + pad * 2) as usize;
        let win_h = (h + pad * 2) as usize;
        let mut guard = match SELECT_SURF.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        // DIB 容量按虚拟屏尺寸（多屏并集可能远大于主屏；选区预览可跨屏）
        let (_, _, vw, vh) = virtual_screen();
        let cap_w = (vw.max(1) as usize) + pad as usize * 2;
        let cap_h = (vh.max(1) as usize) + pad as usize * 2;
        if !ensure_surface(&mut guard, win_w, win_h, cap_w, cap_h) {
            return;
        }
        let s = match guard.as_ref() {
            Some(s) => s,
            None => return,
        };
        let buf = std::slice::from_raw_parts_mut(s.bits as *mut u32, s.w * s.h);
        paint::render_select_preview(buf, s.w, w as usize, h as usize, count);
        let dst = POINT { x: x - pad, y: y - pad };
        let size = SIZE { cx: win_w as i32, cy: win_h as i32 };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = UpdateLayeredWindow(
            hwnd,
            None,
            Some(&dst),
            Some(&size),
            Some(s.dc),
            Some(&src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
    }
}

pub(crate) unsafe fn update_selection_overlay(rect: (i32, i32, i32, i32), count: usize) {
    unsafe {
        if let Some(hwnd) = ensure_select_window() {
            let _ = ShowWindow(hwnd, SW_SHOWNA);
            present_selection(hwnd, rect, count);
        }
        update_selection_banner(rect, count);
    }
}

pub(crate) unsafe extern "system" fn select_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

pub(crate) unsafe fn hide_selection_overlay() {
    unsafe {
        let h = SELECT_HWND.load(Ordering::Relaxed);
        if h != 0 {
            let _ = ShowWindow(hwnd_from(h), SW_HIDE);
        }
        hide_banner();
        if let Ok(mut last) = SELECT_LAST.lock() {
            *last = None;
        }
    }
}
