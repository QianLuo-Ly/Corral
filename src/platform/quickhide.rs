//! 快速隐藏（对标 Fences Quick Hide）的决策纯函数 + 首次提示窗「我的图标哪里去了？」。
//!
//! 速隐本体由 `render::window::toggle_icons` / `apply_quick_hide_display` 执行：隐藏 DefView
//! 图标层与除排除项（`FenceConfig::exclude_quick_hide`）外的全部围栏面板/窗口；速隐期间的
//! Peek 浮空预览见 `platform::peek`。本模块只负责：
//! - 不依赖 Win32 的纯决策函数（哪些围栏参与隐藏 / 是否隐藏该围栏），便于单元测试；
//! - 首次速隐时弹出的非模态提示窗（原生 STATIC / BUTTON 子控件，DPI 缩放）：
//!   主标题 + 说明正文 + 「不再提示」复选框 + 「知道了」按钮；勾选后写
//!   `settings.quick_hide_hint_done = true` 并落盘，下次不再提示。

use super::*;
use windows::Win32::Graphics::Gdi::{GetDeviceCaps, LOGPIXELSX};

// ---------------------------------------------------------------- 纯决策逻辑

/// 速隐期间需要隐藏的围栏 id：除 `exclude_quick_hide` 排除项之外的全部围栏。
pub(crate) fn quick_hide_hidden_ids(fences: &[FenceConfig]) -> Vec<u32> {
    fences.iter().filter(|f| !f.exclude_quick_hide).map(|f| f.id).collect()
}

/// 该围栏在当前速隐状态下是否应被隐藏（速隐未激活时一律不隐藏；排除项永不隐藏）。
pub(crate) fn fence_hidden_by_quick_hide(f: &FenceConfig, quick_hidden: bool) -> bool {
    quick_hidden && !f.exclude_quick_hide
}

/// 纯函数：该围栏在平台层当前显示状态下是否应被隐藏（综合速隐隐藏集合、非当前页、Tab 非激活成员）。
/// `quick_hidden_ids` 为当前速隐遮盖需隐藏的围栏 id（速隐未激活或 Peek 浮空预览时为 None/空集合，
/// 全部围栏按正常态显示）；非当前页围栏与 Tab 非激活成员无论是否排除都保持隐藏。
pub(crate) fn fence_display_hidden(
    f: &FenceConfig,
    quick_hidden_ids: &[u32],
    active_page: u32,
    tab_hidden: bool,
) -> bool {
    quick_hidden_ids.contains(&f.id) || f.page != active_page || tab_hidden
}

// ---------------------------------------------------------------- 首次提示窗

/// 「知道了」按钮控件 id
const ID_OK: usize = 1;
/// 「不再提示」复选框控件 id
const ID_NOPROMPT: usize = 2;
/// STATIC 文本控件不解析 & 前缀快捷键
const SS_NOPREFIX: u32 = 0x0080;

static HINT_HWND: AtomicIsize = AtomicIsize::new(0);
static HINT_CHK: AtomicIsize = AtomicIsize::new(0);
static HINT_BTN: AtomicIsize = AtomicIsize::new(0);
static CLASS_REGISTERED: AtomicBool = AtomicBool::new(false);
/// 提示窗已完成首次显示（之后失焦才自动收起，避免创建过程中误关闭）
static HINT_READY: AtomicBool = AtomicBool::new(false);
/// 提示窗控件字体句柄（关闭窗口时释放）
static HINT_FONTS: Mutex<Vec<isize>> = Mutex::new(Vec::new());

fn hint_class() -> PCWSTR {
    static NAME: OnceLock<Vec<u16>> = OnceLock::new();
    let v = NAME.get_or_init(|| QUICK_HIDE_HINT_CLASS.encode_utf16().chain(std::iter::once(0)).collect());
    PCWSTR(v.as_ptr())
}

fn hint_brush() -> HBRUSH {
    static BRUSH: AtomicIsize = AtomicIsize::new(0);
    let v = BRUSH.load(Ordering::Relaxed);
    if v != 0 {
        return HBRUSH(v as *mut c_void);
    }
    let b = unsafe { CreateSolidBrush(COLORREF(0x00FF_FFFF)) };
    BRUSH.store(b.0 as isize, Ordering::Relaxed);
    b
}

/// 系统 DPI 缩放系数（96 DPI = 1.0），与设置窗口保持同一套换算
fn hint_scale() -> f64 {
    unsafe {
        let dc = GetDC(None);
        if dc.0.is_null() {
            return 1.0;
        }
        let dpi = GetDeviceCaps(Some(dc), LOGPIXELSX);
        ReleaseDC(None, dc);
        if dpi > 0 { (dpi as f64 / 96.0).clamp(0.75, 3.0) } else { 1.0 }
    }
}

unsafe fn add_child(
    parent: HWND,
    class: PCWSTR,
    text: &str,
    style: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    id: usize,
    font: isize,
    hinst: HINSTANCE,
) -> HWND {
    unsafe {
        let tw = to_wide(text);
        let ctl = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            PCWSTR(tw.as_ptr()),
            WINDOW_STYLE(style),
            x,
            y,
            w,
            h,
            Some(parent),
            Some(HMENU(id as *mut c_void)),
            Some(hinst),
            None,
        )
        .unwrap_or_default();
        if !ctl.0.is_null() && font != 0 {
            let _ = SendMessageW(ctl, WM_SETFONT, Some(WPARAM(font as usize)), Some(LPARAM(1)));
        }
        ctl
    }
}

/// 若用户勾选了「不再提示」则写入配置并保存（任何关闭路径都要调用，避免勾选后点别处丢失）。
unsafe fn commit_hint_choice() {
    unsafe {
        let chk = HINT_CHK.load(Ordering::Relaxed);
        let checked = chk != 0
            && SendMessageW(hwnd_from(chk), BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 == 1;
        if checked {
            if let Some(c) = app::try_app() {
                if let Ok(mut a) = c.try_borrow_mut() {
                    a.cfg.settings.quick_hide_hint_done = true;
                    a.save();
                }
            }
        }
    }
}

/// 关闭提示：先按复选框状态落盘，再销毁窗口。
unsafe fn finish_hint(hwnd: HWND) {
    unsafe {
        commit_hint_choice();
        let _ = DestroyWindow(hwnd);
    }
}

unsafe extern "system" fn hint_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_ERASEBKGND => {
                let hdc = HDC(wparam.0 as *mut c_void);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let _ = FillRect(hdc, &rc, hint_brush());
                return LRESULT(1);
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
                let hdc = HDC(wparam.0 as *mut c_void);
                SetBkColor(hdc, COLORREF(0x00FF_FFFF));
                SetTextColor(hdc, COLORREF(0x0020_2020));
                return LRESULT(hint_brush().0 as isize);
            }
            WM_COMMAND => {
                let id = (wparam.0 & 0xFFFF) as usize;
                if id == ID_OK {
                    finish_hint(hwnd);
                    return LRESULT(0);
                }
            }
            WM_CLOSE => {
                finish_hint(hwnd);
                return LRESULT(0);
            }
            WM_KEYDOWN => {
                let vk = wparam.0 as u32;
                if vk == VK_ESCAPE.0 as u32 {
                    finish_hint(hwnd);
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
                let fonts: Vec<isize> = match HINT_FONTS.lock() {
                    Ok(mut g) => std::mem::take(&mut *g),
                    Err(_) => Vec::new(),
                };
                for f in fonts {
                    if f != 0 {
                        let _ = DeleteObject(HGDIOBJ(f as *mut c_void));
                    }
                }
                HINT_HWND.store(0, Ordering::Relaxed);
                HINT_CHK.store(0, Ordering::Relaxed);
                HINT_BTN.store(0, Ordering::Relaxed);
                HINT_READY.store(false, Ordering::Relaxed);
                if let Some(c) = app::try_app() {
                    if let Ok(mut a) = c.try_borrow_mut() {
                        a.hint_open = false;
                    }
                }
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

/// 弹出首次速隐提示窗（非模态、置顶工具窗）：已确认过「不再提示」或窗口已开着时不重复创建。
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
                style: CS_HREDRAW | CS_VREDRAW,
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
        let s = hint_scale();
        let sc = |v: i32| -> i32 { (v as f64 * s).round() as i32 };
        let cw = sc(430);
        let ch = sc(172);
        let style = WINDOW_STYLE(
            WS_POPUP.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_CLIPCHILDREN.0,
        );
        let ex = WINDOW_EX_STYLE(WS_EX_TOPMOST.0 | WS_EX_TOOLWINDOW.0);
        let mut rc = RECT { left: 0, top: 0, right: cw, bottom: ch };
        let _ = AdjustWindowRectEx(&mut rc, style, false, ex);
        let (ww, wh) = (rc.right - rc.left, rc.bottom - rc.top);
        let (wl, wt, wr, wb) = work_area();
        let x = wl + ((wr - wl - ww) / 2).max(0);
        let y = wt + ((wb - wt - wh) / 3).max(0);
        // 先置状态再建窗：窗口过程 / 鼠标钩子都能立刻看到 hint_open 并放行事件
        app::app().borrow_mut().hint_open = true;
        let title = to_wide("Corral");
        let hwnd = match CreateWindowExW(
            ex,
            hint_class(),
            PCWSTR(title.as_ptr()),
            style,
            x,
            y,
            ww,
            wh,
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

        let face = to_wide("Microsoft YaHei");
        let mk_font = |px: i32, weight: i32| -> isize {
            CreateFontW(
                -sc(px),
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
            .0 as isize
        };
        let f_title = mk_font(19, 700);
        let f_body = mk_font(14, 400);
        let f_ui = mk_font(14, 400);
        if let Ok(mut fonts) = HINT_FONTS.lock() {
            *fonts = vec![f_title, f_body, f_ui];
        }

        // 标题 / 正文 / 复选框 / 按钮（逻辑坐标按 DPI 缩放）
        let _ = add_child(
            hwnd,
            w!("STATIC"),
            "我的图标哪里去了？",
            WS_CHILD.0 | WS_VISIBLE.0 | SS_NOPREFIX,
            sc(22),
            sc(16),
            sc(386),
            sc(30),
            101,
            f_title,
            hinst,
        );
        let _ = add_child(
            hwnd,
            w!("STATIC"),
            "图标只是被快速隐藏了，并未删除。\r\n再次双击桌面空白处（或双击托盘图标），即可恢复。",
            WS_CHILD.0 | WS_VISIBLE.0,
            sc(22),
            sc(54),
            sc(386),
            sc(48),
            102,
            f_body,
            hinst,
        );
        let chk = add_child(
            hwnd,
            w!("BUTTON"),
            "不再提示",
            (WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0) as u32 | BS_AUTOCHECKBOX as u32,
            sc(22),
            sc(118),
            sc(140),
            sc(24),
            ID_NOPROMPT,
            f_ui,
            hinst,
        );
        let btn = add_child(
            hwnd,
            w!("BUTTON"),
            "知道了",
            (WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0) as u32 | BS_DEFPUSHBUTTON as u32,
            sc(308),
            sc(112),
            sc(100),
            sc(34),
            ID_OK,
            f_ui,
            hinst,
        );
        HINT_CHK.store(chk.0 as isize, Ordering::Relaxed);
        HINT_BTN.store(btn.0 as isize, Ordering::Relaxed);

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = UpdateWindow(hwnd);
        if !btn.0.is_null() {
            let _ = SetFocus(Some(btn));
        }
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
        if let Some(c) = app::try_app() {
            if let Ok(mut a) = c.try_borrow_mut() {
                a.hint_open = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fence(id: u32, exclude: bool) -> FenceConfig {
        FenceConfig { id, exclude_quick_hide: exclude, ..Default::default() }
    }

    #[test]
    fn hidden_ids_are_all_fences_except_excluded() {
        let fences = vec![fence(1, false), fence(2, true), fence(3, false)];
        assert_eq!(quick_hide_hidden_ids(&fences), vec![1, 3]);
    }

    #[test]
    fn excluded_fence_stays_visible_when_quick_hidden() {
        let f = fence(7, true);
        assert!(!fence_hidden_by_quick_hide(&f, true));
        assert!(!fence_hidden_by_quick_hide(&f, false));
    }

    #[test]
    fn normal_fence_hidden_only_while_quick_hidden() {
        let f = fence(8, false);
        assert!(fence_hidden_by_quick_hide(&f, true));
        // 退出速隐后全部围栏恢复显示
        assert!(!fence_hidden_by_quick_hide(&f, false));
    }

    #[test]
    fn all_excluded_means_no_fence_hidden() {
        let fences = vec![fence(1, true), fence(2, true)];
        assert!(quick_hide_hidden_ids(&fences).is_empty());
    }

    #[test]
    fn peek_preview_shows_every_fence_while_quick_covering_hides_unexcluded() {
        let normal = fence(11, false);
        let excluded = fence(12, true);
        let fences = vec![normal.clone(), excluded.clone()];
        // 速隐遮盖（非预览）：未排除项隐藏、排除项保持可见
        let covering = quick_hide_hidden_ids(&fences);
        assert_eq!(covering, vec![11]);
        assert!(fence_display_hidden(&normal, &covering, 0, false));
        assert!(!fence_display_hidden(&excluded, &covering, 0, false));
        // Peek 浮空预览（不遮盖任何围栏）：全部围栏显示（含非排除项与排除项）
        let preview: Vec<u32> = Vec::new();
        assert!(!fence_display_hidden(&normal, &preview, 0, false));
        assert!(!fence_display_hidden(&excluded, &preview, 0, false));
        // 非当前页 / Tab 非激活成员：即使预览中或速隐排除项也保持隐藏
        assert!(fence_display_hidden(&excluded, &preview, 1, false));
        assert!(fence_display_hidden(&normal, &preview, 0, true));
        assert!(fence_display_hidden(&normal, &covering, 0, true));
    }
}
