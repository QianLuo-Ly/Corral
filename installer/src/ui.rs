//! 安装 / 卸载程序窗口：深色单页界面，安装路径可编辑，选项自绘，操作即时反馈。

use crate::ops::{self, InstallOpts, Mode};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, CreateFontW, CreatePen, CreateSolidBrush,
    DEFAULT_CHARSET, DRAW_TEXT_FORMAT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, DrawTextW, FillRect,
    GetDeviceCaps, HBRUSH, HDC, HFONT, HGDIOBJ, LineTo, LOGPIXELSX, UpdateWindow,
    MoveToEx, OUT_DEFAULT_PRECIS, PS_SOLID, RoundRect, SelectObject, SetBkColor, SetBkMode,
    SetTextColor, TRANSPARENT, CreateCompatibleBitmap, BitBlt, CreateCompatibleDC, DeleteDC,
    DeleteObject, SRCCOPY,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    FileOpenDialog, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, IFileDialog,
    IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyWindow, DI_NORMAL, DrawIconEx, DispatchMessageW, GWLP_USERDATA, GetClientRect, GetMessageW,
    GetWindowLongPtrW, GetWindowTextW, HICON, IMAGE_ICON, LR_DEFAULTCOLOR,
    LoadImageW, MoveWindow, PostQuitMessage, RegisterClassExW, SetForegroundWindow,
    KillTimer, PostMessageW, SC_CLOSE, SetTimer, SetWindowLongPtrW, SetWindowTextW, ShowWindow,
    TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_CLOSE, WM_CREATE, WM_CTLCOLOREDIT, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_MOUSEMOVE, WM_NCDESTROY, WM_PAINT, WM_SIZE, WM_SYSCOMMAND, WM_TIMER, WNDCLASSEXW, WS_CHILD, WS_MAXIMIZEBOX,
    WS_OVERLAPPEDWINDOW, WS_THICKFRAME, WS_VISIBLE, ES_AUTOHSCROLL, SW_SHOW, MSG, IDC_ARROW,
    LoadCursorW, GetSystemMetrics, CS_HREDRAW, CS_VREDRAW, SM_CXICON, SM_CXSCREEN, SM_CXSMICON,
    SM_CYICON, SM_CYSCREEN, SM_CYSMICON,
};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::core::{PCWSTR, w};

const WIN_W: i32 = 600;
const HIT_PRIMARY: u32 = 1;
const HIT_CANCEL: u32 = 2;
const HIT_DESKTOP: u32 = 3;
const HIT_AUTOSTART: u32 = 4;
const HIT_BROWSE: u32 = 6;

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
/// 后台安装/卸载线程完成后 Post 给窗口的自定义消息
const WM_TASK_DONE: u32 = 0x8000 + 1;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Ready,
    Done,
}

struct RunParams {
    mode: Mode,
    opts: InstallOpts,
    scale: f64,
}

struct UiState {
    mode: Mode,
    phase: Phase,
    scale: f64,
    opts: InstallOpts,
    path_edit: isize,
    edit_font: isize,
    hits: Vec<(RECT, u32)>,
    hover: Option<u32>,
    status: String,
    error: Option<String>,
    /// 后台任务（安装/卸载要复制文件、跑系统脚本，不能阻塞 UI 线程）进行中
    busy: bool,
    task: Option<Receiver<Result<(), String>>>,
    /// 安装阶段进度（后台线程发送，主线程定时读取刷新 UI）
    progress: u32,
    stage: String,
    progress_rx: Option<Receiver<(u32, String)>>,
}

const TIMER_PROGRESS: usize = 1;

/// 把耗时的安装 / 卸载工作丢到后台线程，进度经通道回传，完成后 PostMessage 通知窗口刷新界面
fn spawn_task<F>(hwnd: HWND, st: &mut UiState, stage: &str, work: F)
where
    F: FnOnce(&dyn Fn(u32, &str)) -> Result<(), String> + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    let (ptx, prx) = mpsc::channel();
    st.busy = true;
    st.task = Some(rx);
    st.progress_rx = Some(prx);
    st.progress = 0;
    st.stage = stage.to_string();
    let addr = hwnd.0 as isize;
    std::thread::spawn(move || {
        let res = work(&|pct, s| {
            let _ = ptx.send((pct, s.to_string()));
        });
        let _ = tx.send(res);
        // 窗口若已销毁，PostMessage 会直接失败，无副作用
        let _ = unsafe {
            PostMessageW(
                Some(HWND(addr as *mut core::ffi::c_void)),
                WM_TASK_DONE,
                WPARAM(0),
                LPARAM(0),
            )
        };
    });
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
    let face = ops::wide_str("Microsoft YaHei UI");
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

/// 安装 / 卸载完成徽章：GDI+ 抗锯齿绿圆 + 居中圆头粗勾（GDI 的 Ellipse 无抗锯齿，边缘会有锯齿）
fn success_badge(st: &UiState, hdc: HDC, x: i32, y: i32, size: i32) {
    use windows::core::BOOL;
    use windows::Win32::Graphics::GdiPlus::{
        GdiplusStartup, GdiplusStartupInput, GdipCreateFromHDC, GdipCreatePen1, GdipCreateSolidFill,
        GdipDeleteBrush, GdipDeleteGraphics, GdipDeletePen, GdipDrawLines, GdipFillEllipse,
        GdipSetPenEndCap, GdipSetPenLineJoin, GdipSetPenStartCap, GdipSetSmoothingMode, GpBrush,
        LineCapRound, LineJoinRound, PointF, SmoothingModeAntiAlias, Status, UnitPixel,
    };
    static TOKEN: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let token = TOKEN.get_or_init(|| {
        let input = GdiplusStartupInput {
            GdiplusVersion: 1,
            DebugEventCallback: 0,
            SuppressBackgroundThread: BOOL(0),
            SuppressExternalCodecs: BOOL(0),
        };
        let mut token = 0usize;
        if unsafe { GdiplusStartup(&mut token, &input, std::ptr::null_mut()) } == Status(0) { token } else { 0 }
    });
    if *token == 0 {
        return;
    }
    unsafe {
        let mut g = std::ptr::null_mut();
        if GdipCreateFromHDC(hdc, &mut g) != Status(0) {
            return;
        }
        let _ = GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
        let d = (st.s(size) as f32) - 1.0;
        let (dx, dy) = (st.s(x) as f32 + 0.5, st.s(y) as f32 + 0.5);
        let green = 0xFF000000 | ((GREEN[0] as u32) << 16) | ((GREEN[1] as u32) << 8) | GREEN[2] as u32;
        let mut brush = std::ptr::null_mut();
        if GdipCreateSolidFill(green, &mut brush) == Status(0) {
            let _ = GdipFillEllipse(g, brush as *mut GpBrush, dx, dy, d, d);
            let _ = GdipDeleteBrush(brush as *mut GpBrush);
        }
        let mut pen = std::ptr::null_mut();
        if GdipCreatePen1(0xFFFFFFFF, st.s(4) as f32, UnitPixel, &mut pen) == Status(0) {
            let _ = GdipSetPenStartCap(pen, LineCapRound);
            let _ = GdipSetPenEndCap(pen, LineCapRound);
            let _ = GdipSetPenLineJoin(pen, LineJoinRound);
            let cx = dx + d / 2.0;
            let cy = dy + d / 2.0;
            let r = d / 2.0;
            let pts = [
                PointF { X: cx - r * 0.40, Y: cy + r * 0.01 },
                PointF { X: cx - r * 0.12, Y: cy + r * 0.30 },
                PointF { X: cx + r * 0.44, Y: cy - r * 0.30 },
            ];
            let _ = GdipDrawLines(g, pen, pts.as_ptr(), 3);
            let _ = GdipDeletePen(pen);
        }
        let _ = GdipDeleteGraphics(g);
    }
}

#[derive(Clone, Copy)]
enum BtnKind {
    Primary,
    Secondary,
    Danger,
    Disabled,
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
        BtnKind::Disabled => ([28, 32, 40], Some(CARD_BORDER), TEXT_MUTED),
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
    // 不再自绘蓝底白 C 兜底：统一使用 exe 内嵌真 logo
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
        &format!("Corral v{}", ops::VERSION),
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
    // 路径输入框由 EDIT 子控件绘制在 (34,137,440,20)，此处画外框使其一眼可辨
    fill_round(hdc, st.srect(32, 130, 444, 36), st.s(8), [20, 23, 30], Some([66, 76, 92]));
    button(st, hdc, 484, 130, 84, 36, "浏览…", BtnKind::Secondary, HIT_BROWSE);
    text(
        hdc,
        "默认安装到当前用户目录（C 盘）；可直接修改路径或点「浏览…」选其他磁盘。安装 / 卸载需要管理员权限，启动时会请求一次 UAC 授权，之后全程不再弹窗。",
        st.srect(32, 172, 536, 20),
        st.s(11),
        false,
        TEXT_MUTED,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );

    let card = st.srect(32, 204, 536, 112);
    fill_round(hdc, card, st.s(10), CARD, Some(CARD_BORDER));
    checkbox(st, hdc, 54, 226, "创建桌面快捷方式", st.opts.desktop, HIT_DESKTOP);
    checkbox(st, hdc, 54, 262, "开机自动启动 Corral", st.opts.autostart, HIT_AUTOSTART);

    let status_rect = st.srect(32, 360, 536, 42);
    if st.busy {
        // 进度条 + 当前阶段文案：点下「立即安装」立刻有可见反馈
        let bar = st.srect(32, 356, 536, 8);
        fill_round(hdc, bar, st.s(4), [38, 44, 56], None);
        let w = ((536 * st.progress.min(100) / 100) as i32).max(6);
        fill_round(hdc, st.srect(32, 356, w, 8), st.s(4), ACCENT, None);
        let label = format!("{}  {}%", st.stage, st.progress.min(100));
        text(
            hdc,
            &label,
            st.srect(32, 370, 536, 22),
            st.s(12),
            false,
            TEXT_DIM,
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
        );
    } else if let Some(err) = &st.error {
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

    let kind = if st.busy { BtnKind::Disabled } else { BtnKind::Primary };
    let label = if st.busy { "安装中…" } else { "立即安装" };
    button(st, hdc, 436, 408, 132, 38, label, kind, HIT_PRIMARY);
    button(st, hdc, 332, 408, 92, 38, "取消", BtnKind::Secondary, HIT_CANCEL);
}

fn paint_install_done(st: &mut UiState, hdc: HDC) {
    header(st, hdc, "安装完成", "Corral 已经准备好接管桌面图标分区。");
    success_badge(st, hdc, 44, 128, 56);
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
    let rows: [(&str, String); 5] = [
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
        ("运行状态", "已自动启动 Corral".to_string()),
    ];
    for (i, (k, v)) in rows.iter().enumerate() {
        let y = 218 + i as i32 * 31;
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
            if i == 0 { TEXT } else if i == 4 { GREEN } else { [206, 216, 230] },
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

    button(st, hdc, 436, 408, 132, 38, "完成", BtnKind::Primary, HIT_PRIMARY);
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

    // 卸载始终彻底清理：不保留配置与数据，也不提供「保留」选项
    let data_note = format!(
        "将同时删除全部配置与围栏数据（{}）、快捷方式、开机自启项、桌面右键菜单项和代码签名证书，卸载后不保留任何设置。",
        ops::data_dir_for(&st.opts.dir).display()
    );
    text(
        hdc,
        &data_note,
        st.srect(54, 226, 492, 58),
        st.s(13),
        false,
        TEXT_DIM,
        flags(DT_LEFT, DT_WORDBREAK, DT_NOPREFIX),
    );

    if st.busy {
        let bar = st.srect(32, 272, 536, 8);
        fill_round(hdc, bar, st.s(4), [38, 44, 56], None);
        let w = ((536 * st.progress.min(100) / 100) as i32).max(6);
        fill_round(hdc, st.srect(32, 272, w, 8), st.s(4), DANGER, None);
        let label = format!("{}  {}%（卸载中不可中断）", st.stage, st.progress.min(100));
        text(
            hdc,
            &label,
            st.srect(32, 284, 536, 22),
            st.s(12),
            false,
            TEXT_DIM,
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
        );
    } else if let Some(err) = &st.error {
        text(
            hdc,
            err,
            st.srect(32, 294, 536, 20),
            st.s(12),
            false,
            DANGER,
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
        );
    } else if !st.status.is_empty() {
        text(
            hdc,
            &st.status,
            st.srect(32, 294, 536, 20),
            st.s(12),
            false,
            TEXT_DIM,
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
        );
    }

    let kind = if st.busy { BtnKind::Disabled } else { BtnKind::Danger };
    let label = if st.busy { "卸载中…" } else { "卸载" };
    button(st, hdc, 436, 320, 132, 38, label, kind, HIT_PRIMARY);
    let cancel_kind = if st.busy { BtnKind::Disabled } else { BtnKind::Secondary };
    button(st, hdc, 332, 320, 92, 38, "取消", cancel_kind, HIT_CANCEL);
}

fn paint_uninstall_done(st: &mut UiState, hdc: HDC) {
    header(st, hdc, "卸载完成", "Corral 已从本机移除。");
    success_badge(st, hdc, 44, 122, 56);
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
    let note = "配置数据、快捷方式、开机自启、右键菜单与签名证书均已移除。\
                安装目录会在卸载程序退出后自动删除；若个别文件被 Explorer 占用，将在下次重启后自动清除。"
        .to_string();
    let card = st.srect(32, 190, 536, 70);
    fill_round(hdc, card, st.s(10), CARD, Some(CARD_BORDER));
    text(
        hdc,
        &note,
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

/// 「选择安装目录」对话框（IFileDialog，现代样式）：返回所选文件夹路径，取消或失败返回 None
unsafe fn pick_folder(initial: &str) -> Option<String> {
    unsafe {
        let dialog: IFileDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        if let Ok(opts) = dialog.GetOptions() {
            let _ = dialog.SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST);
        }
        let _ = dialog.SetTitle(w!("选择 Corral 安装目录"));
        let _ = dialog.SetOkButtonLabel(w!("安装到此目录"));
        if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(ops::wide_str(initial).as_ptr()), None) {
            let _ = dialog.SetFolder(&item);
        }
        if dialog.Show(None).is_err() {
            return None; // 用户取消
        }
        let item = dialog.GetResult().ok()?;
        let pw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = pw.to_string().ok()?;
        CoTaskMemFree(Some(pw.0 as *const core::ffi::c_void));
        let s = s.trim().to_string();
        (!s.is_empty() && std::path::Path::new(&s).is_dir()).then_some(s)
    }
}

unsafe fn layout_edit(st: &UiState) {
    unsafe {
        if st.path_edit != 0 {
            let e = HWND(st.path_edit as *mut core::ffi::c_void);
            let r = st.srect(34, 137, 440, 20);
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
                let RunParams { mode, opts, scale } = *params;
                let mut st = Box::new(UiState {
                    mode,
                    phase: Phase::Ready,
                    scale,
                    opts,
                    path_edit: 0,
                    edit_font: 0,
                    hits: Vec::new(),
                    hover: None,
                    status: String::new(),
                    error: None,
                    busy: false,
                    task: None,
                    progress: 0,
                    stage: String::new(),
                    progress_rx: None,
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
                    let face = ops::wide_str("Microsoft YaHei UI");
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
                    let initial = ops::wide_str(&st.opts.dir.display().to_string());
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
                // 后台任务进行中：按钮点击一律忽略，防止重复触发 / 中途关窗
                if s.busy {
                    return LRESULT(0);
                }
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
                    (Mode::Install, Phase::Ready, HIT_BROWSE) => {
                        let current = if s.path_edit != 0 {
                            read_edit(HWND(s.path_edit as *mut core::ffi::c_void))
                        } else {
                            String::new()
                        };
                        if let Some(picked) = pick_folder(&current) {
                            if s.path_edit != 0 {
                                let w = ops::wide_str(&picked);
                                let _ = SetWindowTextW(HWND(s.path_edit as *mut core::ffi::c_void), PCWSTR(w.as_ptr()));
                            }
                            s.error = None;
                        }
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
                        s.status.clear();
                        let opts = s.opts.clone();
                        spawn_task(hwnd, s, "正在准备安装…", move |report| {
                            ops::perform_install(&opts, Some(report))
                        });
                        // 同一消息内先把进度条画出来，再让后台线程开跑
                        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, true);
                        let _ = UpdateWindow(hwnd);
                        let _ = SetTimer(Some(hwnd), TIMER_PROGRESS, 60, None);
                    }
                    (Mode::Install, Phase::Done, HIT_PRIMARY) => {
                        let _ = DestroyWindow(hwnd);
                    }
                    (Mode::Uninstall, Phase::Ready, HIT_PRIMARY) => {
                        s.error = None;
                        s.status.clear();
                        spawn_task(hwnd, s, "正在准备卸载…", |report| {
                            ops::perform_uninstall(Some(report))
                        });
                        // 同一消息内先把进度条画出来，再让后台线程开跑
                        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, true);
                        let _ = UpdateWindow(hwnd);
                        let _ = SetTimer(Some(hwnd), TIMER_PROGRESS, 60, None);
                    }
                    (Mode::Uninstall, Phase::Done, HIT_PRIMARY) => {
                        let _ = DestroyWindow(hwnd);
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_TIMER => {
                if wparam.0 == TIMER_PROGRESS {
                    let st = state_of(hwnd);
                    if !st.is_null() {
                        let s = &mut *st;
                        if let Some(rx) = &s.progress_rx {
                            let mut changed = false;
                            while let Ok((pct, stage)) = rx.try_recv() {
                                s.progress = pct;
                                s.stage = stage;
                                changed = true;
                            }
                            if changed {
                                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
                            }
                        }
                    }
                    return LRESULT(0);
                }
            }
            WM_TASK_DONE => {
                let st = state_of(hwnd);
                if st.is_null() {
                    return LRESULT(0);
                }
                let _ = KillTimer(Some(hwnd), TIMER_PROGRESS);
                let s = &mut *st;
                // 收尾前把最后几条进度一并取走，避免 100% 丢在通道里
                if let Some(rx) = s.progress_rx.take() {
                    while let Ok((pct, stage)) = rx.try_recv() {
                        s.progress = pct;
                        s.stage = stage;
                    }
                }
                let Some(rx) = s.task.take() else { return LRESULT(0) };
                let Ok(res) = rx.try_recv() else {
                    // 消息先到了但结果还没写进通道（理论上不会发生，保险重投一次）
                    s.task = Some(rx);
                    let _ = PostMessageW(Some(hwnd), WM_TASK_DONE, WPARAM(0), LPARAM(0));
                    return LRESULT(0);
                };
                s.busy = false;
                match res {
                    Ok(()) => {
                        s.phase = Phase::Done;
                        if s.mode == Mode::Install {
                            s.status = "安装完成".to_string();
                            if s.path_edit != 0 {
                                // 禁用的 EDIT 会被 Windows 用系统白底重绘，糊在「安装完成」界面上；直接销毁
                                let _ = DestroyWindow(HWND(s.path_edit as *mut core::ffi::c_void));
                                s.path_edit = 0;
                            }
                            // 装完立即启用，不等用户点「完成」；顺带打开欢迎/设置面板
                            ops::launch_corral(&s.opts.dir, true);
                        } else {
                            s.status.clear();
                        }
                    }
                    Err(e) => {
                        s.status.clear();
                        let prefix = if s.mode == Mode::Install { "安装失败" } else { "卸载失败" };
                        s.error = Some(format!("{prefix}：{e}"));
                    }
                }
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, true);
                return LRESULT(0);
            }
            WM_KEYDOWN => {
                if wparam.0 as u32 == VK_ESCAPE.0 as u32 {
                    let st = state_of(hwnd);
                    if !st.is_null() && (*st).busy {
                        return LRESULT(0);
                    }
                    let _ = DestroyWindow(hwnd);
                    return LRESULT(0);
                }
            }
            WM_SYSCOMMAND => {
                // 系统菜单 / Alt+F4 的关闭请求：安装/卸载进行中一律吞掉，不允许中断
                if wparam.0 & 0xFFF0 == SC_CLOSE as usize {
                    let st = state_of(hwnd);
                    if !st.is_null() && (*st).busy {
                        return LRESULT(0);
                    }
                }
            }
            WM_CLOSE => {
                let st = state_of(hwnd);
                if !st.is_null() && (*st).busy {
                    // 安装/卸载进行中不响应关闭，避免半途退出留下残局
                    return LRESULT(0);
                }
                let _ = DestroyWindow(hwnd);
                return LRESULT(0);
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                return LRESULT(0);
            }
            WM_NCDESTROY => {
                let _ = KillTimer(Some(hwnd), TIMER_PROGRESS);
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

pub fn run(mode: Mode, opts: InstallOpts) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let Ok(hm) = GetModuleHandleW(None) else { return };
        let hinst = HINSTANCE(hm.0);
        let class = ops::wide_str(CLASS_NAME);
        // 标题栏 / 任务栏图标：用 exe 内嵌图标（资源 ID 1）。
        // LoadIconW 只按系统默认尺寸取图，DPI 缩放时可能失败；用 LoadImageW 显式加载大 / 小图标。
        let load_icon = |cx: i32, cy: i32| -> Option<HICON> {
            LoadImageW(Some(hinst), PCWSTR(1 as *const u16), IMAGE_ICON, cx, cy, LR_DEFAULTCOLOR)
                .map(|h| HICON(h.0))
                .ok()
        };
        let big = load_icon(GetSystemMetrics(SM_CXICON), GetSystemMetrics(SM_CYICON))
            .or_else(|| load_icon(32, 32))
            .unwrap_or_default();
        let small = load_icon(GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON))
            .or_else(|| load_icon(16, 16))
            .unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(proc_win),
            hInstance: hinst,
            hIcon: big,
            hIconSm: small,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
        let scale = system_scale();
        let logical_h = match mode {
            Mode::Install => 470,
            Mode::Uninstall => 378,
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
        let title = ops::wide_str(&title_str);
        let params = Box::into_raw(Box::new(RunParams { mode, opts, scale }));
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
                use windows::Win32::UI::WindowsAndMessaging::{ICON_BIG, ICON_SMALL, WM_SETICON};
                let _ = windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                    h,
                    WM_SETICON,
                    Some(WPARAM(ICON_SMALL as usize)),
                    Some(LPARAM(small.0 as isize)),
                );
                let _ = windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                    h,
                    WM_SETICON,
                    Some(WPARAM(ICON_BIG as usize)),
                    Some(LPARAM(big.0 as isize)),
                );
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
