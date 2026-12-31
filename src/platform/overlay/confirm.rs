//! 删除围栏确认框：围栏内还有图标时，点标题栏 × / 菜单「删除此围栏」先弹窗确认，
//! 确认后才删除并把里面的图标放回桌面（随后由自由图标自动排序接管）。
//!
//! 自绘深色卡片（与命名框 / 设置页深色主题同款），模态消息循环运行在主线程：
//! 显示期间 `CONFIRM_ACTIVE` 置位，低层鼠标钩子放行事件；ESC / 回车 / 点到别处 = 取消。

use crate::platform::*;
use windows::Win32::Graphics::Gdi::{
    DC_BRUSH, DC_PEN, DRAW_TEXT_FORMAT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, DrawTextW, RoundRect, SetBkMode, SetDCBrushColor,
    SetDCPenColor, TRANSPARENT,
};

const CONFIRM_CLASS: &str = "CorralDeleteConfirm";

/// 0 = 等待选择，1 = 确认删除，2 = 取消
static RESULT: AtomicU32 = AtomicU32::new(0);
/// 0 = 无悬停，1 = 取消按钮，2 = 删除按钮
static HOVER: AtomicU32 = AtomicU32::new(0);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static CLASS_REGISTERED: AtomicBool = AtomicBool::new(false);
/// 窗口已显示并获得前台后才响应失活取消（创建初期的 WM_ACTIVATE 不算）
static READY: AtomicBool = AtomicBool::new(false);

struct ConfirmText {
    title: String,
    line1: String,
    line2: String,
}

static TEXT: Mutex<Option<ConfirmText>> = Mutex::new(None);

/// 删除确认框是否正在显示：低层鼠标钩子 / Peek 据此放行，不拦截鼠标事件
pub(crate) fn confirm_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

fn confirm_class() -> PCWSTR {
    PCWSTR(static_wide(CONFIRM_CLASS).as_ptr())
}

/// 深色卡片配色（与设置页深色主题一致）
const BG: [u8; 3] = [26, 30, 38];
const BORDER: [u8; 3] = [55, 63, 78];
const TEXT_MAIN: [u8; 3] = [240, 243, 248];
const TEXT_DIM: [u8; 3] = [166, 177, 194];
const BTN_BG: [u8; 3] = [38, 44, 56];
const BTN_BORDER: [u8; 3] = [58, 66, 80];
const BTN_HOVER_BG: [u8; 3] = [50, 57, 72];
const BTN_HOVER_BORDER: [u8; 3] = [82, 94, 116];
const DANGER: [u8; 3] = [202, 64, 64];
const DANGER_HOVER: [u8; 3] = [228, 82, 82];

#[derive(Clone, Copy)]
struct Layout {
    w: i32,
    h: i32,
    pad: i32,
    title_top: i32,
    title_h: i32,
    line1_top: i32,
    line2_top: i32,
    line_h: i32,
    cancel: RECT,
    delete: RECT,
    radius: i32,
    btn_radius: i32,
    title_px: i32,
    body_px: i32,
    btn_px: i32,
}

impl Layout {
    fn new() -> Self {
        let s = dpi_scale(3.0);
        let sc = |v: f32| -> i32 { (v as f64 * s).round() as i32 };
        let w = sc(420.0);
        let h = sc(176.0);
        let pad = sc(24.0);
        let btn_h = sc(34.0);
        let btn_y = h - sc(20.0) - btn_h;
        let del_w = sc(108.0);
        let can_w = sc(78.0);
        let gap = sc(10.0);
        let del_x = w - pad - del_w;
        let can_x = del_x - gap - can_w;
        Self {
            w,
            h,
            pad,
            title_top: sc(18.0),
            title_h: sc(26.0),
            line1_top: sc(56.0),
            line2_top: sc(82.0),
            line_h: sc(20.0),
            cancel: RECT { left: can_x, top: btn_y, right: can_x + can_w, bottom: btn_y + btn_h },
            delete: RECT { left: del_x, top: btn_y, right: del_x + del_w, bottom: btn_y + btn_h },
            radius: sc(12.0).max(4),
            btn_radius: sc(8.0).max(3),
            title_px: (17.0 * s as f32).round().max(12.0) as i32,
            body_px: (13.5 * s as f32).round().max(11.0) as i32,
            btn_px: (13.5 * s as f32).round().max(11.0) as i32,
        }
    }
}

fn hit_rect(x: i32, y: i32, r: RECT) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

fn fill_round(hdc: HDC, r: RECT, radius: i32, fill: [u8; 3]) {
    unsafe {
        let brush = GetStockObject(DC_BRUSH);
        let pen = GetStockObject(DC_PEN);
        let ob = SelectObject(hdc, brush);
        let op = SelectObject(hdc, pen);
        let _ = SetDCBrushColor(hdc, colorref(fill));
        let _ = SetDCPenColor(hdc, colorref(fill));
        let d = (radius.max(1) * 2).max(1);
        let _ = RoundRect(hdc, r.left, r.top, r.right, r.bottom, d, d);
        SelectObject(hdc, ob);
        SelectObject(hdc, op);
    }
}

fn draw_text_line(hdc: HDC, s: &str, mut rc: RECT, px: i32, weight: i32, color: [u8; 3], flags: u32) {
    let mut w: Vec<u16> = s.encode_utf16().collect();
    if w.is_empty() {
        return;
    }
    unsafe {
        let font = cached_font("Microsoft YaHei UI", px, weight);
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, colorref(color));
        let _ = DrawTextW(hdc, &mut w, &mut rc, DRAW_TEXT_FORMAT(flags));
        SelectObject(hdc, old);
    }
}

unsafe fn paint(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        if hdc.0.is_null() {
            return;
        }
        let l = Layout::new();
        let mut cli = RECT::default();
        let _ = GetClientRect(hwnd, &mut cli);
        // 外描边 1px + 深色底
        fill_round(hdc, RECT { left: 0, top: 0, right: cli.right, bottom: cli.bottom }, l.radius, BORDER);
        fill_round(
            hdc,
            RECT { left: 1, top: 1, right: cli.right - 1, bottom: cli.bottom - 1 },
            (l.radius - 1).max(0),
            BG,
        );

        let (title, line1, line2) = match TEXT.lock() {
            Ok(g) => match g.as_ref() {
                Some(t) => (t.title.clone(), t.line1.clone(), t.line2.clone()),
                None => (String::new(), String::new(), String::new()),
            },
            Err(_) => (String::new(), String::new(), String::new()),
        };
        let text_left = l.pad;
        let text_right = (cli.right - l.pad).max(text_left + 1);
        let single = DT_LEFT.0 | DT_SINGLELINE.0 | DT_VCENTER.0 | DT_END_ELLIPSIS.0 | DT_NOPREFIX.0;
        draw_text_line(
            hdc,
            &title,
            RECT { left: text_left, top: l.title_top, right: text_right, bottom: l.title_top + l.title_h },
            l.title_px,
            700,
            TEXT_MAIN,
            single,
        );
        draw_text_line(
            hdc,
            &line1,
            RECT { left: text_left, top: l.line1_top, right: text_right, bottom: l.line1_top + l.line_h },
            l.body_px,
            400,
            TEXT_DIM,
            single,
        );
        draw_text_line(
            hdc,
            &line2,
            RECT { left: text_left, top: l.line2_top, right: text_right, bottom: l.line2_top + l.line_h },
            l.body_px,
            400,
            TEXT_DIM,
            single,
        );

        let hover = HOVER.load(Ordering::Relaxed);
        for (btn, is_delete) in [(l.cancel, false), (l.delete, true)] {
            let (fill, border) = if is_delete {
                if hover == 2 { (DANGER_HOVER, DANGER_HOVER) } else { (DANGER, DANGER) }
            } else if hover == 1 {
                (BTN_HOVER_BG, BTN_HOVER_BORDER)
            } else {
                (BTN_BG, BTN_BORDER)
            };
            // 1px 描边：外框色 + 内填充
            fill_round(hdc, btn, l.btn_radius, border);
            fill_round(
                hdc,
                RECT { left: btn.left + 1, top: btn.top + 1, right: btn.right - 1, bottom: btn.bottom - 1 },
                (l.btn_radius - 1).max(0),
                fill,
            );
            let (label, fg) = if is_delete { ("删除围栏", [255, 255, 255]) } else { ("取消", TEXT_MAIN) };
            let flags = DT_CENTER.0 | DT_SINGLELINE.0 | DT_VCENTER.0 | DT_NOPREFIX.0;
            draw_text_line(
                hdc,
                label,
                RECT { left: btn.left + 4, top: btn.top, right: btn.right - 4, bottom: btn.bottom },
                l.btn_px,
                600,
                fg,
                flags,
            );
        }
        let _ = EndPaint(hwnd, &ps);
    }
}

/// 结束确认框：记录结果并销毁窗口，让模态循环收尾
unsafe fn finish(hwnd: HWND, result: u32) {
    unsafe {
        RESULT.store(result, Ordering::SeqCst);
        READY.store(false, Ordering::Relaxed);
        if IsWindow(Some(hwnd)).as_bool() {
            let _ = DestroyWindow(hwnd);
        }
    }
}

unsafe extern "system" fn confirm_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                paint(hwnd);
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                let l = Layout::new();
                let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                let hover = if hit_rect(x, y, l.cancel) {
                    1
                } else if hit_rect(x, y, l.delete) {
                    2
                } else {
                    0
                };
                if HOVER.swap(hover, Ordering::Relaxed) != hover {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                let cur = if hover != 0 {
                    LoadCursorW(None, IDC_HAND).unwrap_or_default()
                } else {
                    LoadCursorW(None, IDC_ARROW).unwrap_or_default()
                };
                let _ = SetCursor(Some(cur));
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                let l = Layout::new();
                let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                if hit_rect(x, y, l.delete) {
                    finish(hwnd, 1);
                } else if hit_rect(x, y, l.cancel) {
                    finish(hwnd, 2);
                }
                return LRESULT(0);
            }
            WM_KEYDOWN => {
                let vk = wparam.0 as u32;
                if vk == VK_ESCAPE.0 as u32 || vk == VK_RETURN.0 as u32 {
                    // 破坏性操作：回车与 ESC 都按「取消」兜底，避免误触直接删围栏
                    finish(hwnd, 2);
                    return LRESULT(0);
                }
            }
            WM_CLOSE => {
                finish(hwnd, 2);
                return LRESULT(0);
            }
            WM_ACTIVATE => {
                // 点到对话框外（桌面 / 其他窗口）视为取消，行为与原生菜单一致
                if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE
                    && READY.load(Ordering::Relaxed)
                    && RESULT.load(Ordering::Relaxed) == 0
                {
                    // 异步 WM_CLOSE 收尾，避免在 WM_ACTIVATE 回调里直接销毁窗口
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                return LRESULT(0);
            }
            WM_DESTROY => {
                READY.store(false, Ordering::Relaxed);
                HOVER.store(0, Ordering::Relaxed);
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

fn short_title(title: &str) -> String {
    let t = title.trim();
    let base = if t.is_empty() { "未命名围栏" } else { t };
    let mut out: String = base.chars().take(8).collect();
    if base.chars().count() > 8 {
        out.push('…');
    }
    out
}

/// 删除前确认：围栏内有图标时弹模态确认框，返回 true 表示用户确认删除。
/// `count` 为围栏内图标数；0 个图标不询问直接放行。
pub(crate) unsafe fn confirm_delete_fence(fence_id: u32, title: &str, count: usize) -> bool {
    unsafe {
        if count == 0 {
            return true;
        }
        // 已有确认框在显示（嵌套消息重入）：不再叠第二个
        if ACTIVE.swap(true, Ordering::SeqCst) {
            return false;
        }
        struct ActiveGuard;
        impl Drop for ActiveGuard {
            fn drop(&mut self) {
                ACTIVE.store(false, Ordering::SeqCst);
            }
        }
        let _guard = ActiveGuard;

        let Ok(hm) = GetModuleHandleW(None) else { return false };
        let hinst = HINSTANCE(hm.0);
        if !CLASS_REGISTERED.load(Ordering::Relaxed) {
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: WNDCLASS_STYLES(0),
                lpfnWndProc: Some(confirm_proc),
                hInstance: hinst,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: confirm_class(),
                ..Default::default()
            };
            if RegisterClassExW(&wc) == 0 {
                log_error!("注册删除确认框窗口类失败");
                return false;
            }
            CLASS_REGISTERED.store(true, Ordering::Relaxed);
        }

        let l = Layout::new();
        // 居中在目标围栏上（并钳制在所屏工作区内）；围栏已不在则退回工作区正中
        let (fx, fy, fw, fh) = app::app()
            .try_borrow()
            .ok()
            .and_then(|a| a.fence(fence_id).map(|f| (f.x, f.y, f.w, a.visible_h(f))))
            .unwrap_or((0, 0, 0, 0));
        let mons = crate::platform::monitors();
        let work = crate::monitors::monitor_for_rect(&mons, (fx, fy, fx + fw, fy + fh))
            .and_then(|i| mons.get(i))
            .map(|m| m.work)
            .unwrap_or_else(work_area);
        let cx = if fw > 0 { fx + fw / 2 } else { (work.0 + work.2) / 2 };
        let cy = if fh > 0 { fy + fh / 2 } else { (work.1 + work.3) / 2 };
        let x = (cx - l.w / 2).clamp(work.0, (work.2 - l.w).max(work.0));
        let y = (cy - l.h / 2).clamp(work.1, (work.3 - l.h).max(work.1));

        let st = short_title(title);
        if let Ok(mut g) = TEXT.lock() {
            *g = Some(ConfirmText {
                title: "删除围栏？".to_string(),
                line1: format!("围栏「{st}」内还有 {count} 个图标。"),
                line2: "删除后，这些图标会放回桌面并自动排序。".to_string(),
            });
        }
        RESULT.store(0, Ordering::SeqCst);
        HOVER.store(0, Ordering::Relaxed);
        READY.store(false, Ordering::Relaxed);

        let class_w = to_wide(CONFIRM_CLASS);
        let title_w = to_wide("删除围栏");
        let hwnd = match CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            PCWSTR(class_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            WS_POPUP,
            x,
            y,
            l.w,
            l.h,
            None,
            None,
            Some(hinst),
            None,
        ) {
            Ok(h) => h,
            Err(e) => {
                log_error!("创建删除确认框失败: {e}");
                if let Ok(mut g) = TEXT.lock() {
                    *g = None;
                }
                return false;
            }
        };
        let rgn = CreateRoundRectRgn(0, 0, l.w + 1, l.h + 1, l.radius * 2, l.radius * 2);
        if !rgn.0.is_null() {
            let _ = SetWindowRgn(hwnd, Some(rgn), true);
        }
        let _ = ShowWindow(hwnd, SW_SHOW);
        activate_menu_host(hwnd);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        READY.store(true, Ordering::Relaxed);
        let _ = InvalidateRect(Some(hwnd), None, true);

        // 模态循环：只泵消息，直到用户选择 / 取消 / 窗口被销毁 / 退出消息到达
        let mut msg = MSG::default();
        loop {
            let r = GetMessageW(&mut msg, None, 0, 0);
            if r.0 <= 0 {
                if r.0 == 0 {
                    // 收到 WM_QUIT：转交外层主循环，保证退出流程不丢
                    PostQuitMessage(msg.wParam.0 as i32);
                }
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
            if RESULT.load(Ordering::SeqCst) != 0 {
                break;
            }
        }
        // 兜底：消息循环因退出消息中断时窗口可能还活着
        if IsWindow(Some(hwnd)).as_bool() {
            let _ = DestroyWindow(hwnd);
        }
        if let Ok(mut g) = TEXT.lock() {
            *g = None;
        }
        RESULT.load(Ordering::SeqCst) == 1
    }
}
