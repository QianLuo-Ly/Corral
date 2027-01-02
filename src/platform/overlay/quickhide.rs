//! 快速隐藏的决策纯函数 + 首次提示窗「我的图标哪里去了？」。
//!
//! 速隐本体由 `render::window::toggle_icons` / `apply_quick_hide_display` 执行：隐藏 DefView
//! 图标层与除排除项（`FenceConfig::exclude_quick_hide`）外的全部围栏面板/窗口；速隐期间的
//! Peek 浮空预览见 `platform::peek`。本模块只负责：
//! - 不依赖 Win32 的纯决策函数（哪些围栏参与隐藏 / 是否隐藏该围栏），便于单元测试；
//! - 首次速隐时弹出的自绘圆角提示卡（分层窗口 + 抗锯齿 SDF 圆角 / 柔和阴影 / 真 logo /
//!   淡入上滑与淡出动画 / 自定义复选框与按钮 hover 态），勾选「不再提示」后写
//!   `settings.quick_hide_hint_done = true` 并落盘，下次不再提示。

use crate::platform::*;
use crate::text;
use windows::Win32::Graphics::Gdi::GetDIBits;
use windows::Win32::UI::WindowsAndMessaging::{GetIconInfo, ICONINFO, DestroyIcon, LoadImageW, HICON, IMAGE_ICON, LR_DEFAULTCOLOR};

// 纯决策函数放在 `crate::app::visibility`（App 也要用，避免 App 反向依赖平台层）；
// 这里重新导出，保持平台层既有引用路径不变。
pub(crate) use crate::app::visibility::{fence_display_hidden, quick_hide_hidden_ids};

// ---------------------------------------------------------------- 首次提示窗（自绘圆角卡片）

const ID_TIMER: usize = 1;
/// 卡片四周的透明阴影留边（逻辑像素）
const PAD: f32 = 20.0;
const CARD_W: f32 = 420.0;
const CARD_H: f32 = 184.0;
const CARD_R: f32 = 16.0;
/// 淡入 / 淡出时长与上滑距离
const SHOW_MS: u64 = 190;
const HIDE_MS: u64 = 120;
const SLIDE_PX: f32 = 10.0;

#[derive(Clone, Copy)]
struct Layout {
    s: f64,
    win_w: i32,
    win_h: i32,
    card: (f32, f32, f32, f32),
    logo: (f32, f32, f32),
    title: (f32, f32),
    body1: (f32, f32),
    body2: (f32, f32),
    check: (f32, f32, f32, f32),
    check_text: (f32, f32),
    btn: (f32, f32, f32, f32),
    btn_text: (f32, f32),
}

impl Layout {
    fn new(s: f64) -> Self {
        let sc = |v: f32| -> f32 { (v as f64 * s) as f32 };
        let win_w = (sc(CARD_W + PAD * 2.0)).round() as i32;
        let win_h = (sc(CARD_H + PAD * 2.0)).round() as i32;
        let (cx, cy) = (sc(PAD), sc(PAD));
        let cw = sc(CARD_W);
        let ch = sc(CARD_H);
        let lx = cx + sc(24.0);
        let logo_size = sc(38.0);
        let btn = (
            cx + cw - sc(24.0) - sc(104.0),
            cy + ch - sc(24.0) - sc(36.0),
            sc(104.0),
            sc(36.0),
        );
        let check = (cx + sc(24.0), cy + ch - sc(24.0) - sc(20.0), sc(18.0), sc(18.0));
        Self {
            s,
            win_w,
            win_h,
            card: (cx, cy, cw, ch),
            logo: (lx, cy + sc(22.0), logo_size),
            title: (lx + logo_size + sc(14.0), cy + sc(34.0)),
            body1: (cx + sc(24.0), cy + sc(84.0)),
            body2: (cx + sc(24.0), cy + sc(108.0)),
            check,
            check_text: (check.0 + check.2 + sc(10.0), check.1 + check.3 * 0.5),
            btn,
            btn_text: (btn.0 + btn.2 * 0.5, btn.1 + btn.3 * 0.5),
        }
    }
}

#[derive(Clone, Copy)]
struct Anim {
    start: u64,
    dur: u64,
    closing: bool,
    base_x: i32,
    base_y: i32,
}

static HINT_HWND: AtomicIsize = AtomicIsize::new(0);
static CLASS_REGISTERED: AtomicBool = AtomicBool::new(false);
static HINT_READY: AtomicBool = AtomicBool::new(false);
static HINT_CHECKED: AtomicBool = AtomicBool::new(false);
/// 0=常态, 1=悬停, 2=按下
static BTN_STATE: AtomicU64 = AtomicU64::new(0);
static ANIM: Mutex<Option<Anim>> = Mutex::new(None);
static HINT_SURF: Mutex<Option<SelectSurface>> = Mutex::new(None);

fn hint_class() -> PCWSTR {
    PCWSTR(static_wide(QUICK_HIDE_HINT_CLASS).as_ptr())
}

fn hint_layout() -> Layout {
    Layout::new(dpi_scale(3.0))
}

fn hit_rect(px: f32, py: f32, r: (f32, f32, f32, f32)) -> bool {
    px >= r.0 && px <= r.0 + r.2 && py >= r.1 && py <= r.1 + r.3
}

/// 把 exe 内嵌的真实 logo（资源 ID 1）按直通 alpha 合成进预乘 BGRA 缓冲。
// MAKEINTRESOURCE(1)：地址值 1 表示资源 ID 1，不是 ptr::dangling（u16 对齐值为 2）
#[allow(clippy::manual_dangling_ptr)]
unsafe fn draw_logo(buf: &mut [u32], stride: usize, bw: usize, bh: usize, x: f32, y: f32, size: f32) {
    unsafe {
        let px = x.round() as usize;
        let py = y.round() as usize;
        let sz = size.round() as i32;
        if sz < 4 || px + sz as usize > bw || py + sz as usize > bh {
            return;
        }
        let Ok(hm) = GetModuleHandleW(None) else { return };
        let Ok(handle) = LoadImageW(
            Some(HINSTANCE(hm.0)),
            PCWSTR(1 as *const u16),
            IMAGE_ICON,
            sz,
            sz,
            LR_DEFAULTCOLOR,
        ) else { return };
        let hicon = HICON(handle.0);
        let mut info = ICONINFO::default();
        if GetIconInfo(hicon, &mut info).is_err() {
            let _ = DestroyIcon(hicon);
            return;
        }
        let hbm_color = info.hbmColor;
        let hbm_mask = info.hbmMask;
        if !hbm_color.0.is_null() {
            let mut bmi = bmi_32bpp(sz, sz);
            let mut pixels = vec![0u8; (sz as usize) * (sz as usize) * 4];
            let dc = CreateCompatibleDC(None);
            if !dc.0.is_null() {
                let got = GetDIBits(
                    dc,
                    hbm_color,
                    0,
                    sz as u32,
                    Some(pixels.as_mut_ptr() as *mut c_void),
                    &mut bmi,
                    DIB_RGB_COLORS,
                );
                if got != 0 {
                    for row in 0..sz as usize {
                        for col in 0..sz as usize {
                            let i = (row * sz as usize + col) * 4;
                            let a = pixels[i + 3];
                            if a == 0 {
                                continue;
                            }
                            // GetDIBits 返回 BGRA 直通色；over_pixel 接受直通 RGB + alpha
                            paint::over_pixel(
                                &mut buf[(py + row) * stride + px + col],
                                [pixels[i + 2], pixels[i + 1], pixels[i]],
                                a as f32 / 255.0,
                            );
                        }
                    }
                }
                let _ = DeleteDC(dc);
            }
        }
        if !hbm_color.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(hbm_color.0));
        }
        if !hbm_mask.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(hbm_mask.0));
        }
        let _ = DestroyIcon(hicon);
    }
}

/// 渲染提示窗当前帧：`alpha` 为整体淡入/淡出系数，`dy` 为上滑偏移（逻辑像素）。
unsafe fn render_hint(hwnd: HWND, alpha: f32, dy: f32) {
    unsafe {
        let l = hint_layout();
        let mut guard = match HINT_SURF.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        if !ensure_surface(&mut guard, l.win_w as usize, l.win_h as usize, l.win_w as usize, l.win_h as usize) {
            return;
        }
        let Some(s) = guard.as_ref() else { return };
        let wu = l.win_w as usize;
        let hu = l.win_h as usize;
        let buf = std::slice::from_raw_parts_mut(s.bits as *mut u32, s.w * s.h);
        for row in 0..hu {
            buf[row * s.w..row * s.w + wu].fill(0);
        }
        let (cx, cy, cw, ch) = l.card;
        let r = (CARD_R * l.s as f32).min(cw * 0.5).min(ch * 0.5);

        // 柔和投影：卡片外沿 10px 羽化
        let x0 = (cx - 14.0).max(0.0) as usize;
        let y0 = (cy - 6.0).max(0.0) as usize;
        let x1 = (cx + cw + 14.0).ceil().min(wu as f32) as usize;
        let y1 = (cy + ch + 16.0).ceil().min(hu as f32) as usize;
        for py in y0..y1 {
            for px in x0..x1 {
                let d = paint::sd_round_rect(px as f32 + 0.5, py as f32 + 0.5, cx, cy + 3.0, cw, ch, r);
                let a = (0.5 - d / (9.0 * l.s as f32)).clamp(0.0, 1.0) * 0.18;
                if a > 0.0 {
                    paint::over_pixel(&mut buf[py * s.w + px], [16, 24, 40], a);
                }
            }
        }

        // 白色圆角卡片 + 细描边
        let x0 = (cx - 2.0).max(0.0) as usize;
        let y0 = (cy - 2.0).max(0.0) as usize;
        let x1 = (cx + cw + 2.0).ceil().min(wu as f32) as usize;
        let y1 = (cy + ch + 2.0).ceil().min(hu as f32) as usize;
        for py in y0..y1 {
            for px in x0..x1 {
                let d = paint::sd_round_rect(px as f32 + 0.5, py as f32 + 0.5, cx, cy, cw, ch, r);
                paint::blend_shape_px(
                    &mut buf[py * s.w + px],
                    d,
                    ([255, 255, 255], 0.99),
                    ([216, 224, 236], 0.95),
                    (1.0 * l.s as f32).max(1.0),
                );
            }
        }

        draw_logo(buf, s.w, wu, hu, l.logo.0, l.logo.1, l.logo.2);

        let bold = text::bold();
        let regular = text::regular().or(bold);
        let (bx, by) = l.body1;
        if let Some(b) = bold {
            text::draw_text_stride(buf, s.w, wu, hu, l.title.0, l.title.1, "我的图标哪里去了？", 18.0 * l.s as f32, [28, 35, 48], 1.0, b);
        }
        if let Some(f) = regular {
            text::draw_text_stride(buf, s.w, wu, hu, bx, by, "图标只是被快速隐藏了，并未删除。", 13.5 * l.s as f32, [92, 102, 120], 1.0, f);
            text::draw_text_stride(buf, s.w, wu, hu, l.body2.0, l.body2.1, "双击桌面空白处，或单击托盘图标即可恢复。", 13.5 * l.s as f32, [92, 102, 120], 1.0, f);
        }

        // 自定义复选框：圆角方框 + 勾选勾 + 文案
        let (kx, ky, kw, kh) = l.check;
        let kr = (4.0 * l.s as f32).max(2.0);
        let checked = HINT_CHECKED.load(Ordering::Relaxed);
        let kx0 = kx.max(0.0) as usize;
        let ky0 = ky.max(0.0) as usize;
        let kx1 = (kx + kw + 1.0).ceil().min(wu as f32) as usize;
        let ky1 = (ky + kh + 1.0).ceil().min(hu as f32) as usize;
        for py in ky0..ky1 {
            for px in kx0..kx1 {
                let d = paint::sd_round_rect(px as f32 + 0.5, py as f32 + 0.5, kx, ky, kw, kh, kr);
                let fill = if checked { ([37, 99, 235], 1.0) } else { ([255, 255, 255], 1.0) };
                let border = if checked { ([37, 99, 235], 1.0) } else { ([176, 188, 206], 1.0) };
                paint::blend_shape_px(&mut buf[py * s.w + px], d, fill, border, (1.3 * l.s as f32).max(1.0));
            }
        }
        if checked {
            // 圆头勾：两段有符号距离线段
            let (x1, y1, x2, y2, x3, y3) = (
                kx + kw * 0.22, ky + kh * 0.52,
                kx + kw * 0.43, ky + kh * 0.74,
                kx + kw * 0.80, ky + kh * 0.28,
            );
            let ax0 = kx.max(0.0) as usize;
            let ay0 = ky.max(0.0) as usize;
            let ax1 = (kx + kw + 1.0).ceil().min(wu as f32) as usize;
            let ay1 = (ky + kh + 1.0).ceil().min(hu as f32) as usize;
            for py in ay0..ay1 {
                for px in ax0..ax1 {
                    let (x, y) = (px as f32 + 0.5, py as f32 + 0.5);
                    let seg = |x1: f32, y1: f32, x2: f32, y2: f32| -> f32 {
                        let dx = x2 - x1;
                        let dy = y2 - y1;
                        let t = (((x - x1) * dx + (y - y1) * dy) / (dx * dx + dy * dy).max(0.001)).clamp(0.0, 1.0);
                        ((x - x1 - t * dx).powi(2) + (y - y1 - t * dy).powi(2)).sqrt()
                    };
                    let d = seg(x1, y1, x2, y2).min(seg(x2, y2, x3, y3)) - (1.5 * l.s as f32);
                    let a = (0.5 - d).clamp(0.0, 1.0);
                    if a > 0.0 {
                        paint::over_pixel(&mut buf[py * s.w + px], [255, 255, 255], a);
                    }
                }
            }
        }
        if let Some(f) = regular {
            text::draw_text_stride(buf, s.w, wu, hu, l.check_text.0, l.check_text.1, "不再提示", 13.0 * l.s as f32, [92, 102, 120], 1.0, f);
        }

        // 主按钮：圆角蓝底 + 轻 hover / 按下反馈 + 居中白字
        let (mx, my, mw, mh) = l.btn;
        let mr = (9.0 * l.s as f32).max(3.0);
        let state = BTN_STATE.load(Ordering::Relaxed);
        let btn_color = match state {
            2 => [24, 72, 178],
            1 => [30, 86, 214],
            _ => [37, 99, 235],
        };
        let bx0 = mx.max(0.0) as usize;
        let by0 = my.max(0.0) as usize;
        let bx1 = (mx + mw + 1.0).ceil().min(wu as f32) as usize;
        let by1 = (my + mh + 1.0).ceil().min(hu as f32) as usize;
        for py in by0..by1 {
            for px in bx0..bx1 {
                let d = paint::sd_round_rect(px as f32 + 0.5, py as f32 + 0.5, mx, my, mw, mh, mr);
                paint::blend_shape_px(&mut buf[py * s.w + px], d, (btn_color, 1.0), (btn_color, 1.0), 0.0);
            }
        }
        let label = "知道了";
        if let Some(f) = bold.or(regular) {
            let label_w = text::measure(label, 13.5 * l.s as f32, f);
            text::draw_text_stride(
                buf, s.w, wu, hu,
                l.btn_text.0 - label_w * 0.5, l.btn_text.1,
                label, 13.5 * l.s as f32, [255, 255, 255], 1.0, f,
            );
        }

        // 整体淡入 / 淡出：预乘 RGB 与 alpha 同步缩放
        let a = alpha.clamp(0.0, 1.0);
        if a < 0.999 {
            for p in buf[..wu * hu].iter_mut() {
                *p = ((((*p >> 24) & 0xFF) as f32 * a).round() as u32) << 24
                    | ((((*p >> 16) & 0xFF) as f32 * a).round() as u32) << 16
                    | ((((*p >> 8) & 0xFF) as f32 * a).round() as u32) << 8
                    | (((*p & 0xFF) as f32 * a).round() as u32);
            }
        }

        let (ax, ay) = match ANIM.lock() {
            Ok(g) => g.map(|an| (an.base_x, an.base_y)).unwrap_or((0, 0)),
            Err(_) => (0, 0),
        };
        let _ = present_layered(hwnd, s.dc, ax, (ay as f32 + dy).round() as i32, l.win_w, l.win_h);
    }
}

/// 若用户勾选了「不再提示」则写入配置并保存（任何关闭路径都要调用，避免勾选后点别处丢失）。
unsafe fn commit_hint_choice() {
    if HINT_CHECKED.load(Ordering::Relaxed)
        && let Some(c) = app::try_app()
            && let Ok(mut a) = c.try_borrow_mut() {
                a.cfg.settings.quick_hide_hint_done = true;
                a.save();
            }
}

/// 启动淡出动画；动画结束后在 WM_TIMER 里销毁窗口。
unsafe fn dismiss_hint(hwnd: HWND, immediate: bool) {
    unsafe {
        commit_hint_choice();
        let (base_x, base_y) = match ANIM.lock() {
            Ok(g) => g.map(|an| (an.base_x, an.base_y)).unwrap_or((0, 0)),
            Err(_) => (0, 0),
        };
        if immediate {
            let _ = DestroyWindow(hwnd);
            return;
        }
        if let Ok(mut g) = ANIM.lock() {
            *g = Some(Anim { start: GetTickCount64(), dur: HIDE_MS, closing: true, base_x, base_y });
        }
        let _ = SetTimer(Some(hwnd), ID_TIMER, 16, None);
    }
}

unsafe fn tick_anim(hwnd: HWND) {
    unsafe {
        let an = match ANIM.lock() {
            Ok(g) => match *g {
                Some(a) => a,
                None => return,
            },
            Err(_) => return,
        };
        let elapsed = GetTickCount64().saturating_sub(an.start);
        let t = (elapsed as f32 / an.dur.max(1) as f32).clamp(0.0, 1.0);
        let ease = 1.0 - (1.0 - t) * (1.0 - t); // ease-out
        if an.closing {
            if t >= 1.0 {
                if let Ok(mut g) = ANIM.lock() { *g = None; }
                let _ = KillTimer(Some(hwnd), ID_TIMER);
                let _ = DestroyWindow(hwnd);
            } else {
                render_hint(hwnd, 1.0 - ease, 0.0);
            }
        } else {
            render_hint(hwnd, ease, SLIDE_PX * (1.0 - ease) * dpi_scale(3.0) as f32);
            if t >= 1.0 {
                if let Ok(mut g) = ANIM.lock() { *g = Some(Anim { start: an.start, dur: an.dur, closing: false, base_x: an.base_x, base_y: an.base_y }); }
                let _ = KillTimer(Some(hwnd), ID_TIMER);
            }
        }
    }
}

unsafe extern "system" fn hint_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let _ = BeginPaint(hwnd, &mut ps);
                let _ = EndPaint(hwnd, &ps);
                let (a, dy) = match ANIM.lock() {
                    Ok(g) => match *g {
                        Some(an) if !an.closing => {
                            let t = (GetTickCount64().saturating_sub(an.start) as f32 / an.dur.max(1) as f32).clamp(0.0, 1.0);
                            let ease = 1.0 - (1.0 - t) * (1.0 - t);
                            (ease, SLIDE_PX * (1.0 - ease) * dpi_scale(3.0) as f32)
                        }
                        _ => (1.0, 0.0),
                    },
                    Err(_) => (1.0, 0.0),
                };
                render_hint(hwnd, a, dy);
                return LRESULT(0);
            }
            WM_TIMER => {
                if wparam.0 == ID_TIMER {
                    tick_anim(hwnd);
                }
                return LRESULT(0);
            }
            WM_NCHITTEST => {
                let l = hint_layout();
                let mut rc = RECT::default();
                let _ = GetWindowRect(hwnd, &mut rc);
                // WM_NCHITTEST 给的是屏幕坐标，副屏可能为负，必须按有符号 16 位解包
                let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32 - rc.left;
                let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32 - rc.top;
                let (cx, cy, cw, ch) = l.card;
                let r = (CARD_R * l.s as f32).min(cw * 0.5).min(ch * 0.5);
                let d = paint::sd_round_rect(x as f32 + 0.5, y as f32 + 0.5, cx, cy, cw, ch, r);
                if d > 0.0 { return LRESULT(HTTRANSPARENT as isize); }
                return LRESULT(HTCLIENT as isize);
            }
            WM_MOUSEMOVE => {
                let l = hint_layout();
                let x = (lparam.0 & 0xFFFF) as i32 as f32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i32 as f32;
                let hit_btn = hit_rect(x, y, l.btn);
                let state = if hit_btn { 1 } else { 0 };
                let old = BTN_STATE.swap(state, Ordering::Relaxed);
                let cursor = if hit_btn || hit_rect(x, y, l.check) || hit_rect(x, y, (l.check_text.0 - 4.0, l.check.1, 70.0 * l.s as f32, l.check.3)) {
                    LoadCursorW(None, IDC_HAND).unwrap_or_default()
                } else {
                    LoadCursorW(None, IDC_ARROW).unwrap_or_default()
                };
                let _ = SetCursor(Some(cursor));
                if old != state {
                    render_hint(hwnd, 1.0, 0.0);
                }
                return LRESULT(0);
            }
            WM_LBUTTONDOWN => {
                let l = hint_layout();
                let x = (lparam.0 & 0xFFFF) as i32 as f32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i32 as f32;
                if hit_rect(x, y, l.check) || hit_rect(x, y, (l.check_text.0 - 4.0, l.check.1, 70.0 * l.s as f32, l.check.3)) {
                    let v = HINT_CHECKED.load(Ordering::Relaxed);
                    HINT_CHECKED.store(!v, Ordering::Relaxed);
                    render_hint(hwnd, 1.0, 0.0);
                } else if hit_rect(x, y, l.btn) {
                    BTN_STATE.store(2, Ordering::Relaxed);
                    render_hint(hwnd, 1.0, 0.0);
                }
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                let l = hint_layout();
                let x = (lparam.0 & 0xFFFF) as i32 as f32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i32 as f32;
                if BTN_STATE.load(Ordering::Relaxed) == 2 {
                    BTN_STATE.store(0, Ordering::Relaxed);
                    if hit_rect(x, y, l.btn) {
                        dismiss_hint(hwnd, false);
                    } else {
                        render_hint(hwnd, 1.0, 0.0);
                    }
                }
                return LRESULT(0);
            }
            WM_CLOSE => {
                dismiss_hint(hwnd, true);
                return LRESULT(0);
            }
            WM_KEYDOWN => {
                if wparam.0 as u32 == VK_ESCAPE.0 as u32 {
                    dismiss_hint(hwnd, false);
                    return LRESULT(0);
                }
            }
            WM_ACTIVATE => {
                // 点到别的窗口（例如桌面空白处）时自动收起，不阻挡下一次双击速隐；
                // 用异步 WM_CLOSE 避免在 WM_ACTIVATE 回调里直接销毁窗口
                if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE
                    && HINT_READY.load(Ordering::Relaxed)
                    && IsWindow(Some(hwnd)).as_bool()
                {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                return LRESULT(0);
            }
            WM_DESTROY => {
                let _ = KillTimer(Some(hwnd), ID_TIMER);
                if let Ok(mut g) = HINT_SURF.lock()
                    && let Some(s) = g.take()
                {
                    let _ = SelectObject(s.dc, HGDIOBJ(s.old as *mut c_void));
                    let _ = DeleteObject(HGDIOBJ(s.bmp as *mut c_void));
                    let _ = DeleteDC(s.dc);
                }
                if let Ok(mut g) = ANIM.lock() { *g = None; }
                HINT_HWND.store(0, Ordering::Relaxed);
                HINT_READY.store(false, Ordering::Relaxed);
                HINT_CHECKED.store(false, Ordering::Relaxed);
                BTN_STATE.store(0, Ordering::Relaxed);
                if let Some(c) = app::try_app()
                    && let Ok(mut a) = c.try_borrow_mut() {
                        a.hint_open = false;
                    }
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

/// 弹出首次速隐提示窗（非模态、置顶圆角卡片）：已确认过「不再提示」或窗口已开着时不重复创建。
pub(crate) unsafe fn show_quick_hide_hint() {
    unsafe {
        let done = app::try_app()
            .and_then(|c| c.try_borrow().ok())
            .map(|a| a.cfg.settings.quick_hide_hint_done)
            .unwrap_or(true);
        if done {
            return;
        }
        let cur = HINT_HWND.load(Ordering::Relaxed);
        if cur != 0 && IsWindow(Some(hwnd_from(cur))).as_bool() {
            let h = hwnd_from(cur);
            let _ = ShowWindow(h, SW_SHOW);
            let _ = SetForegroundWindow(h);
            return;
        }
        let Ok(hm) = GetModuleHandleW(None) else { return };
        let hinst = HINSTANCE(hm.0);
        if !CLASS_REGISTERED.load(Ordering::Relaxed) {
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: WNDCLASS_STYLES(0),
                lpfnWndProc: Some(hint_proc),
                hInstance: hinst,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: hint_class(),
                ..Default::default()
            };
            if RegisterClassExW(&wc) == 0 {
                log_error!("注册速隐提示窗类失败");
                return;
            }
            CLASS_REGISTERED.store(true, Ordering::Relaxed);
        }
        let l = hint_layout();
        let ex = WS_EX_LAYERED.0 | WS_EX_TOPMOST.0 | WS_EX_TOOLWINDOW.0;
        let (wl, wt, wr, wb) = work_area();
        let base_x = wl + ((wr - wl - l.win_w) / 2).max(0);
        let base_y = wt + ((wb - wt - l.win_h) / 3).max(0);
        // 先置状态再建窗：窗口过程 / 鼠标钩子都能立刻看到 hint_open 并放行事件
        app::app().borrow_mut().hint_open = true;
        let title = to_wide("Corral");
        let hwnd = match CreateWindowExW(
            WINDOW_EX_STYLE(ex),
            hint_class(),
            PCWSTR(title.as_ptr()),
            WS_POPUP,
            base_x,
            base_y,
            l.win_w,
            l.win_h,
            None,
            None,
            Some(hinst),
            None,
        ) {
            Ok(h) => h,
            Err(e) => {
                app::app().borrow_mut().hint_open = false;
                log_error!("创建速隐提示窗失败: {e}");
                return;
            }
        };
        HINT_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
        HINT_CHECKED.store(false, Ordering::Relaxed);
        BTN_STATE.store(0, Ordering::Relaxed);
        if let Ok(mut g) = ANIM.lock() {
            *g = Some(Anim { start: GetTickCount64(), dur: SHOW_MS, closing: false, base_x, base_y });
        }
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), base_x, base_y, l.win_w, l.win_h, SWP_NOACTIVATE);
        let _ = SetTimer(Some(hwnd), ID_TIMER, 16, None);
        render_hint(hwnd, 0.0, SLIDE_PX * dpi_scale(3.0) as f32);
        let _ = ShowWindow(hwnd, SW_SHOWNA);
        let _ = SetForegroundWindow(hwnd);
        HINT_READY.store(true, Ordering::Relaxed);
    }
}

/// 关闭提示窗（退出 / 再次切换速隐 / Explorer 重启时调用）。
pub(crate) unsafe fn close_quick_hide_hint() {
    unsafe {
        let h = HINT_HWND.swap(0, Ordering::Relaxed);
        if h != 0 && IsWindow(Some(hwnd_from(h))).as_bool() {
            commit_hint_choice();
            let _ = DestroyWindow(hwnd_from(h));
        }
        if let Some(c) = app::try_app()
            && let Ok(mut a) = c.try_borrow_mut() {
                a.hint_open = false;
            }
    }
}
