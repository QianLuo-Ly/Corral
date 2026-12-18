//! 安装 / 卸载程序窗口：深色单页界面，安装路径可编辑，选项自绘，操作即时反馈。

use crate::ops::{self, InstallOpts, Mode};
use std::path::PathBuf;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, CreateFontW, CreatePen, CreateSolidBrush,
    DEFAULT_CHARSET, DRAW_TEXT_FORMAT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, DrawTextW, Ellipse, FillRect,
    GetDeviceCaps, HBRUSH, HDC, HFONT, HGDIOBJ, LineTo, LOGPIXELSX, UpdateWindow,
    MoveToEx, OUT_DEFAULT_PRECIS, PS_SOLID, RoundRect, SelectObject, SetBkColor, SetBkMode,
    SetTextColor, TRANSPARENT, CreateCompatibleBitmap, BitBlt, CreateCompatibleDC, DeleteDC,
    DeleteObject, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyWindow, DI_NORMAL, DrawIconEx, DispatchMessageW, GWLP_USERDATA, GetClientRect, GetMessageW,
    GetWindowLongPtrW, GetWindowTextW, HICON, IMAGE_ICON, LR_DEFAULTCOLOR, LoadIconW,
    LoadImageW, MoveWindow, PostQuitMessage, RegisterClassExW, SetForegroundWindow,
    SetWindowLongPtrW, ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_CLOSE, WM_CREATE, WM_CTLCOLOREDIT, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_MOUSEMOVE, WM_NCDESTROY, WM_PAINT, WM_SIZE, WNDCLASSEXW, WS_CHILD, WS_MAXIMIZEBOX,
    WS_OVERLAPPEDWINDOW, WS_THICKFRAME, WS_VISIBLE, ES_AUTOHSCROLL, SW_SHOW, MSG, IDC_ARROW,
    LoadCursorW, GetSystemMetrics, CS_HREDRAW, CS_VREDRAW, SM_CXSCREEN, SM_CYSCREEN,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, VK_ESCAPE};
use windows::core::{PCWSTR, w};

const WIN_W: i32 = 600;
const HIT_PRIMARY: u32 = 1;
const HIT_CANCEL: u32 = 2;
const HIT_DESKTOP: u32 = 3;
const HIT_AUTOSTART: u32 = 4;
const HIT_RUN: u32 = 5;
const HIT_PURGE: u32 = 6;

const BG: [u8; 3] = [22, 25, 31];
const CARD: [u8; 3] = [30, 34, 42];
const CARD_BORDER: [u8; 3] = [45, 51, 61];
const ROW_HOVER: [u8; 3] = [34, 40, 51];
const TEXT: [u8; 3] = [240, 243, 248];
const TEXT_DIM: [u8; 3] = [160, 170, 184];
const TEXT_MUTED: [u8; 3] = [112, 122, 136];
const ACCENT: [u8; 3] = [72, 148, 255];
const DANGER: [u8; 3] = [206, 76, 76];
const GREEN: [u8; 3] = [96, 200, 138];

const CLASS_NAME: &str = "CorralSetupWindow";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Ready,
    Done,
}

struct RunParams {
    mode: Mode,
    opts: InstallOpts,
    purge: bool,
    scale: f64,
}

struct UiState {
    mode: Mode,
    phase: Phase,
    scale: f64,
    opts: InstallOpts,
    purge: bool,
    path_edit: isize,
    edit_font: isize,
    hits: Vec<(RECT, u32)>,
    hover: Option<u32>,
    status: String,
    error: Option<String>,
}

impl UiState {
    fn s(&self, v: i32) -> i32 {
        (v as f64 * self.scale).round() as i32
    }
    fn srect(&self, x: i32, y: i32, w: i32, h: i32) -> RECT {
        let (x, y, w, h) = (self.s(x), self.s(y), self.s(w), self.s(h));
        RECT { left: x, top: y, right: x + w, bottom: y + h }
    }
}

fn rgb(c: [u8; 3]) -> COLORREF {
    COLORREF(c[0] as u32 | ((c[1] as u32) << 8) | ((c[2] as u32) << 16))
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn text(hdc: HDC, s: &str, r: RECT, px: i32, bold: bool, color: [u8; 3], f: DRAW_TEXT_FORMAT) -> i32 {
    unsafe {
        let mut w: Vec<u16> = s.encode_utf16().collect();
        let mut rc = r;
        let fo = SelectObject(hdc, HGDIOBJ(font(px, bold).0));
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, rgb(color));
        let n = DrawTextW(hdc, &mut w, &mut rc, f);
        SelectObject(hdc, fo);
        n
    }
}

fn system_scale() -> f64 {
    unsafe {
        let dc = windows::Win32::Graphics::Gdi::GetDC(None);
        if dc.0.is_null() {
            return 1.0;
        }
        let dpi = GetDeviceCaps(Some(dc), LOGPIXELSX);
        windows::Win32::Graphics::Gdi::ReleaseDC(None, dc);
        if dpi > 0 { (dpi as f64 / 96.0).clamp(0.75, 2.5) } else { 1.0 }
    }
}

fn font(px: i32, bold: bool) -> HFONT {
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<Vec<((i32, bool), isize)>>> = OnceLock::new();
    let m = CACHE.get_or_init(|| Mutex::new(Vec::new()));
    let mut g = match m.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    if let Some((_, h)) = g.iter().find(|(k, _)| *k == (px, bold)) {
        return HFONT(*h as *mut core::ffi::c_void);
    }
    let face = to_wide("Microsoft YaHei UI");
    let h = unsafe {
        CreateFontW(
            -px.max(8),
            0,
            0,
            0,
            if bold { 700 } else { 400 },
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
    };
    g.push(((px, bold), h.0 as isize));
    h
}

fn flags(a: DRAW_TEXT_FORMAT, b: DRAW_TEXT_FORMAT, c: DRAW_TEXT_FORMAT) -> DRAW_TEXT_FORMAT {
    DRAW_TEXT_FORMAT(a.0 | b.0 | c.0)
}

fn fill_rect(hdc: HDC, r: RECT, c: [u8; 3]) {
    unsafe {
        let b = CreateSolidBrush(rgb(c));
        let _ = FillRect(hdc, &r, b);
        let _ = DeleteObject(HGDIOBJ(b.0));
    }
}

fn fill_round(hdc: HDC, r: RECT, radius: i32, fill: [u8; 3], border: Option<[u8; 3]>) {
    unsafe {
        let brush = CreateSolidBrush(rgb(fill));
        let pen = CreatePen(PS_SOLID, 1, rgb(border.unwrap_or(fill)));
        let ob = SelectObject(hdc, HGDIOBJ(brush.0));
        let op = SelectObject(hdc, HGDIOBJ(pen.0));
        let d = (radius.max(0) * 2).max(1);
        let _ = RoundRect(hdc, r.left, r.top, r.right, r.bottom, d, d);
        SelectObject(hdc, ob);
        SelectObject(hdc, op);
        let _ = DeleteObject(HGDIOBJ(brush.0));
        let _ = DeleteObject(HGDIOBJ(pen.0));
    }
}

fn fill_circle(hdc: HDC, cx: i32, cy: i32, radius: i32, fill: [u8; 3], border: Option<[u8; 3]>) {
    unsafe {
        let brush = CreateSolidBrush(rgb(fill));
        let pen = CreatePen(PS_SOLID, 1, rgb(border.unwrap_or(fill)));
        let ob = SelectObject(hdc, HGDIOBJ(brush.0));
        let op = SelectObject(hdc, HGDIOBJ(pen.0));
        let _ = Ellipse(hdc, cx - radius, cy - radius, cx + radius, cy + radius);
        SelectObject(hdc, ob);
        SelectObject(hdc, op);
        let _ = DeleteObject(HGDIOBJ(brush.0));
        let _ = DeleteObject(HGDIOBJ(pen.0));
    }
}

fn check_mark(hdc: HDC, x: i32, y: i32, color: [u8; 3]) {
    unsafe {
        let pen = CreatePen(PS_SOLID, 2, rgb(color));
        let old = SelectObject(hdc, HGDIOBJ(pen.0));
        let _ = MoveToEx(hdc, x, y, None);
        let _ = LineTo(hdc, x + 4, y + 4);
        let _ = LineTo(hdc, x + 10, y - 4);
        SelectObject(hdc, old);
        let _ = DeleteObject(HGDIOBJ(pen.0));
    }
}

#[derive(Clone, Copy)]
enum BtnKind {
    Primary,
    Secondary,
    Danger,
}

fn button(st: &mut UiState, hdc: HDC, x: i32, y: i32, w: i32, h: i32, label: &str, kind: BtnKind, id: u32) {
    let r = st.srect(x, y, w, h);
    let hov = st.hover == Some(id);
    let (fill, border, fg) = match kind {
        BtnKind::Primary => (
            if hov { [104, 170, 255] } else { ACCENT },
            None,
            [255, 255, 255],
        ),
        BtnKind::Danger => (
            if hov { [224, 92, 92] } else { DANGER },
            None,
            [255, 255, 255],
        ),
        BtnKind::Secondary => (
            if hov { [50, 57, 72] } else { [38, 44, 56] },
            Some(if hov { [74, 86, 108] } else { CARD_BORDER }),
            TEXT,
        ),
    };
    fill_round(hdc, r, st.s(8), fill, border);
    let tr = RECT { left: r.left + st.s(4), top: r.top, right: r.right - st.s(4), bottom: r.bottom };
    text(
        hdc,
        label,
        tr,
        st.s(14),
        true,
        fg,
        flags(DT_CENTER, DT_SINGLELINE, DT_VCENTER),
    );
    st.hits.push((r, id));
}

fn checkbox(st: &mut UiState, hdc: HDC, x: i32, y: i32, label: &str, on: bool, id: u32) {
    let row = st.srect(40, y - 6, 520, 36);
    if st.hover == Some(id) {
        fill_round(hdc, row, st.s(7), ROW_HOVER, None);
    }
    let box_r = st.srect(x, y, 18, 18);
    if on {
        fill_round(hdc, box_r, st.s(4), ACCENT, Some(ACCENT));
        check_mark(hdc, box_r.left + st.s(4), box_r.top + st.s(9), [255, 255, 255]);
    } else {
        fill_round(hdc, box_r, st.s(4), [26, 30, 38], Some([92, 102, 118]));
    }
    let lr = st.srect(x + 28, y - 6, 460, 30);
    text(
        hdc,
        label,
        lr,
        st.s(14),
        false,
        TEXT,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    // 命中区整行可点
    let hit = st.srect(40, y - 6, 520, 36);
    st.hits.push((hit, id));
}

fn logo(st: &UiState, hdc: HDC, x: i32, y: i32, size: i32) {
    let r = st.srect(x, y, size, size);
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    // 用 exe 内嵌的 Corral 图标（资源 ID 1，见 build.rs）按当前 DPI 的物理尺寸渲染
    unsafe {
        if let Ok(hm) = GetModuleHandleW(None) {
            if let Ok(handle) = LoadImageW(
                Some(HINSTANCE(hm.0)),
                PCWSTR(1 as *const u16),
                IMAGE_ICON,
                w,
                h,
                LR_DEFAULTCOLOR,
            ) {
                let hicon = HICON(handle.0);
                let _ = DrawIconEx(hdc, r.left, r.top, hicon, w, h, 0, None, DI_NORMAL);
                let _ = DestroyIcon(hicon);
                return;
            }
        }
    }
    // 兜底：资源缺失时退回蓝底 C
    fill_round(hdc, r, st.s(10), ACCENT, None);
    text(
        hdc,
        "C",
        r,
        st.s(size * 3 / 5),
        true,
        [255, 255, 255],
        flags(DT_CENTER, DT_SINGLELINE, DT_VCENTER),
    );
}

fn header(st: &UiState, hdc: HDC, title: &str, subtitle: &str) {
    text(
        hdc,
        title,
        st.srect(32, 24, 440, 36),
        st.s(24),
        true,
        TEXT,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    text(
        hdc,
        subtitle,
        st.srect(32, 62, 456, 22),
        st.s(13),
        false,
        TEXT_DIM,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
    logo(st, hdc, WIN_W - 32 - 44, 28, 44);
    fill_rect(hdc, st.srect(32, 92, WIN_W - 64, 1), [38, 43, 53]);
}

fn paint_ui(st: &mut UiState, hdc: HDC, cw: i32, ch: i32) {
    st.hits.clear();
    fill_rect(hdc, RECT { left: 0, top: 0, right: cw, bottom: ch }, BG);
    match (st.mode, st.phase) {
        (Mode::Install, Phase::Ready) => paint_install_ready(st, hdc),
        (Mode::Install, Phase::Done) => paint_install_done(st, hdc),
        (Mode::Uninstall, Phase::Ready) => paint_uninstall_ready(st, hdc),
        (Mode::Uninstall, Phase::Done) => paint_uninstall_done(st, hdc),
    }
}

fn paint_install_ready(st: &mut UiState, hdc: HDC) {
    header(
        st,
        hdc,
        "Corral 安装程序",
        &format!("桌面围栏工具 v{}", ops::VERSION),
    );
    text(
        hdc,
        "安装位置",
        st.srect(32, 106, 200, 22),
        st.s(13),
        true,
        TEXT_DIM,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    // 路径输入框由子控件绘制在 (32,130,536,36)
    text(
        hdc,
        "默认安装到当前用户目录，无需管理员权限；可直接修改路径。",
        st.srect(32, 172, 536, 20),
        st.s(11),
        false,
        TEXT_MUTED,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );

    let card = st.srect(32, 204, 536, 148);
    fill_round(hdc, card, st.s(10), CARD, Some(CARD_BORDER));
    checkbox(st, hdc, 54, 226, "创建桌面快捷方式", st.opts.desktop, HIT_DESKTOP);
    checkbox(st, hdc, 54, 262, "开机自动启动 Corral", st.opts.autostart, HIT_AUTOSTART);
    checkbox(st, hdc, 54, 298, "安装完成后运行 Corral", st.opts.run, HIT_RUN);

    let status_rect = st.srect(32, 360, 536, 42);
    if let Some(err) = &st.error {
        text(
            hdc,
            err,
            status_rect,
            st.s(12),
            false,
            DANGER,
            flags(DT_LEFT, DT_WORDBREAK, DT_NOPREFIX),
        );
    } else if !st.status.is_empty() {
        text(
            hdc,
            &st.status,
            status_rect,
            st.s(12),
            false,
            TEXT_DIM,
            flags(DT_LEFT, DT_WORDBREAK, DT_NOPREFIX),
        );
    } else {
        text(
            hdc,
            "点击「立即安装」开始；安装包会释放主程序、卸载程序、快捷方式与卸载注册表项。",
            status_rect,
            st.s(12),
            false,
            TEXT_MUTED,
            flags(DT_LEFT, DT_WORDBREAK, DT_NOPREFIX),
        );
    }

    button(st, hdc, 436, 408, 132, 38, "立即安装", BtnKind::Primary, HIT_PRIMARY);
    button(st, hdc, 332, 408, 92, 38, "取消", BtnKind::Secondary, HIT_CANCEL);
}

fn paint_install_done(st: &mut UiState, hdc: HDC) {
    header(st, hdc, "安装完成", "Corral 已经准备好接管桌面图标分区。");
    let icon = st.srect(44, 128, 56, 56);
    fill_circle(
        hdc,
        (icon.left + icon.right) / 2,
        (icon.top + icon.bottom) / 2,
        st.s(28),
        GREEN,
        None,
    );
    check_mark(
        hdc,
        icon.left + st.s(15),
        icon.top + st.s(31),
        [255, 255, 255],
    );
    text(
        hdc,
        "安装成功",
        st.srect(118, 132, 400, 32),
        st.s(20),
        true,
        TEXT,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    text(
        hdc,
        "程序文件、卸载程序和开始菜单快捷方式已就绪。",
        st.srect(118, 162, 430, 22),
        st.s(13),
        false,
        TEXT_DIM,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );

    let card = st.srect(32, 204, 536, 172);
    fill_round(hdc, card, st.s(10), CARD, Some(CARD_BORDER));
    let rows: [(&str, String); 4] = [
        ("安装位置", st.opts.dir.display().to_string()),
        (
            "桌面快捷方式",
            if st.opts.desktop { "已创建".to_string() } else { "未创建".to_string() },
        ),
        (
            "开机自启",
            if st.opts.autostart { "已启用".to_string() } else { "未启用".to_string() },
        ),
        (
            "开始菜单",
            "已创建 Corral / Corral 设置".to_string(),
        ),
    ];
    for (i, (k, v)) in rows.iter().enumerate() {
        let y = 224 + i as i32 * 34;
        text(
            hdc,
            k,
            st.srect(54, y, 110, 26),
            st.s(13),
            false,
            TEXT_MUTED,
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
        );
        text(
            hdc,
            v,
            st.srect(170, y, 376, 26),
            st.s(13),
            true,
            if i == 0 { TEXT } else { [206, 216, 230] },
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
        );
    }

    if let Some(err) = &st.error {
        text(
            hdc,
            err,
            st.srect(32, 384, 536, 20),
            st.s(12),
            false,
            DANGER,
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
        );
    }

    let (label, w) = if st.opts.run {
        ("完成并启动 Corral", 172)
    } else {
        ("完成", 132)
    };
    button(st, hdc, 568 - w, 408, w, 38, label, BtnKind::Primary, HIT_PRIMARY);
}

fn paint_uninstall_ready(st: &mut UiState, hdc: HDC) {
    header(
        st,
        hdc,
        "卸载 Corral",
        "移除程序文件、快捷方式、开机自启项与卸载注册表信息。",
    );
    let card = st.srect(32, 108, 536, 112);
    fill_round(hdc, card, st.s(10), CARD, Some(CARD_BORDER));
    text(
        hdc,
        "安装位置",
        st.srect(54, 122, 200, 20),
        st.s(12),
        false,
        TEXT_MUTED,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    text(
        hdc,
        &st.opts.dir.display().to_string(),
        st.srect(54, 146, 492, 54),
        st.s(13),
        true,
        TEXT,
        flags(DT_LEFT, DT_WORDBREAK, DT_NOPREFIX),
    );

    checkbox(
        st,
        hdc,
        54,
        238,
        "同时删除配置和围栏数据（%APPDATA%\\Corral）",
        st.purge,
        HIT_PURGE,
    );

    let status_rect = st.srect(32, 274, 536, 20);
    if let Some(err) = &st.error {
        text(
            hdc,
            err,
            status_rect,
            st.s(12),
            false,
            DANGER,
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
        );
    } else if !st.status.is_empty() {
        text(
            hdc,
            &st.status,
            status_rect,
            st.s(12),
            false,
            TEXT_DIM,
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
        );
    }

    button(st, hdc, 436, 298, 132, 38, "卸载", BtnKind::Danger, HIT_PRIMARY);
    button(st, hdc, 332, 298, 92, 38, "取消", BtnKind::Secondary, HIT_CANCEL);
}

fn paint_uninstall_done(st: &mut UiState, hdc: HDC) {
    header(st, hdc, "卸载完成", "Corral 已从本机移除。");
    let icon = st.srect(44, 122, 56, 56);
    fill_circle(
        hdc,
        (icon.left + icon.right) / 2,
        (icon.top + icon.bottom) / 2,
        st.s(28),
        GREEN,
        None,
    );
    check_mark(
        hdc,
        icon.left + st.s(15),
        icon.top + st.s(31),
        [255, 255, 255],
    );
    text(
        hdc,
        "已完成清理",
        st.srect(118, 126, 400, 32),
        st.s(20),
        true,
        TEXT,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    text(
        hdc,
        "程序文件、快捷方式、开机自启项和卸载注册表项均已移除。",
        st.srect(118, 158, 430, 22),
        st.s(13),
        false,
        TEXT_DIM,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
    let note = if st.purge {
        "配置数据已一并删除。安装目录会在程序退出后自动清理。"
    } else {
        "配置数据保留在 %APPDATA%\\Corral；安装目录会在程序退出后自动清理。"
    };
    let card = st.srect(32, 190, 536, 70);
    fill_round(hdc, card, st.s(10), CARD, Some(CARD_BORDER));
    text(
        hdc,
        note,
        st.srect(54, 202, 492, 46),
        st.s(13),
        false,
        [206, 216, 230],
        flags(DT_LEFT, DT_WORDBREAK, DT_NOPREFIX),
    );
    button(st, hdc, 436, 298, 132, 38, "关闭", BtnKind::Primary, HIT_PRIMARY);
}

unsafe fn state_of(hwnd: HWND) -> *mut UiState {
    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut UiState }
}

unsafe fn read_edit(edit: HWND) -> String {
    unsafe {
        let mut buf = [0u16; 1024];
        let n = GetWindowTextW(edit, &mut buf);
        String::from_utf16_lossy(&buf[..n.max(0) as usize]).trim().to_string()
    }
}

unsafe fn layout_edit(st: &UiState) {
    unsafe {
        if st.path_edit != 0 {
            let e = HWND(st.path_edit as *mut core::ffi::c_void);
            let r = st.srect(32, 130, 536, 36);
            let _ = MoveWindow(e, r.left, r.top, r.right - r.left, r.bottom - r.top, true);
        }
    }
}

unsafe fn hit_test(st: &UiState, x: i32, y: i32) -> Option<u32> {
    st.hits
        .iter()
        .rev()
        .find(|(r, _)| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
        .map(|(_, id)| *id)
}

unsafe extern "system" fn proc_win(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_CREATE => {
                let cs = &*(lparam.0 as *const CREATESTRUCTW);
                let params = Box::from_raw(cs.lpCreateParams as *mut RunParams);
                let RunParams { mode, opts, purge, scale } = *params;
                let mut st = Box::new(UiState {
                    mode,
                    phase: Phase::Ready,
                    scale,
                    opts,
                    purge,
                    path_edit: 0,
                    edit_font: 0,
                    hits: Vec::new(),
                    hover: None,
                    status: String::new(),
                    error: None,
                });
                let dark: i32 = 1;
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_USE_IMMERSIVE_DARK_MODE,
                    &dark as *const i32 as *const core::ffi::c_void,
                    std::mem::size_of::<i32>() as u32,
                );
                if mode == Mode::Install {
                    let hinst = HINSTANCE(GetModuleHandleW(None).map(|h| h.0).unwrap_or_default());
                    let face = to_wide("Microsoft YaHei UI");
                    let f = CreateFontW(
                        -st.s(14),
                        0,
                        0,
                        0,
                        400,
                        0,
                        0,
                        0,
                        DEFAULT_CHARSET,
                        OUT_DEFAULT_PRECIS,
                        CLIP_DEFAULT_PRECIS,
                        CLEARTYPE_QUALITY,
                        0,
                        PCWSTR(face.as_ptr()),
                    );
                    st.edit_font = f.0 as isize;
                    let initial = to_wide(&st.opts.dir.display().to_string());
                    let edit = CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        w!("EDIT"),
                        PCWSTR(initial.as_ptr()),
                        WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | ES_AUTOHSCROLL as u32),
                        0,
                        0,
                        10,
                        10,
                        Some(hwnd),
                        None,
                        Some(hinst),
                        None,
                    );
                    if let Ok(e) = edit {
                        let _ = windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                            e,
                            windows::Win32::UI::WindowsAndMessaging::WM_SETFONT,
                            Some(WPARAM(f.0 as usize)),
                            Some(LPARAM(1)),
                        );
                        st.path_edit = e.0 as isize;
                    }
                }
                let ptr = Box::into_raw(st);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
                layout_edit(&*ptr);
                return LRESULT(0);
            }
            WM_SIZE => {
                let st = state_of(hwnd);
                if !st.is_null() {
                    layout_edit(&*st);
                }
                return LRESULT(0);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_CTLCOLOREDIT => {
                let hdc = HDC(wparam.0 as *mut core::ffi::c_void);
                // 用静态画刷避免每次重绘泄漏；颜色与深色输入框一致
                use std::sync::atomic::{AtomicIsize, Ordering};
                static BRUSH: AtomicIsize = AtomicIsize::new(0);
                let v = BRUSH.load(Ordering::Relaxed);
                let brush = if v != 0 {
                    HBRUSH(v as *mut core::ffi::c_void)
                } else {
                    let b = CreateSolidBrush(rgb([20, 23, 30]));
                    BRUSH.store(b.0 as isize, Ordering::Relaxed);
                    b
                };
                SetTextColor(hdc, rgb(TEXT));
                SetBkColor(hdc, rgb([20, 23, 30]));
                return LRESULT(brush.0 as isize);
            }
            WM_PAINT => {
                let st = state_of(hwnd);
                if st.is_null() {
                    return DefWindowProcW(hwnd, msg, wparam, lparam);
                }
                let mut ps = windows::Win32::Graphics::Gdi::PAINTSTRUCT::default();
                let hdc = windows::Win32::Graphics::Gdi::BeginPaint(hwnd, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let (cw, ch) = ((rc.right - rc.left).max(1), (rc.bottom - rc.top).max(1));
                let mem = CreateCompatibleDC(Some(hdc));
                let bmp = CreateCompatibleBitmap(hdc, cw, ch);
                let old = SelectObject(mem, HGDIOBJ(bmp.0));
                paint_ui(&mut *st, mem, cw, ch);
                let _ = BitBlt(hdc, 0, 0, cw, ch, Some(mem), 0, 0, SRCCOPY);
                SelectObject(mem, old);
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                let _ = DeleteDC(mem);
                let _ = windows::Win32::Graphics::Gdi::EndPaint(hwnd, &ps);
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                let st = state_of(hwnd);
                if !st.is_null() {
                    let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                    let now = hit_test(&*st, x, y);
                    if now != (*st).hover {
                        (*st).hover = now;
                        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
                    }
                }
                return LRESULT(0);
            }
            WM_LBUTTONDOWN => {
                let st = state_of(hwnd);
                if st.is_null() {
                    return LRESULT(0);
                }
                let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                let Some(id) = hit_test(&*st, x, y) else { return LRESULT(0) };
                let s = &mut *st;
                match (s.mode, s.phase, id) {
                    (_, Phase::Ready, HIT_CANCEL) => {
                        let _ = DestroyWindow(hwnd);
                    }
                    (Mode::Install, Phase::Ready, HIT_DESKTOP) => {
                        s.opts.desktop = !s.opts.desktop;
                        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, true);
                    }
                    (Mode::Install, Phase::Ready, HIT_AUTOSTART) => {
                        s.opts.autostart = !s.opts.autostart;
                        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, true);
                    }
                    (Mode::Install, Phase::Ready, HIT_RUN) => {
                        s.opts.run = !s.opts.run;
                        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, true);
                    }
                    (Mode::Uninstall, Phase::Ready, HIT_PURGE) => {
                        s.purge = !s.purge;
                        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, true);
                    }
                    (Mode::Install, Phase::Ready, HIT_PRIMARY) => {
                        if s.path_edit != 0 {
                            let text = read_edit(HWND(s.path_edit as *mut core::ffi::c_void));
                            if text.is_empty() {
                                s.error = Some("安装目录不能为空。".to_string());
                                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, true);
                                return LRESULT(0);
                            }
                            s.opts.dir = PathBuf::from(text);
                        }
                        s.error = None;
                        s.status = "正在安装…".to_string();
                        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, true);
                        let _ = UpdateWindow(hwnd);
                        let res = ops::perform_install(&s.opts);
                        match res {
                            Ok(()) => {
                                s.phase = Phase::Done;
                                s.status = "安装完成".to_string();
                                if s.path_edit != 0 {
                                    let _ = EnableWindow(HWND(s.path_edit as *mut core::ffi::c_void), false);
                                }
                            }
                            Err(e) => {
                                s.status.clear();
                                s.error = Some(format!("安装失败：{e}"));
                            }
                        }
                        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, true);
                    }
                    (Mode::Install, Phase::Done, HIT_PRIMARY) => {
                        let dir = s.opts.dir.clone();
                        let run = s.opts.run;
                        if run {
                            ops::launch_corral(&dir);
                        }
                        let _ = DestroyWindow(hwnd);
                    }
                    (Mode::Uninstall, Phase::Ready, HIT_PRIMARY) => {
                        s.error = None;
                        s.status = "正在卸载…".to_string();
                        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, true);
                        let _ = UpdateWindow(hwnd);
                        match ops::perform_uninstall(s.purge) {
                            Ok(()) => {
                                s.phase = Phase::Done;
                                s.status.clear();
                            }
                            Err(e) => {
                                s.status.clear();
                                s.error = Some(format!("卸载失败：{e}"));
                            }
                        }
                        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, true);
                    }
                    (Mode::Uninstall, Phase::Done, HIT_PRIMARY) => {
                        let _ = DestroyWindow(hwnd);
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_KEYDOWN => {
                if wparam.0 as u32 == VK_ESCAPE.0 as u32 {
                    let _ = DestroyWindow(hwnd);
                    return LRESULT(0);
                }
            }
            WM_CLOSE => {
                let _ = DestroyWindow(hwnd);
                return LRESULT(0);
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                return LRESULT(0);
            }
            WM_NCDESTROY => {
                let st = state_of(hwnd);
                if !st.is_null() {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    let boxed = Box::from_raw(st);
                    if boxed.edit_font != 0 {
                        let _ = DeleteObject(HGDIOBJ(boxed.edit_font as *mut core::ffi::c_void));
                    }
                }
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

pub fn run(mode: Mode, opts: InstallOpts, purge: bool) {
    unsafe {
        let Ok(hm) = GetModuleHandleW(None) else { return };
        let hinst = HINSTANCE(hm.0);
        let class = to_wide(CLASS_NAME);
        // 标题栏 / 任务栏图标：用 exe 内嵌图标（资源 ID 1）
        let app_icon = LoadIconW(Some(hinst), PCWSTR(1 as *const u16)).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(proc_win),
            hInstance: hinst,
            hIcon: app_icon,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
        let scale = system_scale();
        let logical_h = match mode {
            Mode::Install => 470,
            Mode::Uninstall => 360,
        };
        let style = WINDOW_STYLE(WS_OVERLAPPEDWINDOW.0 & !(WS_THICKFRAME.0 | WS_MAXIMIZEBOX.0));
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: (WIN_W as f64 * scale).round() as i32,
            bottom: (logical_h as f64 * scale).round() as i32,
        };
        let _ = AdjustWindowRectEx(&mut rc, style, false, WINDOW_EX_STYLE(0));
        let (ww, wh) = (rc.right - rc.left, rc.bottom - rc.top);
        let sw = GetSystemMetrics(SM_CXSCREEN);
        let sh = GetSystemMetrics(SM_CYSCREEN);
        let x = ((sw - ww) / 2).max(0);
        let y = ((sh - wh) / 2).max(0);
        let title_str = match mode {
            Mode::Install => format!("Corral 安装程序 v{}", ops::VERSION),
            Mode::Uninstall => "卸载 Corral".to_string(),
        };
        let title = to_wide(&title_str);
        let params = Box::into_raw(Box::new(RunParams { mode, opts, purge, scale }));
        match CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class.as_ptr()),
            PCWSTR(title.as_ptr()),
            style,
            x,
            y,
            ww,
            wh,
            None,
            None,
            Some(hinst),
            Some(params as *mut core::ffi::c_void),
        ) {
            Ok(h) => {
                let _ = ShowWindow(h, SW_SHOW);
                let _ = SetForegroundWindow(h);
                let _ = UpdateWindow(h);
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            Err(e) => {
                let _ = Box::from_raw(params);
                let _ = e;
            }
        }
    }
}
