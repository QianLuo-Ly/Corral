//! 拖放落点高亮卡片（对标 Fences 7）：拖动桌面图标悬停在某个围栏内容区上方时，
//! 在目标图标格上盖一张圆角半透明高亮卡片（围栏有效底色提亮填充 + 细亮边），
//! 提示松手后图标会落到哪一格；松手 / 移出围栏 / 取消拖动后立即隐藏。
//!
//! 窗口与选区预览 / 底部提示条同款：分层透明、置顶、点击穿透（`WS_EX_LAYERED |
//! WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT`，`WS_POPUP`，复用 `SELECT_CLASS`），
//! 只在拖动期间显示。落点几何由 `App::drop_hover_at` 纯函数给出（含折叠态 / 标题栏在底部 /
//! 卷帘动画高度 / 速隐 / 多屏坐标 / `scroll_row`），这里只负责窗口生命周期、像素渲染与去重：
//! 目标格（围栏 id + 矩形 + 底色）没变时不重复贴图；DIB 按容量复用，不反复重建位图。

use super::*;

/// 高亮卡片在目标格四边内缩的像素（给圆角 / 描边的抗锯齿留出透明边）
const HL_INSET: f32 = 2.0;
/// 卡片圆角半径
const HL_RADIUS: f32 = 12.0;
/// 填充色：围栏有效底色向白提亮的比例
const HL_FILL_LIGHTEN: f32 = 0.50;
/// 填充不透明度（柔和提亮，图标仍由 Explorer 画在浮窗之上 / 下方可见）
const HL_FILL_ALPHA: f32 = 0.24;
/// 亮边色：更亮一档
const HL_BORDER_LIGHTEN: f32 = 0.82;
/// 亮边不透明度与线宽
const HL_BORDER_ALPHA: f32 = 0.62;
const HL_BORDER_W: f32 = 1.8;

/// 向白色线性提亮（t=0 原色，t=1 纯白）
fn lighten(c: [u8; 3], t: f32) -> [u8; 3] {
    let t = t.clamp(0.0, 1.0);
    let mix = |v: u8| (v as f32 + (255.0 - v as f32) * t).round().clamp(0.0, 255.0) as u8;
    [mix(c[0]), mix(c[1]), mix(c[2])]
}

/// 把落点高亮卡片画进预乘 BGRA 缓冲：窗口 w×h 即目标格矩形，先清空左上 w×h 区域，
/// 再画一张内缩圆角卡片（围栏底色提亮填充 + 细亮边）。纯像素函数，单测直接验证。
pub(crate) fn render_drop_highlight(buf: &mut [u32], stride: usize, w: usize, h: usize, base: [u8; 3]) {
    if stride < w || w == 0 || h == 0 || buf.len() < stride * h {
        return;
    }
    // 窗口尺寸随目标格变化而复用同一块 DIB：必须先清掉旧帧残留（含之前更大的卡片）
    for row in 0..h {
        buf[row * stride..row * stride + w].fill(0);
    }
    let inset = HL_INSET.min(w as f32 * 0.25).min(h as f32 * 0.25);
    let cw = w as f32 - inset * 2.0;
    let ch = h as f32 - inset * 2.0;
    if cw <= 0.0 || ch <= 0.0 {
        return;
    }
    let radius = HL_RADIUS.min(cw * 0.5).min(ch * 0.5);
    let fill = (lighten(base, HL_FILL_LIGHTEN), HL_FILL_ALPHA);
    let border = (lighten(base, HL_BORDER_LIGHTEN), HL_BORDER_ALPHA);
    let x0 = (inset - 1.0).floor().max(0.0) as usize;
    let y0 = (inset - 1.0).floor().max(0.0) as usize;
    let x1 = ((inset + cw + 1.0).ceil() as usize).min(w);
    let y1 = ((inset + ch + 1.0).ceil() as usize).min(h);
    for py in y0..y1 {
        let row = py * stride;
        for px in x0..x1 {
            let d = paint::sd_round_rect(px as f32 + 0.5, py as f32 + 0.5, inset, inset, cw, ch, radius);
            paint::blend_shape_px(&mut buf[row + px], d, fill, border, HL_BORDER_W);
        }
    }
}

/// 高亮浮窗句柄（0 = 尚未创建）
static HL_HWND: AtomicIsize = AtomicIsize::new(0);
/// 当前是否处于显示状态：隐藏路径据此 O(1) 早退（鼠标钩子每次移动都会调用）
static HL_SHOWN: AtomicBool = AtomicBool::new(false);
/// 最近一次贴图的内容指纹：围栏 id + 目标格下标 + 矩形 + 底色；未变化时鼠标移动不重渲染
#[derive(Clone, Copy, PartialEq, Eq)]
struct HlKey {
    fence_id: u32,
    index: i32,
    rect: (i32, i32, i32, i32),
    color: [u8; 3],
}
static HL_LAST: Mutex<Option<HlKey>> = Mutex::new(None);
/// 高亮卡片专用小画布（复用 DIB，容量按 64px 向上取整，避免换格时反复重建位图）
static HL_SURF: Mutex<Option<SelectSurface>> = Mutex::new(None);

/// 创建 / 复用最上层的点击穿透高亮浮窗
unsafe fn ensure_hl_window() -> Option<HWND> {
    unsafe {
        let cur = HL_HWND.load(Ordering::Relaxed);
        if cur != 0 && IsWindow(Some(hwnd_from(cur))).as_bool() {
            return Some(hwnd_from(cur));
        }
        let hinst = HINSTANCE(GetModuleHandleW(None).ok()?.0);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            selection_class(),
            w!("CorralDropHighlight"),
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
        HL_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 1, 1, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        Some(hwnd)
    }
}

/// 确保复用画布容量不小于 (need_w, need_h)；容量足够时直接复用，避免每次鼠标移动重建位图
unsafe fn ensure_hl_surface(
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

/// 把高亮卡片渲染进复用的小 DIB，再用 UpdateLayeredWindow 贴到 (x, y) 处的 w×h 目标格区域
unsafe fn present_drop_highlight(hwnd: HWND, x: i32, y: i32, w: i32, h: i32, base: [u8; 3]) {
    unsafe {
        let wu = w as usize;
        let hu = h as usize;
        if wu == 0 || hu == 0 {
            return;
        }
        let mut guard = match HL_SURF.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        let cap_w = wu.next_multiple_of(64).max(128);
        let cap_h = hu.next_multiple_of(16).max(128);
        if !ensure_hl_surface(&mut guard, wu, hu, cap_w, cap_h) {
            return;
        }
        let s = match guard.as_ref() {
            Some(s) => s,
            None => return,
        };
        let buf = std::slice::from_raw_parts_mut(s.bits as *mut u32, s.w * s.h);
        render_drop_highlight(buf, s.w, wu, hu, base);
        let dst = POINT { x, y };
        let size = SIZE { cx: w, cy: h };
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

/// 鼠标拖动图标时按当前指针位置更新高亮：命中围栏目标格则显示 / 更新，否则隐藏。
/// - 目标格（围栏 id + 下标 + 矩形 + 底色）未变化时不重渲染（鼠标在格内移动零开销）；
/// - 高亮只在目标格变化时用 UpdateLayeredWindow 重贴，小画布 DIB 复用；
/// - 钩子回调里可能撞上主线程持有 App 可变借用：借不到就跳过本拍（不隐藏，下一拍自愈）。
pub(crate) unsafe fn update_drop_highlight(pt: (i32, i32)) {
    unsafe {
        let hover = match app::try_app() {
            Some(cell) => match cell.try_borrow() {
                Ok(a) => a.drop_hover_at(pt.0, pt.1),
                Err(_) => return,
            },
            None => None,
        };
        let Some(h) = hover else {
            hide_drop_highlight();
            return;
        };
        let key = HlKey {
            fence_id: h.fence_id,
            index: h.index,
            rect: h.rect,
            color: h.color,
        };
        if HL_SHOWN.load(Ordering::Acquire) {
            let same = HL_LAST.lock().map(|g| *g == Some(key)).unwrap_or(false);
            if same {
                return;
            }
        }
        let (x, y, w, hh) = h.rect;
        if w <= 0 || hh <= 0 {
            hide_drop_highlight();
            return;
        }
        let Some(hwnd) = ensure_hl_window() else {
            return;
        };
        present_drop_highlight(hwnd, x, y, w, hh, h.color);
        let _ = ShowWindow(hwnd, SW_SHOWNA);
        HL_SHOWN.store(true, Ordering::Release);
        if let Ok(mut last) = HL_LAST.lock() {
            *last = Some(key);
        }
    }
}

/// 立即隐藏落点高亮（松手 / 离开围栏 / 取消拖动 / 菜单打开 / 速隐 / 看门狗清理残留）。
/// 未显示时只做一次原子读，可在鼠标钩子高频路径上安全调用。
pub(crate) unsafe fn hide_drop_highlight() {
    if !HL_SHOWN.swap(false, Ordering::AcqRel) {
        return;
    }
    unsafe {
        let h = HL_HWND.load(Ordering::Relaxed);
        if h != 0 {
            let hwnd = hwnd_from(h);
            if IsWindow(Some(hwnd)).as_bool() {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
        if let Ok(mut last) = HL_LAST.lock() {
            *last = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(buf: &[u32], stride: usize, x: usize, y: usize) -> u32 {
        buf[y * stride + x]
    }

    fn luma(p: u32) -> u32 {
        ((p >> 16) & 0xFF) + ((p >> 8) & 0xFF) + (p & 0xFF)
    }

    #[test]
    fn highlight_card_has_rounded_tinted_fill_and_bright_border() {
        let (w, h) = (91usize, 91usize);
        let mut buf = vec![0u32; w * h];
        let base = [16u8, 29, 40];
        render_drop_highlight(&mut buf, w, w, h, base);
        // 四角在圆角之外保持全透明（不画到目标格之外）
        for (x, y) in [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)] {
            assert_eq!(px(&buf, w, x, y) >> 24, 0, "corner ({x},{y}) must be transparent");
        }
        // 中心：半透明提亮填充（预乘 alpha ≈ 0.24×255 ≈ 61），颜色比围栏原底色亮
        let c = px(&buf, w, w / 2, h / 2);
        let ca = (c >> 24) & 0xFF;
        assert!((40..=90).contains(&ca), "center alpha={ca}");
        assert!(((c >> 16) & 0xFF) > base[0] as u32, "fill must be lightened from base");
        // 顶部边线（内缩 2px 后的线宽内）叠了亮边：alpha 与亮度都高于中心填充
        let edge = px(&buf, w, w / 2, 3);
        assert!((edge >> 24) & 0xFF > ca, "border must be more opaque than fill");
        assert!(luma(edge) > luma(c), "border must be brighter than fill: {edge:#x} vs {c:#x}");
        // 浅色围栏底色同样工作（暖橙）：中心仍有非零 alpha，不 panic
        let mut warm = vec![0u32; w * h];
        render_drop_highlight(&mut warm, w, w, h, [70, 38, 21]);
        assert!((px(&warm, w, w / 2, h / 2) >> 24) & 0xFF > 0);
    }

    #[test]
    fn highlight_render_clears_stale_window_area_only() {
        let (w, h, stride) = (91usize, 91usize, 128usize);
        let sentinel = 0xDEAD_BEEFu32;
        let mut buf = vec![sentinel; stride * 96];
        render_drop_highlight(&mut buf, stride, w, h, [70, 38, 21]);
        // 窗口区域外（右侧余量 / 下方余量）保持原值，不越界写
        assert_eq!(buf[10 * stride + 100], sentinel);
        assert_eq!(buf[95 * stride], sentinel);
        // 旧帧残留被清掉：左上角透明；中心已画出卡片
        assert_eq!(buf[0], 0);
        assert!((buf[45 * stride + 45] >> 24) & 0xFF > 0);
        // 退化的零尺寸 / 过小缓冲直接忽略，不 panic
        render_drop_highlight(&mut [], 0, 0, 0, [0, 0, 0]);
        render_drop_highlight(&mut buf, 2, 8, 8, [0, 0, 0]);
    }
}
