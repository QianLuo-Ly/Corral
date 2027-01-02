//! 设置窗口（深色侧边栏，12 页）：欢迎 / 外观 / 图标 / 卷折 / 隐私 / 页面 / 规则 / 布局 /
//! 行为 / 门户 / 更新 / 关于。
//!
//! 每页都是真实可用的配置与操作：外观颜色与滑杆、图标着色 / Chameleon / Mica、贴顶卷折、
//! 速隐与排除项、桌面页管理、自动归类规则、布局快照、主题 / 吸附 / 自启动、Folder Portal
//! 绑定、软件更新检查、版本与配置目录。窗口完全自绘（GDI 双缓冲），输入按绘制时登记的
//! 命中区分发；规则输入与更新地址使用原生 EDIT 子控件（深色 WM_CTLCOLOREDIT），其余均为
//! 窗口自绘并即时生效。

use super::*;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32};

use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, HGDIOBJ,
    IntersectClipRect, RestoreDC, SRCCOPY, SaveDC, SelectObject,
};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_RETURN;
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, ES_PASSWORD, GetClientRect, GetWindowLongPtrW, GetWindowTextLengthW,
    GetWindowTextW, MoveWindow, GWLP_USERDATA, GWLP_WNDPROC, SetWindowLongPtrW, SetWindowTextW,
};

mod actions;
mod paint;
mod update;

pub(super) const WIN_W: i32 = 980;
pub(super) const WIN_H: i32 = 660;
pub(super) const SIDEBAR_W: i32 = 228;

/// 规则输入框 / 更新地址输入框在各自页面里的逻辑坐标与尺寸（paint 与命中布局共用）
pub(super) const RULE_EDIT_X: i32 = 284;
pub(super) const RULE_EDIT_Y: i32 = 202;
pub(super) const RULE_EDIT_W: i32 = 496;
pub(super) const RULE_EDIT_H: i32 = 34;
pub(super) const URL_EDIT_X: i32 = 284;
pub(super) const URL_EDIT_Y: i32 = 546;
pub(super) const URL_EDIT_W: i32 = 640;
pub(super) const URL_EDIT_H: i32 = 26;
/// 更新页：GitHub 访问令牌（私有仓库用，密码框）输入框
pub(super) const TOKEN_EDIT_X: i32 = 284;
pub(super) const TOKEN_EDIT_Y: i32 = 596;
pub(super) const TOKEN_EDIT_W: i32 = 640;
pub(super) const TOKEN_EDIT_H: i32 = 26;
/// 页面页「当前页名称」编辑框（逻辑坐标，paint 与命中布局共用）
pub(super) const PAGE_EDIT_X: i32 = 380;
pub(super) const PAGE_EDIT_Y: i32 = 540;
pub(super) const PAGE_EDIT_W: i32 = 300;
pub(super) const PAGE_EDIT_H: i32 = 34;

const WM_APP_UPDATE_DONE: u32 = WM_APP + 30;
/// 下载线程节流上报进度（不携带数据，窗口收到后按原子变量重绘进度条）
const WM_APP_UPDATE_PROGRESS: u32 = WM_APP + 31;
/// 下载结束（lparam = Box<update::DownloadResult>）
const WM_APP_UPDATE_DL_DONE: u32 = WM_APP + 32;

static SETTINGS_HWND: AtomicIsize = AtomicIsize::new(0);
static OPEN_ON_START: AtomicBool = AtomicBool::new(false);
static CLASS_REGISTERED: AtomicBool = AtomicBool::new(false);
static EDIT_BRUSH: AtomicIsize = AtomicIsize::new(0);
static EDIT_BRUSH_COLOR: AtomicU32 = AtomicU32::new(u32::MAX);
static RULE_OLD_PROC: AtomicIsize = AtomicIsize::new(0);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Page {
    Welcome,
    Personalize,
    Icons,
    Rollup,
    Privacy,
    Pages,
    Rules,
    Layout,
    Behavior,
    Portals,
    Update,
    About,
}

impl Page {
    pub(super) const ALL: [Page; 12] = [
        Page::Welcome,
        Page::Personalize,
        Page::Icons,
        Page::Rollup,
        Page::Privacy,
        Page::Pages,
        Page::Rules,
        Page::Layout,
        Page::Behavior,
        Page::Portals,
        Page::Update,
        Page::About,
    ];
    pub(super) fn title(self) -> &'static str {
        match self {
            Page::Welcome => "欢迎",
            Page::Personalize => "外观",
            Page::Icons => "图标",
            Page::Rollup => "卷折",
            Page::Privacy => "隐私",
            Page::Pages => "页面",
            Page::Rules => "规则",
            Page::Layout => "布局",
            Page::Behavior => "行为",
            Page::Portals => "门户",
            Page::Update => "更新",
            Page::About => "关于",
        }
    }
    pub(super) fn heading(self) -> &'static str {
        match self {
            Page::Welcome => "欢迎使用 Corral",
            Page::Personalize => "围栏外观",
            Page::Icons => "图标与材质效果",
            Page::Rollup => "贴顶卷折",
            Page::Privacy => "隐私与速隐",
            Page::Pages => "桌面页面",
            Page::Rules => "自动归类规则",
            Page::Layout => "布局管理",
            Page::Behavior => "桌面行为",
            Page::Portals => "文件夹门户",
            Page::Update => "软件更新",
            Page::About => "关于 Corral",
        }
    }
    pub(super) fn subtitle(self) -> &'static str {
        match self {
            Page::Welcome => "把桌面图标收进围栏：贴顶卷折、规则归类、多桌面页与文件夹门户。",
            Page::Personalize => "调整围栏的颜色与不透明度，修改立即作用到桌面上的围栏。",
            Page::Icons => "图标着色、Chameleon 与 Mica 云母材质，修改后立即刷新全部围栏。",
            Page::Rollup => "贴顶围栏可以像卷帘一样收起，只留一条标题栏；鼠标移上去自动展开。",
            Page::Privacy => "速隐后的恢复方式（托盘点按 / 桌面空白双击）、Peek 浮空预览与速隐排除项。",
            Page::Pages => "为不同桌面场景创建多个页面：只有当前页的围栏与图标会显示，点击列表即可切换。",
            Page::Rules => "支持关键词、*.ext、type: / ext: / size: / modified: 与 ! 排除；逗号或分号分隔，新图标自动归入。",
            Page::Layout => "保存当前全部围栏为一套布局，一键切换；应用前自动备份，可导出 / 导入 JSON。",
            Page::Behavior => "界面主题、吸附、开机自启动、退出行为与配置文件；修改立即生效并写入配置文件。",
            Page::Portals => "Folder Portal 把磁盘文件夹直接显示在围栏里：绑定后内容随文件夹实时刷新。",
            Page::Update => "检查并安装新版本，更新不会改动围栏布局与配置。",
            Page::About => "Corral：Rust 编写的 Windows 桌面图标分组工具，卷折 · 规则归类 · 多桌面页 · 文件夹门户。",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum ToggleId {
    RollupEnabled,
    SnapEnabled,
    DblclickHide,
    PeekEnabled,
    RestoreOnExit,
    Autostart,
    IconTinting,
    Chameleon,
    Mica,
    HideShortcutArrows,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum ButtonId {
    AddRule,
    CheckUpdate,
    /// 更新页：展开 / 收起自定义更新源与访问令牌（普通用户无需看到）
    ToggleUpdateAdvanced,
    OpenDownload,
    /// 更新页：一键更新（下载后自动静默安装并重新启动 Corral）
    UpdateNow,
    /// 更新页：只下载 Release 里的安装包资产（手动安装 / 安装向导）
    DownloadUpdate,
    /// 更新页：下载完成后静默安装并自动重新启动 Corral
    InstallNow,
    /// 更新页：下载完成后打开安装向导（逐步选择安装选项）
    RunInstaller,
    OpenConfigDir,
    /// 弹出系统取色对话框写入 custom_color
    PickCustomColor,
    /// 清除 custom_color，恢复预设调色板颜色
    ResetColor,
    /// 欢迎页：新建一个空围栏（复用托盘菜单的 CMD_NEW 流程）
    NewFence,
    /// 欢迎页：切换速隐（隐藏 / 显示桌面图标与围栏）
    ToggleIcons,
    /// 隐私页：重新显示首次速隐提示
    ResetQuickHideHint,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum SliderKind {
    Opacity,
    HoverPad,
    Hue,
    Saturation,
    Brightness,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Act {
    Nav(Page),
    /// u32::MAX 表示「全部围栏」
    Target(u32),
    Color(usize),
    Theme(crate::config::ThemeMode),
    Toggle(ToggleId),
    Slider(SliderKind),
    RuleFence(u32),
    RuleDelete(usize),
    Button(ButtonId),
    /// 布局管理：保存当前布局 / 应用第 n 条 / 删除第 n 条 / 导出 / 导入
    LayoutSave,
    LayoutApply(usize),
    LayoutDelete(usize),
    LayoutExport,
    LayoutImport,
    /// 桌面页：切换到指定页 / 新建页面 / 删除当前页 / 重命名当前页
    PageSwitch(u32),
    PageAdd,
    PageDelete,
    PageRename,
    /// 门户页：为指定围栏绑定文件夹 / 解除绑定
    PortalBind(u32),
    PortalUnbind(u32),
    /// 隐私页：切换指定围栏的「从速隐排除」
    QuickHideExclude(u32),
}

#[derive(Clone, Copy)]
pub(super) struct Hit {
    pub rect: RECT,
    pub act: Act,
}

pub(super) enum UpdateStatus {
    Idle,
    Checking,
    UpToDate(String),
    Available {
        version: String,
        notes: String,
        page_url: String,
        asset: Option<update::Asset>,
    },
    Downloading {
        version: String,
        /// true =「一键更新」：下载完成后自动静默安装并重启，不展示下载完成 / 向导按钮
        auto: bool,
    },
    Downloaded {
        version: String,
        path: String,
    },
    /// 已拉起静默安装程序：安装器会关闭 Corral、替换文件并自动重新启动
    Installing {
        version: String,
    },
    Failed(String),
}

pub(super) struct SettingsState {
    pub page: Page,
    pub hover: Option<Act>,
    /// None = 应用到全部围栏（同时更新新建围栏默认外观）
    pub personal_target: Option<u32>,
    pub rule_fence: Option<u32>,
    pub dragging: Option<SliderKind>,
    pub hits: Vec<Hit>,
    pub opacity_track: RECT,
    pub pad_track: RECT,
    pub hue_track: RECT,
    pub sat_track: RECT,
    pub bright_track: RECT,
    pub rule_edit: isize,
    pub url_edit: isize,
    pub token_edit: isize,
    /// 页面页「当前页名称」编辑框
    pub page_edit: isize,
    /// 编辑框里当前写入的是哪一页的名称（None = 下次绘制时按当前页刷新）
    pub page_edit_for: Option<u32>,
    pub edit_font: isize,
    pub update: UpdateStatus,
    /// 更新页「高级设置」是否展开（默认收起：不向普通用户展示更新源地址与令牌）
    pub update_advanced: bool,
    pub scale: f64,
    pub theme: paint::Theme,
    /// 复用的离屏双缓冲（避免每次 WM_PAINT 重建兼容 DC / 位图）
    mem_dc: isize,
    mem_bmp: isize,
    mem_old: isize,
    mem_w: i32,
    mem_h: i32,
}

impl SettingsState {
    pub(super) fn s(&self, v: i32) -> i32 {
        (v as f64 * self.scale).round() as i32
    }
    pub(super) fn srect(&self, x: i32, y: i32, w: i32, h: i32) -> RECT {
        let (x, y) = (self.s(x), self.s(y));
        let (w, h) = (self.s(w), self.s(h));
        RECT { left: x, top: y, right: x + w, bottom: y + h }
    }
}

pub(super) fn hit_at(st: &SettingsState, x: i32, y: i32) -> Option<Act> {
    st.hits
        .iter()
        .rev()
        .find(|h| x >= h.rect.left && x < h.rect.right && y >= h.rect.top && y < h.rect.bottom)
        .map(|h| h.act)
}

fn settings_class() -> PCWSTR {
    PCWSTR(static_wide(SETTINGS_CLASS).as_ptr())
}

pub(crate) fn set_open_settings_on_start() {
    OPEN_ON_START.store(true, Ordering::Relaxed);
}

pub(crate) fn take_open_settings_on_start() -> bool {
    OPEN_ON_START.swap(false, Ordering::Relaxed)
}

/// 已有实例在运行时，让它的主线程打开设置窗口
pub(crate) fn request_open_settings() -> bool {
    unsafe {
        match FindWindowW(w!("CorralTrayWindow"), None) {
            Ok(h) => PostMessageW(Some(h), WM_APP_OPEN_SETTINGS, WPARAM(0), LPARAM(0)).is_ok(),
            Err(_) => false,
        }
    }
}

/// 应用图标（exe 资源 ID 1，见 build.rs 的 assets/corral.ico）：大图标给任务栏，小图标给标题栏
unsafe fn app_icons() -> (
    windows::Win32::UI::WindowsAndMessaging::HICON,
    windows::Win32::UI::WindowsAndMessaging::HICON,
) {
    use windows::Win32::Foundation::HINSTANCE;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, HICON, IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTCOLOR, LoadIconW,
        LoadImageW, SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON,
    };
    use windows::core::PCWSTR;
    unsafe {
        let hinst = GetModuleHandleW(None).ok().map(|hm| HINSTANCE(hm.0));
        // MAKEINTRESOURCE(1) 是 Win32 约定（地址值 1 = 资源 ID 1），不能换成 ptr::dangling（u16 对齐值为 2）
        #[allow(clippy::manual_dangling_ptr)]
        let res = PCWSTR(1 as *const u16);
        let load = |cx: i32, cy: i32| -> HICON {
            LoadImageW(hinst, res, IMAGE_ICON, cx, cy, LR_DEFAULTCOLOR)
                .map(|h| HICON(h.0))
                .or_else(|_| LoadIconW(hinst, res))
                .or_else(|_| LoadIconW(None, IDI_APPLICATION))
                .unwrap_or_default()
        };
        let big = load(GetSystemMetrics(SM_CXICON), GetSystemMetrics(SM_CYICON));
        let small = load(GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON));
        (big, small)
    }
}

pub(crate) unsafe fn open_settings() {
    unsafe {
        let cur = SETTINGS_HWND.load(Ordering::Relaxed);
        if cur != 0 && IsWindow(Some(hwnd_from(cur))).as_bool() {
            let h = hwnd_from(cur);
            // 关闭只是隐藏窗口；再次打开时始终回到欢迎页
            let st = state_of(h);
            if !st.is_null() && (*st).page != Page::Welcome {
                switch_page(h, &mut *st, Page::Welcome);
            }
            let _ = ShowWindow(h, SW_SHOW);
            let _ = SetForegroundWindow(h);
            return;
        }
        let Ok(hm) = GetModuleHandleW(None) else { return };
        let hinst = HINSTANCE(hm.0);
        if !CLASS_REGISTERED.load(Ordering::Relaxed) {
            let (hicon, hicon_sm) = app_icons();
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(settings_proc),
                hInstance: hinst,
                hIcon: hicon,
                hIconSm: hicon_sm,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: settings_class(),
                ..Default::default()
            };
            if RegisterClassExW(&wc) == 0 {
                log_error!("注册设置窗口类失败");
                return;
            }
            CLASS_REGISTERED.store(true, Ordering::Relaxed);
        }
        let scale = dpi_scale(2.5);
        let w = (WIN_W as f64 * scale).round() as i32;
        let h = (WIN_H as f64 * scale).round() as i32;
        let style = WINDOW_STYLE(WS_OVERLAPPEDWINDOW.0 & !(WS_THICKFRAME.0 | WS_MAXIMIZEBOX.0));
        let mut rc = RECT { left: 0, top: 0, right: w, bottom: h };
        let _ = AdjustWindowRectEx(&mut rc, style, false, WINDOW_EX_STYLE(0));
        let (ww, wh) = (rc.right - rc.left, rc.bottom - rc.top);
        let (sw, sh) = screen_size();
        let x = ((sw - ww) / 2).max(0);
        let y = ((sh - wh) / 2).max(0);
        let title = to_wide("Corral 设置");
        match CreateWindowExW(
            WINDOW_EX_STYLE(0),
            settings_class(),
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
            Ok(h) => {
                SETTINGS_HWND.store(h.0 as isize, Ordering::Relaxed);
                let _ = ShowWindow(h, SW_SHOW);
                let _ = SetForegroundWindow(h);
                let _ = UpdateWindow(h);
            }
            Err(e) => log_error!("创建设置窗口失败: {e}"),
        }
    }
}

/// 程序退出时销毁设置窗口（释放自绘状态与子控件）
pub(crate) unsafe fn close_settings_window() {
    unsafe {
        let h = SETTINGS_HWND.load(Ordering::Relaxed);
        if h != 0 && IsWindow(Some(hwnd_from(h))).as_bool() {
            let _ = DestroyWindow(hwnd_from(h));
        }
        SETTINGS_HWND.store(0, Ordering::Relaxed);
    }
}

unsafe fn state_of(hwnd: HWND) -> *mut SettingsState {
    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsState }
}

/// 输入框背景画刷：颜色随主题变化时重建，避免每帧重绘泄漏 GDI 对象
unsafe fn edit_brush(color: [u8; 3]) -> HBRUSH {
    unsafe {
        let want = colorref(color).0;
        let v = EDIT_BRUSH.load(Ordering::Relaxed);
        if v != 0 && EDIT_BRUSH_COLOR.load(Ordering::Relaxed) == want {
            return HBRUSH(v as *mut c_void);
        }
        if v != 0 {
            let _ = DeleteObject(HGDIOBJ(v as *mut c_void));
        }
        let b = CreateSolidBrush(COLORREF(want));
        EDIT_BRUSH_COLOR.store(want, Ordering::Relaxed);
        EDIT_BRUSH.store(b.0 as isize, Ordering::Relaxed);
        b
    }
}

/// 把当前主题应用到窗口外框（DWM 深/浅色标题栏）与输入框，并刷新界面
pub(super) unsafe fn apply_window_theme(hwnd: HWND) {
    unsafe {
        let th = paint::resolve_theme();
        let dark: i32 = if th.dark { 1 } else { 0 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const i32 as *const c_void,
            size_of::<i32>() as u32,
        );
        // 运行中切换主题时强制重绘标题栏
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
        let st = state_of(hwnd);
        if !st.is_null() {
            (*st).theme = th;
            if (*st).rule_edit != 0 {
                let _ = InvalidateRect(Some(hwnd_from((*st).rule_edit)), None, true);
            }
            if (*st).url_edit != 0 {
                let _ = InvalidateRect(Some(hwnd_from((*st).url_edit)), None, true);
            }
            if (*st).token_edit != 0 {
                let _ = InvalidateRect(Some(hwnd_from((*st).token_edit)), None, true);
            }
        }
        let _ = InvalidateRect(Some(hwnd), None, true);
        let _ = UpdateWindow(hwnd);
    }
}

unsafe fn create_dark_edit(
    hwnd: HWND,
    hinst: HINSTANCE,
    limit: u32,
    cue: &str,
    font: HFONT,
    password: bool,
) -> HWND {
    unsafe {
        let style = WS_CHILD.0 | ES_AUTOHSCROLL as u32 | if password { ES_PASSWORD as u32 } else { 0 };
        let Ok(edit) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("EDIT"),
            w!(""),
            WINDOW_STYLE(style),
            0,
            0,
            10,
            10,
            Some(hwnd),
            None,
            Some(hinst),
            None,
        ) else {
            return HWND::default();
        };
        let _ = SendMessageW(edit, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
        let _ = SendMessageW(edit, 0x00C5, Some(WPARAM(limit as usize)), Some(LPARAM(0)));
        let cue_w = to_wide(cue);
        let _ = SendMessageW(edit, 0x1501, Some(WPARAM(1)), Some(LPARAM(cue_w.as_ptr() as isize)));
        edit
    }
}

/// 规则输入框子类化：回车直接添加规则并吞掉提示音
unsafe extern "system" fn rule_edit_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_KEYDOWN && wparam.0 as u32 == VK_RETURN.0 as u32 {
            let sh = SETTINGS_HWND.load(Ordering::Relaxed);
            if sh != 0 {
                let st = state_of(hwnd_from(sh));
                if !st.is_null() {
                    actions::add_rule_from_edit(hwnd_from(sh), &mut *st);
                }
            }
            return LRESULT(0);
        }
        if msg == WM_CHAR && (wparam.0 == 13 || wparam.0 == 27) {
            return LRESULT(0);
        }
        let old: WNDPROC = std::mem::transmute(RULE_OLD_PROC.load(Ordering::Relaxed));
        CallWindowProcW(old, hwnd, msg, wparam, lparam)
    }
}

unsafe fn has_fences() -> bool {
    app::app().try_borrow().map(|a| !a.cfg.fences.is_empty()).unwrap_or(false)
}

/// 按当前页面摆放 / 显示隐藏规则输入框与更新地址输入框
unsafe fn layout_edits(_hwnd: HWND, st: &SettingsState) {
    unsafe {
        let show_rule = st.page == Page::Rules && has_fences();
        let show_update = st.page == Page::Update;
        let show_update_fields = show_update && st.update_advanced;
        let show_page = st.page == Page::Pages;
        if st.page_edit != 0 {
            let e = hwnd_from(st.page_edit);
            let r = st.srect(PAGE_EDIT_X, PAGE_EDIT_Y, PAGE_EDIT_W, PAGE_EDIT_H);
            let _ = MoveWindow(e, r.left, r.top, r.right - r.left, r.bottom - r.top, true);
            let _ = ShowWindow(e, if show_page { SW_SHOW } else { SW_HIDE });
        }
        if st.rule_edit != 0 {
            let e = hwnd_from(st.rule_edit);
            let r = st.srect(RULE_EDIT_X, RULE_EDIT_Y, RULE_EDIT_W, RULE_EDIT_H);
            let _ = MoveWindow(e, r.left, r.top, r.right - r.left, r.bottom - r.top, true);
            let _ = ShowWindow(e, if show_rule { SW_SHOW } else { SW_HIDE });
        }
        if st.url_edit != 0 {
            let e = hwnd_from(st.url_edit);
            let r = st.srect(URL_EDIT_X, URL_EDIT_Y, URL_EDIT_W, URL_EDIT_H);
            let _ = MoveWindow(e, r.left, r.top, r.right - r.left, r.bottom - r.top, true);
            let _ = ShowWindow(e, if show_update_fields { SW_SHOW } else { SW_HIDE });
        }
        if st.token_edit != 0 {
            let e = hwnd_from(st.token_edit);
            let r = st.srect(TOKEN_EDIT_X, TOKEN_EDIT_Y, TOKEN_EDIT_W, TOKEN_EDIT_H);
            let _ = MoveWindow(e, r.left, r.top, r.right - r.left, r.bottom - r.top, true);
            let _ = ShowWindow(e, if show_update_fields { SW_SHOW } else { SW_HIDE });
        }
    }
}

/// 把更新地址与访问令牌输入框的内容写回配置（仅在变化时落盘）
pub(super) unsafe fn persist_update_fields(st: &mut SettingsState) {
    unsafe {
        if st.url_edit == 0 {
            return;
        }
        let url = read_edit_text(hwnd_from(st.url_edit));
        let token = if st.token_edit != 0 {
            read_edit_text(hwnd_from(st.token_edit))
        } else {
            String::new()
        };
        if let Ok(mut a) = app::app().try_borrow_mut() {
            let mut dirty = false;
            if a.cfg.settings.update_url != url {
                a.cfg.settings.update_url = url;
                dirty = true;
            }
            if a.cfg.settings.github_token != token {
                a.cfg.settings.github_token = token;
                dirty = true;
            }
            if dirty {
                a.save();
            }
        }
    }
}

pub(super) unsafe fn read_edit_text(edit: HWND) -> String {
    unsafe {
        // 按控件实际文本长度分配（+1 给结尾 NUL）：固定 1024 缓冲最多只读回 1023 个字符，
        // 恰好 1024 字符的更新地址会被截掉最后一个字符再存进配置
        let len = GetWindowTextLengthW(edit).max(0) as usize;
        let mut buf = vec![0u16; len + 1];
        let n = GetWindowTextW(edit, &mut buf);
        String::from_utf16_lossy(&buf[..n.max(0) as usize]).trim().to_string()
    }
}

pub(super) unsafe fn write_edit_text(edit: HWND, text: &str) {
    unsafe {
        let w = to_wide(text);
        let _ = SetWindowTextW(edit, PCWSTR(w.as_ptr()));
    }
}

unsafe fn switch_page(hwnd: HWND, st: &mut SettingsState, page: Page) {
    unsafe {
        if st.page == Page::Update && page != Page::Update {
            persist_update_fields(st);
        }
        st.page = page;
        st.hover = None;
        // 校验规则页 / 外观页里可能已被删除的围栏引用
        if let Ok(a) = app::app().try_borrow() {
            if let Some(id) = st.personal_target
                && a.fence(id).is_none() {
                    st.personal_target = None;
                }
            if let Some(id) = st.rule_fence
                && a.fence(id).is_none() {
                    st.rule_fence = None;
                }
            if st.rule_fence.is_none() {
                st.rule_fence = a.cfg.fences.first().map(|f| f.id);
            }
        }
        layout_edits(hwnd, st);
        let _ = InvalidateRect(Some(hwnd), None, true);
    }
}

unsafe fn on_lbutton_down(hwnd: HWND, st: &mut SettingsState, x: i32, y: i32) {
    unsafe {
        let Some(act) = hit_at(st, x, y) else { return };
        match act {
            Act::Nav(p) => switch_page(hwnd, st, p),
            Act::Target(id) => {
                st.personal_target = if id == u32::MAX {
                    None
                } else if app::app().try_borrow().map(|a| a.fence(id).is_some()).unwrap_or(false) {
                    Some(id)
                } else {
                    None
                };
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
            Act::Color(i) => {
                actions::apply_color(st, i);
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
            Act::Theme(mode) => {
                actions::apply_theme(hwnd, st, mode);
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
            Act::Toggle(t) => {
                actions::toggle_setting(hwnd, st, t);
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
            Act::Slider(kind) => {
                st.dragging = Some(kind);
                SetCapture(hwnd);
                apply_slider(st, kind, x);
                let r = paint::slider_dirty_rect(st, kind);
                let _ = InvalidateRect(Some(hwnd), Some(&r), false);
            }
            Act::RuleFence(id) => {
                st.rule_fence = Some(id);
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
            Act::RuleDelete(idx) => {
                actions::delete_rule(st, idx);
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
            Act::Button(b) => {
                actions::press_button(hwnd, st, b);
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
            Act::LayoutSave => {
                actions::layout_save();
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
            Act::LayoutApply(idx) => {
                actions::layout_apply(hwnd, idx);
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
            Act::LayoutDelete(idx) => {
                actions::layout_delete(idx);
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
            Act::LayoutExport => {
                actions::layout_export(hwnd);
            }
            Act::LayoutImport => {
                actions::layout_import(hwnd);
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
            Act::PageSwitch(id) => {
                actions::page_switch(hwnd, st, id);
            }
            Act::PageAdd => {
                actions::page_add(hwnd, st);
            }
            Act::PageDelete => {
                actions::page_delete(hwnd, st);
            }
            Act::PageRename => {
                actions::page_rename(st);
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
            Act::PortalBind(id) => {
                actions::portal_bind(hwnd, id);
            }
            Act::PortalUnbind(id) => {
                actions::portal_unbind(hwnd, id);
            }
            Act::QuickHideExclude(id) => {
                actions::toggle_quick_hide_exclude(hwnd, id);
            }
        }
    }
}

/// 只失效某个交互控件所在的矩形（鼠标悬停切换时避免整窗重画 / 全屏拷贝）
unsafe fn invalidate_act(hwnd: HWND, st: &SettingsState, act: Option<Act>) {
    unsafe {
        let Some(act) = act else { return };
        if let Some(h) = st.hits.iter().rev().find(|h| h.act == act) {
            let r = RECT {
                left: h.rect.left - 2,
                top: h.rect.top - 2,
                right: h.rect.right + 2,
                bottom: h.rect.bottom + 2,
            };
            let _ = InvalidateRect(Some(hwnd), Some(&r), false);
        }
    }
}

pub(super) fn apply_slider(st: &mut SettingsState, kind: SliderKind, x: i32) {
    let (track, min, max) = match kind {
        SliderKind::Opacity => (st.opacity_track, 25i32, 100i32),
        SliderKind::HoverPad => (st.pad_track, 0i32, 40i32),
        SliderKind::Hue => (st.hue_track, -180i32, 180i32),
        SliderKind::Saturation => (st.sat_track, 0i32, 200i32),
        SliderKind::Brightness => (st.bright_track, 0i32, 200i32),
    };
    let w = (track.right - track.left).max(1);
    let t = ((x - track.left) as f32 / w as f32).clamp(0.0, 1.0);
    let val = (min as f32 + t * (max - min) as f32).round() as i32;
    match kind {
        SliderKind::Opacity => actions::apply_opacity_pct(st, val),
        SliderKind::HoverPad => actions::apply_hover_pad(st, val),
        SliderKind::Hue => actions::apply_hue(st, val),
        SliderKind::Saturation => actions::apply_saturation_pct(st, val),
        SliderKind::Brightness => actions::apply_brightness_pct(st, val),
    }
}

unsafe extern "system" fn settings_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_CREATE => {
                let scale = dpi_scale(2.5);
                let mut st = Box::new(SettingsState {
                    page: Page::Welcome,
                    hover: None,
                    personal_target: None,
                    rule_fence: None,
                    dragging: None,
                    hits: Vec::new(),
                    opacity_track: RECT::default(),
                    pad_track: RECT::default(),
                    hue_track: RECT::default(),
                    sat_track: RECT::default(),
                    bright_track: RECT::default(),
                    rule_edit: 0,
                    url_edit: 0,
                    token_edit: 0,
                    page_edit: 0,
                    page_edit_for: None,
                    edit_font: 0,
                    update: UpdateStatus::Idle,
                    update_advanced: false,
                    scale,
                    theme: paint::resolve_theme(),
                    mem_dc: 0,
                    mem_bmp: 0,
                    mem_old: 0,
                    mem_w: 0,
                    mem_h: 0,
                });
                {
                    let a = app::app().borrow();
                    st.rule_fence = a.cfg.fences.first().map(|f| f.id);
                }
                apply_window_theme(hwnd);
                let hinst = HINSTANCE(GetModuleHandleW(None).map(|h| h.0).unwrap_or_default());
                let font = create_font("Microsoft YaHei UI", st.s(14), 400);
                st.edit_font = font.0 as isize;
                let rule = create_dark_edit(hwnd, hinst, 256, "关键词 / *.ext / type:image / !*.tmp，逗号或分号分隔", font, false);
                let url = create_dark_edit(hwnd, hinst, 1024, "https://github.com/QianLuo-Ly/Corral", font, false);
                let token = create_dark_edit(hwnd, hinst, 512, "私有仓库访问令牌（可留空，或设 GITHUB_TOKEN 环境变量）", font, true);
                let page_edit = create_dark_edit(hwnd, hinst, 64, "当前页面名称", font, false);
                st.rule_edit = rule.0 as isize;
                st.url_edit = url.0 as isize;
                st.token_edit = token.0 as isize;
                st.page_edit = page_edit.0 as isize;
                if !page_edit.0.is_null() {
                    let name = app::app().try_borrow().ok().map(|a| a.page_name(a.cfg.active_page)).unwrap_or_default();
                    write_edit_text(page_edit, &name);
                    st.page_edit_for = app::app().try_borrow().ok().map(|a| a.cfg.active_page);
                }
                if !rule.0.is_null() {
                    let old = SetWindowLongPtrW(rule, GWLP_WNDPROC, rule_edit_proc as *const () as usize as isize);
                    RULE_OLD_PROC.store(old, Ordering::Relaxed);
                }
                // 载入已保存的更新地址与访问令牌
                {
                    let a = app::app().borrow();
                    write_edit_text(url, &a.cfg.settings.update_url);
                    if !token.0.is_null() {
                        write_edit_text(token, &a.cfg.settings.github_token);
                    }
                }
                let ptr = Box::into_raw(st);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
                layout_edits(hwnd, &*ptr);
                return LRESULT(0);
            }
            WM_SIZE => {
                let st = state_of(hwnd);
                if !st.is_null() {
                    layout_edits(hwnd, &*st);
                }
                return LRESULT(0);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_CTLCOLOREDIT => {
                let hdc = HDC(wparam.0 as *mut c_void);
                let th = paint::resolve_theme();
                SetTextColor(hdc, colorref(th.edit_fg));
                SetBkColor(hdc, colorref(th.edit_bg));
                return LRESULT(edit_brush(th.edit_bg).0 as isize);
            }
            WM_PAINT => {
                let st = state_of(hwnd);
                if st.is_null() {
                    return DefWindowProcW(hwnd, msg, wparam, lparam);
                }
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let (cw, ch) = ((rc.right - rc.left).max(1), (rc.bottom - rc.top).max(1));
                let s = &mut *st;
                let mut mem_fresh = false;
                if s.mem_dc == 0 || s.mem_w != cw || s.mem_h != ch {
                    if s.mem_dc != 0 {
                        let old_mem = HDC(s.mem_dc as *mut c_void);
                        if s.mem_old != 0 {
                            SelectObject(old_mem, HGDIOBJ(s.mem_old as *mut c_void));
                        }
                        if s.mem_bmp != 0 {
                            let _ = DeleteObject(HGDIOBJ(s.mem_bmp as *mut c_void));
                        }
                        let _ = DeleteDC(old_mem);
                        s.mem_dc = 0;
                        s.mem_bmp = 0;
                        s.mem_old = 0;
                    }
                    let mem = CreateCompatibleDC(Some(hdc));
                    if !mem.0.is_null() {
                        let bmp = CreateCompatibleBitmap(hdc, cw, ch);
                        if !bmp.0.is_null() {
                            let old = SelectObject(mem, HGDIOBJ(bmp.0));
                            s.mem_dc = mem.0 as isize;
                            s.mem_bmp = bmp.0 as isize;
                            s.mem_old = old.0 as isize;
                            s.mem_w = cw;
                            s.mem_h = ch;
                            mem_fresh = true;
                        } else {
                            let _ = DeleteDC(mem);
                        }
                    }
                }
                if s.mem_dc != 0 {
                    let mem = HDC(s.mem_dc as *mut c_void);
                    let pr = ps.rcPaint;
                    // 离屏缓冲刚重建（首次显示 / 改大小）时整窗都还没有内容，必须全画
                    let partial = !mem_fresh && pr.right > pr.left && pr.bottom > pr.top;
                    // 只把无效区绘制进离屏缓冲：上一帧其余像素仍有效，GDI 绘制被裁到失效矩形，
                    // 拖滑杆 / 悬停切换这类小范围刷新不再整窗重画
                    let saved = if partial { SaveDC(mem) } else { 0 };
                    if partial {
                        let _ = IntersectClipRect(mem, pr.left, pr.top, pr.right, pr.bottom);
                    }
                    paint::paint_settings(s, mem, cw, ch);
                    if saved != 0 {
                        let _ = RestoreDC(mem, saved);
                    }
                    if partial {
                        let _ = BitBlt(
                            hdc,
                            pr.left,
                            pr.top,
                            pr.right - pr.left,
                            pr.bottom - pr.top,
                            Some(mem),
                            pr.left,
                            pr.top,
                            SRCCOPY,
                        );
                    } else {
                        let _ = BitBlt(hdc, 0, 0, cw, ch, Some(mem), 0, 0, SRCCOPY);
                    }
                } else {
                    paint::paint_settings(s, hdc, cw, ch);
                }
                let _ = EndPaint(hwnd, &ps);
                return LRESULT(0);
            }
            WM_LBUTTONDOWN => {
                let st = state_of(hwnd);
                if !st.is_null() {
                    let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                    on_lbutton_down(hwnd, &mut *st, x, y);
                }
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                let st = state_of(hwnd);
                if !st.is_null() {
                    let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                    if let Some(kind) = (*st).dragging {
                        apply_slider(&mut *st, kind, x);
                        let r = paint::slider_dirty_rect(&*st, kind);
                        let _ = InvalidateRect(Some(hwnd), Some(&r), false);
                    } else {
                        let now = hit_at(&*st, x, y);
                        if now != (*st).hover {
                            let old = (*st).hover;
                            (*st).hover = now;
                            invalidate_act(hwnd, &*st, old);
                            invalidate_act(hwnd, &*st, now);
                        }
                    }
                }
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                let st = state_of(hwnd);
                if !st.is_null() && (*st).dragging.is_some() {
                    (*st).dragging = None;
                    // 滑杆拖动全程只改内存，松手才写盘
                    if let Ok(a) = app::app().try_borrow() {
                        a.save();
                    }
                    let _ = ReleaseCapture();
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }
            WM_CAPTURECHANGED => {
                let st = state_of(hwnd);
                if !st.is_null() && (*st).dragging.take().is_some()
                    && let Ok(a) = app::app().try_borrow() {
                        a.save();
                    }
                return LRESULT(0);
            }
            WM_KEYDOWN => {
                if wparam.0 as u32 == VK_ESCAPE.0 as u32 {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                    return LRESULT(0);
                }
            }
            WM_SETTINGCHANGE => {
                // 系统主题切换（跟随系统模式）时重新解析配色
                apply_window_theme(hwnd);
                return LRESULT(0);
            }
            WM_APP_UPDATE_DONE => {
                let st = state_of(hwnd);
                if !st.is_null() && lparam.0 != 0 {
                    let res = Box::from_raw(lparam.0 as *mut update::UpdateResult);
                    (*st).update = if let Some(err) = res.error {
                        UpdateStatus::Failed(err)
                    } else if res.newer {
                        UpdateStatus::Available {
                            version: res.version,
                            notes: res.notes,
                            page_url: res.page_url,
                            asset: res.asset,
                        }
                    } else {
                        UpdateStatus::UpToDate("当前已是最新版本".to_string())
                    };
                    let _ = InvalidateRect(Some(hwnd), None, true);
                }
                return LRESULT(0);
            }
            WM_APP_UPDATE_PROGRESS => {
                let st = state_of(hwnd);
                if !st.is_null() && matches!((*st).update, UpdateStatus::Downloading { .. }) {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }
            WM_APP_UPDATE_DL_DONE => {
                let st = state_of(hwnd);
                if !st.is_null() && lparam.0 != 0 {
                    let auto = matches!((*st).update, UpdateStatus::Downloading { auto: true, .. });
                    let res = *Box::from_raw(lparam.0 as *mut update::DownloadResult);
                    (*st).update = match res.error {
                        Some(err) => UpdateStatus::Failed(err),
                        None if auto => match actions::launch_silent_installer(&res.path) {
                            Ok(()) => {
                                log_info!("已自动启动静默安装程序：{}", res.path);
                                UpdateStatus::Installing { version: res.version }
                            }
                            Err(e) => UpdateStatus::Failed(format!("启动静默安装失败：{e}")),
                        },
                        None => UpdateStatus::Downloaded { version: res.version, path: res.path },
                    };
                    let _ = InvalidateRect(Some(hwnd), None, true);
                }
                return LRESULT(0);
            }
            WM_CLOSE => {
                let st = state_of(hwnd);
                if !st.is_null() {
                    persist_update_fields(&mut *st);
                }
                let _ = ShowWindow(hwnd, SW_HIDE);
                return LRESULT(0);
            }
            WM_DESTROY => {
                let st = state_of(hwnd);
                if !st.is_null() {
                    persist_update_fields(&mut *st);
                }
                if SETTINGS_HWND.load(Ordering::Relaxed) == hwnd.0 as isize {
                    SETTINGS_HWND.store(0, Ordering::Relaxed);
                }
                return LRESULT(0);
            }
            WM_NCDESTROY => {
                let st = state_of(hwnd);
                if !st.is_null() {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    let boxed = Box::from_raw(st);
                    if boxed.edit_font != 0 {
                        let _ = DeleteObject(HGDIOBJ(boxed.edit_font as *mut c_void));
                    }
                    if boxed.mem_dc != 0 {
                        let mem = HDC(boxed.mem_dc as *mut c_void);
                        if boxed.mem_old != 0 {
                            SelectObject(mem, HGDIOBJ(boxed.mem_old as *mut c_void));
                        }
                        if boxed.mem_bmp != 0 {
                            let _ = DeleteObject(HGDIOBJ(boxed.mem_bmp as *mut c_void));
                        }
                        let _ = DeleteDC(mem);
                    }
                }
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_all_has_twelve_unique_pages() {
        assert_eq!(Page::ALL.len(), 12);
        let mut titles: Vec<&str> = Page::ALL.iter().map(|p| p.title()).collect();
        titles.sort_unstable();
        titles.dedup();
        assert_eq!(titles.len(), 12, "每个侧边栏页面标题必须唯一");
        let mut headings: Vec<&str> = Page::ALL.iter().map(|p| p.heading()).collect();
        headings.sort_unstable();
        headings.dedup();
        assert_eq!(headings.len(), 12, "每个页面大标题必须唯一");
        for p in Page::ALL {
            assert!(!p.title().is_empty(), "{p:?} 缺少标题");
            assert!(!p.heading().is_empty(), "{p:?} 缺少大标题");
            assert!(!p.subtitle().is_empty(), "{p:?} 缺少副标题");
        }
    }

    #[test]
    fn page_order_keeps_existing_pages_and_adds_new_ones() {
        // 原有 7 页全部保留，新增 5 页（欢迎 / 图标 / 隐私 / 门户 / 更新）
        for p in [
            Page::Personalize,
            Page::Rollup,
            Page::Rules,
            Page::Layout,
            Page::Pages,
            Page::Behavior,
            Page::About,
        ] {
            assert!(Page::ALL.contains(&p), "原有页面 {p:?} 丢失");
        }
        assert_eq!(Page::ALL[0], Page::Welcome);
        assert_eq!(Page::ALL[11], Page::About);
    }
}
