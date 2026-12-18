//! Folder Portals：围栏绑定磁盘文件夹（`FenceConfig.portal_path = Some(path)`）后，
//! 在围栏内容区显示该文件夹的真实内容（图标 + 名称网格，可滚动、双击打开、右键菜单），
//! 随围栏移动 / 缩放 / 卷折 / 隐藏，不干扰桌面图标体系。
//!
//! 设计要点：
//! - 每个绑定文件夹的围栏对应一个独立顶层门户窗口（`WS_POPUP` + `WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`），
//!   只覆盖围栏内容区（标题栏仍由 Corral 面板绘制，不抢标题栏交互）；`WM_MOUSEACTIVATE` 返回
//!   `MA_NOACTIVATE`，点击不激活、不抢焦点；
//! - 门户窗口自绘（GDI 双缓冲）：背景复用围栏面板完全相同的合成算法（`paint::render_fence_base_ex`
//!   + `paint::composite_opaque_style`），与围栏主体像素一致；再叠图标与名称（GDI `DrawTextW`）；
//! - 隐藏宿主窗口 `CorralPortalHost` 自带定时器自驱动同步（读取 App 全局状态里的围栏几何 / 路径 /
//!   外观，轮询目录 mtime 刷新条目），不依赖 render / window 模块改动；全部窗口与定时器都在主线程；
//! - Z 序：门户始终紧贴在桌面 shell 顶层窗口（`GetAncestor(defview, GA_ROOT)`）正上方
//!   （`SetWindowPos(hwnd, anchor)`），因此高于桌面 / 图标层，又低于任何普通应用窗口，
//!   切到别的软件时不会挡人；Win+D 把门户最小化时由定时器无激活地恢复；
//! - 没有 portal 时不创建任何门户窗口（宿主定时器空闲 1s 一拍，零可见开销）。

use super::*;
use crate::app::appearance;
use crate::config::FenceConfig;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, DrawTextW, SetBkMode, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DRAW_TEXT_FORMAT, DT_CENTER, DT_END_ELLIPSIS,
    DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_SYSTEM,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Controls::{IImageList, ILD_TRANSPARENT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_DOWN, VK_END, VK_F5, VK_HOME, VK_LEFT, VK_RIGHT, VK_UP,
};
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileDialog, IShellItem, SHCreateItemFromParsingName, SHGetFileInfoW, SHGetImageList,
    ShellExecuteW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_SYSICONINDEX, SHGFI_USEFILEATTRIBUTES,
    SHIL_EXTRALARGE, SIGDN_FILESYSPATH, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS,
};
use std::collections::{HashMap, VecDeque};
use std::os::windows::fs::MetadataExt as _;
use std::path::Path;
use std::sync::atomic::AtomicU32;

// ---------------------------------------------------------------- 常量

const HOST_CLASS: &str = "CorralPortalHost";
const ENTRY_CLASS: &str = "CorralPortalEntry";
/// 宿主窗口定时器 id（挂在自有宿主窗口上，与其他模块的定时器互不干扰）
const TIMER_PORTAL: usize = 0x504F;
/// 有门户窗口可见时的同步间隔
const TICK_ACTIVE_MS: u32 = 100;
/// 围栏拖动 / 缩放中的同步间隔（门户跟手）
const TICK_DRAG_MS: u32 = 32;
/// 没有任何门户时的空闲巡检间隔
const TICK_IDLE_MS: u32 = 1000;
/// 目录 mtime 轮询间隔
const DIR_POLL_MS: u64 = 500;
/// 图标句柄缓存上限（超出按插入顺序淘汰并 DestroyIcon）
const MAX_ICON_CACHE: usize = 384;

/// 网格左右留白
const GRID_PAD_X: i32 = 8;
/// 网格上下留白
const GRID_PAD_Y: i32 = 6;
/// 内容区最小可见高度，低于它不显示门户（折叠 / 卷帘收起）
const MIN_CONTENT_H: i32 = 16;
/// `WM_MOUSELEAVE`（TrackMouseEvent 的 TME_LEAVE 通知；windows crate 未导出该常量）
const WM_MOUSELEAVE: u32 = 0x02A3;

// 门户右键菜单命令 id（自包含，不与 menu.rs 的命令冲突）
const CMD_OPEN_ENTRY: usize = 0x5101;
const CMD_OPEN_FOLDER: usize = 0x5102;
const CMD_OPEN_EXPLORER: usize = 0x5103;
const CMD_REFRESH: usize = 0x5104;
const CMD_UNBIND: usize = 0x5105;

// ---------------------------------------------------------------- 纯逻辑（可单测，不依赖窗口）

/// 门户里的一个条目（文件夹或文件）
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PortalEntry {
    pub name: String,
    pub is_dir: bool,
}

/// 网格布局（门户客户区坐标）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GridLayout {
    pub cols: i32,
    pub vis_rows: i32,
    pub left: i32,
    pub top: i32,
    pub cell_w: i32,
    pub cell_h: i32,
    /// 图标绘制边长（像素）
    pub icon: i32,
    /// 标签字号（像素）
    pub font_px: i32,
    /// 单行文字行高
    pub line_h: i32,
}

impl GridLayout {
    /// 给定条目数需要的总行数
    pub(crate) fn total_rows(&self, count: usize) -> i32 {
        let cols = self.cols.max(1);
        if count == 0 { 0 } else { ((count as i32) + cols - 1) / cols }
    }
    /// 最大滚动行偏移
    pub(crate) fn max_scroll(&self, count: usize) -> i32 {
        (self.total_rows(count) - self.vis_rows.max(1)).max(0)
    }
    /// 第 index 条在客户区里的格子左上角（已含滚动偏移）
    pub(crate) fn cell_xy(&self, index: i32, scroll: i32) -> (i32, i32) {
        let cols = self.cols.max(1);
        let col = index.rem_euclid(cols);
        let row = index.div_euclid(cols);
        (self.left + col * self.cell_w, self.top + (row - scroll) * self.cell_h)
    }
}

/// 围栏内容区屏幕矩形 (x, y, w, h)：去掉标题栏后的区域。
/// `vis_h` 为当前可见高度（运行时卷帘动画高度 / 折叠时仅 TITLE_H）。可见高度不够时返回 None（隐藏门户）。
pub(crate) fn content_rect(f: &FenceConfig, vis_h: i32) -> Option<(i32, i32, i32, i32)> {
    let h = vis_h - TITLE_H;
    if f.w < 48 || h < MIN_CONTENT_H {
        return None;
    }
    let y = if f.titlebar_at_bottom() { f.y } else { f.y + TITLE_H };
    Some((f.x, y, f.w, h))
}

/// 按客户区尺寸与图标格步进计算网格布局（列数 / 可见行数 / 图标与字号）
pub(crate) fn grid_layout(w: i32, h: i32, cell_w: i32, cell_h: i32) -> GridLayout {
    let cell_w = cell_w.max(56);
    let cell_h = cell_h.max(56);
    let cols = ((w - 2 * GRID_PAD_X) / cell_w).max(1);
    let vis_rows = ((h - 2 * GRID_PAD_Y) / cell_h).max(1);
    let left = ((w - cols * cell_w) / 2).max(0);
    let icon = ((cell_h as f32) * 0.5).round().clamp(16.0, 48.0) as i32;
    let font_px = ((cell_h as f32) * 0.165).round().clamp(11.0, 20.0) as i32;
    let line_h = font_px + 3;
    GridLayout { cols, vis_rows, left, top: GRID_PAD_Y, cell_w, cell_h, icon, font_px, line_h }
}

/// 滚动行钳制：`scroll ∈ [0, max(0, total_rows - vis_rows)]`
pub(crate) fn clamp_scroll_row(scroll: i32, total_rows: i32, vis_rows: i32) -> i32 {
    scroll.clamp(0, (total_rows - vis_rows.max(1)).max(0))
}

/// 滚轮增量（WHEEL_DELTA 的倍数）对应的新滚动行：向上滚（delta > 0）减行，向下滚加行
pub(crate) fn scroll_for_wheel(scroll: i32, delta: i32, total_rows: i32, vis_rows: i32) -> i32 {
    if delta == 0 {
        return clamp_scroll_row(scroll, total_rows, vis_rows);
    }
    let notches = ((delta.abs() + 119) / 120).max(1);
    let next = if delta > 0 { scroll - notches } else { scroll + notches };
    clamp_scroll_row(next, total_rows, vis_rows)
}

/// 客户区坐标命中第几个条目（含滚动偏移；落在空白处 / 越界返回 None）
pub(crate) fn hit_item(l: &GridLayout, count: usize, scroll: i32, px: i32, py: i32) -> Option<usize> {
    if count == 0 || px < l.left || py < l.top {
        return None;
    }
    let dx = px - l.left;
    let dy = py - l.top;
    let col = dx / l.cell_w;
    let row_vis = dy / l.cell_h;
    if col < 0 || col >= l.cols || row_vis < 0 || row_vis >= l.vis_rows {
        return None;
    }
    let idx = (row_vis + scroll) * l.cols + col;
    if idx < 0 || idx as usize >= count { None } else { Some(idx as usize) }
}

/// 条目排序：文件夹在前，组内按名称（忽略大小写）升序，同名再按原样（稳定）
pub(crate) fn sort_entries(entries: &mut [PortalEntry]) {
    entries.sort_by_cached_key(|e| (!e.is_dir, e.name.to_lowercase(), e.name.clone()));
}

/// 标签字符宽度（半角 1 单位、全角 / 中文 2 单位）
fn unit_width(c: char) -> usize {
    if (c as u32) < 0x80 { 1 } else { 2 }
}

/// 标签换行：按显示宽度预算拆成至多 `max_lines` 行；放不下时末行截断并加省略号 `…`
pub(crate) fn wrap_label(name: &str, max_units: usize, max_lines: usize) -> Vec<String> {
    let max_units = max_units.max(2);
    let max_lines = max_lines.max(1);
    let chars: Vec<char> = name.trim().chars().collect();
    if chars.is_empty() {
        return Vec::new();
    }
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        let mut used = 0usize;
        let mut j = i;
        while j < chars.len() {
            let u = unit_width(chars[j]);
            if used + u > max_units && j > i {
                break;
            }
            used += u;
            j += 1;
        }
        ranges.push((i, j));
        i = j;
        if ranges.len() == max_lines {
            break;
        }
    }
    let truncated = i < chars.len();
    let last = ranges.len() - 1;
    let mut out: Vec<String> = Vec::with_capacity(ranges.len());
    for (k, &(s, e)) in ranges.iter().enumerate() {
        if truncated && k == last {
            // 末行给省略号留 2 个单位
            let mut used = 0usize;
            let mut j = s;
            while j < e {
                let u = unit_width(chars[j]);
                if used + u + 2 > max_units && j > s {
                    break;
                }
                used += u;
                j += 1;
            }
            let mut line: String = chars[s..j].iter().collect();
            line.push('…');
            out.push(line);
        } else {
            out.push(chars[s..e].iter().collect());
        }
    }
    out
}

/// 图标缓存键：文件夹 / 普通文件按扩展名共享（取扩展名默认图标），exe / lnk 等按完整路径（各自独立图标）
pub(crate) fn icon_cache_key(name: &str, is_dir: bool, full_path: &str) -> String {
    if is_dir {
        return "dir".to_string();
    }
    let lower = name.to_ascii_lowercase();
    let ext = Path::new(&lower).extension().and_then(|e| e.to_str()).unwrap_or("");
    match ext {
        "exe" | "lnk" | "ico" | "cur" | "url" | "scr" | "cpl" | "msi" => format!("p:{full_path}"),
        _ => format!("e:{ext}"),
    }
}

/// 把预乘 alpha 的帧缓冲合成为不透明像素（无壁纸时退回纯色底，与 `paint::composite_opaque` 同一混合公式）
fn blend_over_solid(data: &[u32], w: usize, h: usize, bg: [u8; 3]) -> Vec<u32> {
    let n = (w * h).min(data.len());
    let solid = 0xFF00_0000u32 | ((bg[0] as u32) << 16) | ((bg[1] as u32) << 8) | bg[2] as u32;
    let mut out = vec![solid; w * h];
    for (i, &s) in data.iter().take(n).enumerate() {
        let sa = s >> 24;
        if sa == 0 {
            continue;
        }
        if sa == 255 {
            out[i] = s;
            continue;
        }
        let inv = 255 - sa;
        let r = (((s >> 16) & 0xFF) + (bg[0] as u32 * inv + 127) / 255).min(255);
        let g = (((s >> 8) & 0xFF) + (bg[1] as u32 * inv + 127) / 255).min(255);
        let b = ((s & 0xFF) + (bg[2] as u32 * inv + 127) / 255).min(255);
        out[i] = 0xFF00_0000 | (r << 16) | (g << 8) | b;
    }
    out
}

// ---------------------------------------------------------------- 运行时状态

static HOST_HWND: AtomicIsize = AtomicIsize::new(0);
static TIMER_MS: AtomicU32 = AtomicU32::new(0);

fn host_class() -> PCWSTR {
    static NAME: OnceLock<Vec<u16>> = OnceLock::new();
    PCWSTR(NAME.get_or_init(|| HOST_CLASS.encode_utf16().chain(std::iter::once(0)).collect()).as_ptr())
}

fn entry_class() -> PCWSTR {
    static NAME: OnceLock<Vec<u16>> = OnceLock::new();
    PCWSTR(NAME.get_or_init(|| ENTRY_CLASS.encode_utf16().chain(std::iter::once(0)).collect()).as_ptr())
}

fn colorref(rgb: [u8; 3]) -> COLORREF {
    COLORREF((rgb[0] as u32) | ((rgb[1] as u32) << 8) | ((rgb[2] as u32) << 16))
}

/// 底色向白色混合（选中 / 悬停 / 滚动条高亮色）
fn lighten(base: [u8; 3], t: f32) -> [u8; 3] {
    let t = t.clamp(0.0, 1.0);
    let f = |c: u8| -> u8 { (c as f32 + (255.0 - c as f32) * t).round().clamp(0.0, 255.0) as u8 };
    [f(base[0]), f(base[1]), f(base[2])]
}

/// 背景缓存键：尺寸 + 围栏外观 + 壁纸代次，任一变化都要重算背景
#[derive(Clone, PartialEq)]
struct BgKey {
    w: i32,
    h: i32,
    vis_h: i32,
    row0: i32,
    screen_y: i32,
    edge: bool,
    color: usize,
    custom: Option<[u8; 3]>,
    hue: u32,
    sat: u32,
    bri: u32,
    opacity: u32,
    mica: bool,
    tint: [u8; 3],
    wall_gen: u64,
}

/// 单个围栏对应的门户运行时状态
struct Portal {
    hwnd: isize,
    path: String,
    entries: Vec<PortalEntry>,
    readable: bool,
    /// 上次读到的目录 mtime（毫秒）；None 表示目录不存在 / 刚失效
    stamp: Option<u64>,
    /// 是否已经读过一次（首次必须真读）
    read_once: bool,
    last_poll: u64,
    shown: bool,
    rect: (i32, i32, i32, i32),
    scroll: i32,
    selected: Option<usize>,
    hover: Option<usize>,
    tracking: bool,
    bg: Option<(BgKey, Vec<u32>)>,
}

#[derive(Default)]
struct Mgr {
    portals: HashMap<u32, Portal>,
}

fn mgr() -> &'static Mutex<Mgr> {
    static M: OnceLock<Mutex<Mgr>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(Mgr::default()))
}

fn lock_mgr() -> std::sync::MutexGuard<'static, Mgr> {
    mgr().lock().unwrap_or_else(|e| e.into_inner())
}

/// 全局图标句柄缓存（key 见 `icon_cache_key`）
#[derive(Default)]
struct IconCache {
    map: HashMap<String, isize>,
    order: VecDeque<String>,
}

fn icons() -> &'static Mutex<IconCache> {
    static I: OnceLock<Mutex<IconCache>> = OnceLock::new();
    I.get_or_init(|| Mutex::new(IconCache::default()))
}

fn lock_icons() -> std::sync::MutexGuard<'static, IconCache> {
    icons().lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------- 对外 API

/// 确保门户宿主窗口与定时器已启动（幂等；只在主线程调用）。`platform::run()` 启动时调用一次，
/// `sync_portals` / `bind_dialog` 也会兜底调用。
pub(crate) fn ensure_started() {
    if HOST_HWND.load(Ordering::Relaxed) != 0 {
        return;
    }
    unsafe {
        let Ok(hm) = GetModuleHandleW(None) else { return };
        let hinst = HINSTANCE(hm.0);
        let hwc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(host_proc),
            hInstance: hinst,
            lpszClassName: host_class(),
            ..Default::default()
        };
        let _ = RegisterClassExW(&hwc);
        let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        let ewc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(entry_proc),
            hInstance: hinst,
            hCursor: cursor,
            lpszClassName: entry_class(),
            ..Default::default()
        };
        let _ = RegisterClassExW(&ewc);
        match CreateWindowExW(
            WS_EX_TOOLWINDOW,
            host_class(),
            w!("CorralPortalHost"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst),
            None,
        ) {
            Ok(h) => {
                HOST_HWND.store(h.0 as isize, Ordering::Relaxed);
                TIMER_MS.store(0, Ordering::Relaxed);
                arm_timer(TICK_IDLE_MS);
            }
            Err(e) => log_warn!("创建 Folder Portal 宿主窗口失败: {e}"),
        }
    }
}

fn arm_timer(ms: u32) {
    let h = HOST_HWND.load(Ordering::Relaxed);
    if h == 0 || TIMER_MS.load(Ordering::Relaxed) == ms {
        return;
    }
    unsafe {
        if SetTimer(Some(hwnd_from(h)), TIMER_PORTAL, ms, None) != 0 {
            TIMER_MS.store(ms, Ordering::Relaxed);
        }
    }
}

/// 立刻同步一次门户窗口（围栏几何 / 绑定变化后可调用；幂等、轻量）
pub(crate) fn sync_portals() {
    ensure_started();
    unsafe { sync_once() };
}

/// 读取围栏绑定文件夹的路径（主线菜单据此决定显示「绑定文件夹…」还是「解除 Folder Portal」）
#[allow(dead_code)]
pub(crate) fn portal_path(fence_id: u32) -> Option<String> {
    let c = app::try_app()?;
    let a = c.try_borrow().ok()?;
    a.fence(fence_id).and_then(|f| f.portal_path.clone())
}

/// 该围栏是否已绑定 Folder Portal
#[allow(dead_code)]
pub(crate) fn has_portal(fence_id: u32) -> bool {
    portal_path(fence_id).is_some()
}

/// 弹出「选择文件夹」对话框，把选中的文件夹绑定为该围栏的 Folder Portal：
/// 写 `portal_path`、清空原有桌面图标归属（让图标回到桌面空闲网格）、保存并同步。
/// 返回是否成功绑定。
#[allow(dead_code)]
pub(crate) fn bind_dialog(fence_id: u32) -> bool {
    let prev = portal_path(fence_id);
    if app::try_app()
        .and_then(|c| c.try_borrow().ok())
        .and_then(|a| a.fence(fence_id).map(|_| ()))
        .is_none()
    {
        return false;
    }
    let Some(path) = (unsafe { pick_folder(prev.as_deref()) }) else {
        return false;
    };
    {
        let Some(c) = app::try_app() else { return false };
        let Ok(mut a) = c.try_borrow_mut() else { return false };
        let Some(f) = a.fence_mut(fence_id) else { return false };
        f.portal_path = Some(path);
        // 绑定门户后释放原来的桌面图标归属：桌面图标回到空闲网格，门户显示的是文件夹真实内容
        f.icons.clear();
        a.save();
    }
    unsafe {
        crate::platform::sync_and_redraw(false, None);
        crate::platform::refresh_by_id(fence_id);
    }
    sync_portals();
    force_refresh(fence_id);
    true
}

/// 解除围栏的 Folder Portal（清空 `portal_path`、销毁门户窗口、保存）
#[allow(dead_code)]
pub(crate) fn unbind(fence_id: u32) {
    let changed = {
        let Some(c) = app::try_app() else { return };
        let Ok(mut a) = c.try_borrow_mut() else { return };
        let changed = match a.fence_mut(fence_id) {
            Some(f) => f.portal_path.take().is_some(),
            None => false,
        };
        if changed {
            a.save();
        }
        changed
    };
    sync_portals();
    if changed {
        unsafe {
            crate::platform::sync_and_redraw(false, None);
            crate::platform::refresh_by_id(fence_id);
        }
    }
}

/// 围栏标题菜单里的 Folder Portal 子菜单入口（绑定后可用）：在光标处弹出
/// 「打开文件夹 / 在资源管理器中打开 / 刷新 / 解除 Folder Portal」
#[allow(dead_code)]
pub(crate) fn portal_context_menu(fence_id: u32) {
    if portal_path(fence_id).is_none() {
        return;
    }
    let owner = {
        let c = match app::try_app() {
            Some(c) => c,
            None => return,
        };
        let a = match c.try_borrow() {
            Ok(a) => a,
            Err(_) => return,
        };
        a.hwnds.get(&fence_id).map(|v| hwnd_from(*v))
    };
    let owner = owner.unwrap_or_else(|| unsafe { GetForegroundWindow() });
    unsafe { show_portal_menu(owner, fence_id, false, false) };
}

// ---------------------------------------------------------------- 同步（宿主定时器 / 显式调用）

struct Snap {
    id: u32,
    path: String,
    rect: Option<(i32, i32, i32, i32)>,
}

/// 桌面 shell 顶层窗口（Wallpaper / DefView 所在宿主）：门户紧贴在它正上方
fn desktop_anchor() -> Option<HWND> {
    let c = app::try_app()?;
    let a = c.try_borrow().ok()?;
    let dv = a.desk.as_ref()?.defview;
    if dv.0.is_null() {
        return None;
    }
    let root = unsafe { GetAncestor(dv, GA_ROOT) };
    if root.0.is_null() { None } else { Some(root) }
}

fn fix_region(hwnd: HWND, w: i32, h: i32) {
    unsafe {
        let r = ((RADIUS * 2.0).round() as i32).max(2);
        let rgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, r, r);
        if !rgn.0.is_null() {
            let _ = SetWindowRgn(hwnd, Some(rgn), true);
        }
    }
}

/// 维持门户紧贴在桌面 shell 顶层窗口正上方（低于任何普通应用窗口）
unsafe fn keep_above_anchor(hwnd: HWND, anchor: HWND) {
    unsafe {
        let topmost = |h: HWND| -> bool {
            ((GetWindowLongPtrW(h, GWL_EXSTYLE) as usize) & (WS_EX_TOPMOST.0 as usize)) != 0
        };
        let below = GetWindow(hwnd, GW_HWNDNEXT).ok();
        if below == Some(anchor) && topmost(hwnd) == topmost(anchor) {
            return;
        }
        let _ = SetWindowPos(
            hwnd,
            Some(anchor),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
    }
}

unsafe fn sync_once() {
    unsafe {
        let mut snaps: Vec<Snap> = Vec::new();
        let mut dragging = false;
        let mut any_fence_portal = false;
        // App 正被可变借用（跨进程同步 / 长操作中）时读不到状态：这一拍直接跳过，
        // 绝不能把「读不到」当成「所有围栏都解绑了」去销毁门户窗口
        let mut state_ok = false;
        if let Some(c) = app::try_app() {
            if let Ok(a) = c.try_borrow() {
                state_ok = true;
                dragging = a.drag.is_some();
                let active_page = a.cfg.active_page;
                for f in &a.cfg.fences {
                    let Some(path) = f
                        .portal_path
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    any_fence_portal = true;
                    // 只在当前桌面页、非速隐隐藏、非非激活标签成员时显示（与围栏面板可见性一致）
                    let rect = if f.page != active_page
                        || a.fence_quick_hidden(f)
                        || a.fence_tab_hidden(f)
                    {
                        None
                    } else {
                        let anim = a.rollup_anims.get(&f.id);
                        let vis_h = match anim {
                            Some(an) => an.current_h(),
                            None => if f.collapsed { TITLE_H } else { f.h },
                        };
                        // 卷帘动画期间直接隐藏（收起后由下一拍按最终几何恢复），避免内容区半路露出
                        if anim.is_some() { None } else { content_rect(f, vis_h) }
                    };
                    snaps.push(Snap { id: f.id, path: path.to_string(), rect });
                }
            }
        }
        if !state_ok {
            return;
        }
        let anchor = desktop_anchor().filter(|h| IsWindow(Some(*h)).as_bool());
        let now = GetTickCount64();
        let mut has_portals = false;
        {
            let mut g = lock_mgr();
            if !any_fence_portal && g.portals.is_empty() {
                drop(g);
                arm_timer(TICK_IDLE_MS);
                return;
            }
            // 1. 移除已删除 / 已解绑 / 路径变更的门户窗口
            let stale: Vec<u32> = g
                .portals
                .iter()
                .filter_map(|(id, p)| match snaps.iter().find(|s| s.id == *id) {
                    Some(s) if s.path == p.path => None,
                    _ => Some(*id),
                })
                .collect();
            for id in stale {
                if let Some(p) = g.portals.remove(&id) {
                    let h = hwnd_from(p.hwnd);
                    if IsWindow(Some(h)).as_bool() {
                        let _ = DestroyWindow(h);
                    }
                }
            }
            // 2. 新建 / 定位 / 显示隐藏
            for s in &snaps {
                if !g.portals.contains_key(&s.id) {
                    let Ok(hm) = GetModuleHandleW(None) else { continue };
                    let hinst = HINSTANCE(hm.0);
                    let title = to_wide(&format!("Corral Portal - {}", s.path));
                    match CreateWindowExW(
                        WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                        entry_class(),
                        PCWSTR(title.as_ptr()),
                        WS_POPUP,
                        0,
                        0,
                        10,
                        10,
                        None,
                        None,
                        Some(hinst),
                        None,
                    ) {
                        Ok(hwnd) => {
                            g.portals.insert(
                                s.id,
                                Portal {
                                    hwnd: hwnd.0 as isize,
                                    path: s.path.clone(),
                                    entries: Vec::new(),
                                    readable: true,
                                    stamp: None,
                                    read_once: false,
                                    last_poll: 0,
                                    shown: false,
                                    rect: (0, 0, 0, 0),
                                    scroll: 0,
                                    selected: None,
                                    hover: None,
                                    tracking: false,
                                    bg: None,
                                },
                            );
                        }
                        Err(e) => {
                            log_warn!("创建 Folder Portal 窗口失败: {e}");
                            continue;
                        }
                    }
                }
                let Some(p) = g.portals.get_mut(&s.id) else { continue };
                let hwnd = hwnd_from(p.hwnd);
                if !IsWindow(Some(hwnd)).as_bool() {
                    continue;
                }
                match s.rect {
                    None => {
                        if p.shown {
                            let _ = ShowWindow(hwnd, SW_HIDE);
                            p.shown = false;
                        }
                    }
                    Some((x, y, w, h)) => {
                        has_portals = true;
                        if p.rect != (x, y, w, h) {
                            let size_changed = p.rect.2 != w || p.rect.3 != h;
                            match anchor {
                                Some(a) if IsWindow(Some(a)).as_bool() => {
                                    let _ = SetWindowPos(
                                        hwnd,
                                        Some(a),
                                        x,
                                        y,
                                        w,
                                        h,
                                        SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                                    );
                                }
                                _ => {
                                    let _ = SetWindowPos(
                                        hwnd,
                                        None,
                                        x,
                                        y,
                                        w,
                                        h,
                                        SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER,
                                    );
                                }
                            }
                            p.rect = (x, y, w, h);
                            if size_changed {
                                fix_region(hwnd, w, h);
                                p.bg = None;
                                let _ = InvalidateRect(Some(hwnd), None, false);
                            }
                        } else if let Some(a) = anchor {
                            keep_above_anchor(hwnd, a);
                        }
                        if !p.shown {
                            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                            p.shown = true;
                            if let Some(a) = anchor {
                                keep_above_anchor(hwnd, a);
                            }
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        } else if IsIconic(hwnd).as_bool() {
                            // Win+D / 显示桌面 把顶层门户最小化：不激活地恢复，紧贴桌面重新出现
                            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                        // 3. 目录轮询（mtime / 首次读取）
                        if !p.read_once || now.saturating_sub(p.last_poll) >= DIR_POLL_MS {
                            p.last_poll = now;
                            poll_dir(p);
                        }
                    }
                }
            }
            has_portals = has_portals || !g.portals.is_empty();
        }
        arm_timer(if !has_portals {
            TICK_IDLE_MS
        } else if dragging {
            TICK_DRAG_MS
        } else {
            TICK_ACTIVE_MS
        });
    }
}

fn dir_stamp(path: &str) -> Option<u64> {
    let md = std::fs::metadata(path).ok()?;
    if !md.is_dir() {
        return None;
    }
    let t = md.modified().ok()?;
    t.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_millis() as u64)
}

/// 读取目录条目（跳过隐藏 / 系统文件，与资源管理器默认视图一致），按文件夹优先 + 名称排序
fn read_entries(path: &str) -> (Vec<PortalEntry>, bool) {
    let Ok(rd) = std::fs::read_dir(path) else {
        return (Vec::new(), false);
    };
    let mut out = Vec::new();
    for ent in rd.flatten() {
        let Ok(md) = ent.metadata() else { continue };
        let attrs = md.file_attributes();
        if attrs & (FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0) != 0 {
            continue;
        }
        let name = ent.file_name().to_string_lossy().into_owned();
        if name.is_empty() {
            continue;
        }
        out.push(PortalEntry { name, is_dir: md.is_dir() });
    }
    sort_entries(&mut out);
    (out, true)
}

fn poll_dir(p: &mut Portal) {
    let stamp = dir_stamp(&p.path);
    if p.read_once && stamp == p.stamp {
        return;
    }
    let (entries, readable) = read_entries(&p.path);
    p.stamp = stamp;
    p.read_once = true;
    let changed = readable != p.readable || entries != p.entries;
    if changed {
        p.entries = entries;
        p.readable = readable;
        if let Some(sel) = p.selected {
            if sel >= p.entries.len() {
                p.selected = None;
            }
        }
        if let Some(h) = p.hover {
            if h >= p.entries.len() {
                p.hover = None;
            }
        }
        invalidate_portal(p);
    }
}

fn invalidate_portal(p: &Portal) {
    let h = hwnd_from(p.hwnd);
    if unsafe { IsWindow(Some(h)).as_bool() } {
        unsafe {
            let _ = InvalidateRect(Some(h), None, false);
        }
    }
}

fn force_refresh(fid: u32) {
    let mut g = lock_mgr();
    if let Some(p) = g.portals.get_mut(&fid) {
        p.read_once = false;
        p.stamp = None;
        p.last_poll = 0;
        poll_dir(p);
    }
}

// ---------------------------------------------------------------- 宿主窗口过程

unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_TIMER if wparam.0 == TIMER_PORTAL => {
                sync_once();
                return LRESULT(0);
            }
            WM_DESTROY => {
                HOST_HWND.store(0, Ordering::Relaxed);
                TIMER_MS.store(0, Ordering::Relaxed);
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

// ---------------------------------------------------------------- 图标

unsafe fn load_icon_handle(key: &str, full_path: &str, is_dir: bool) -> isize {
    unsafe {
        let wide = to_wide(full_path);
        let pc = PCWSTR(wide.as_ptr());
        let mut sfi = SHFILEINFOW::default();
        let sys_only = is_dir || key.starts_with("p:");
        if is_dir {
            if SHGetFileInfoW(
                pc,
                FILE_ATTRIBUTE_DIRECTORY,
                Some(&mut sfi),
                size_of::<SHFILEINFOW>() as u32,
                SHGFI_SYSICONINDEX,
            ) != 0
            {
                if let Ok(list) = SHGetImageList::<IImageList>(SHIL_EXTRALARGE as i32) {
                    if let Ok(hicon) = list.GetIcon(sfi.iIcon, ILD_TRANSPARENT.0 as u32) {
                        if !hicon.0.is_null() {
                            return hicon.0 as isize;
                        }
                    }
                }
            }
        } else {
            let mut flags = SHGFI_SYSICONINDEX;
            if !sys_only {
                flags |= SHGFI_USEFILEATTRIBUTES;
            }
            if SHGetFileInfoW(
                pc,
                FILE_ATTRIBUTE_NORMAL,
                Some(&mut sfi),
                size_of::<SHFILEINFOW>() as u32,
                flags,
            ) != 0
            {
                if let Ok(list) = SHGetImageList::<IImageList>(SHIL_EXTRALARGE as i32) {
                    if let Ok(hicon) = list.GetIcon(sfi.iIcon, ILD_TRANSPARENT.0 as u32) {
                        if !hicon.0.is_null() {
                            return hicon.0 as isize;
                        }
                    }
                }
            }
        }
        // 回退：直接取图标句柄（32px 系统大图标）
        let mut sfi2 = SHFILEINFOW::default();
        let attrs = if is_dir { FILE_ATTRIBUTE_DIRECTORY } else { FILE_ATTRIBUTE_NORMAL };
        let mut flags2 = SHGFI_ICON | SHGFI_LARGEICON;
        if !sys_only {
            flags2 |= SHGFI_USEFILEATTRIBUTES;
        }
        if SHGetFileInfoW(pc, attrs, Some(&mut sfi2), size_of::<SHFILEINFOW>() as u32, flags2) != 0 {
            return sfi2.hIcon.0 as isize;
        }
        0
    }
}

fn get_icon(key: &str, full_path: &str, is_dir: bool) -> isize {
    {
        let g = lock_icons();
        if let Some(&v) = g.map.get(key) {
            return v;
        }
    }
    let hicon = unsafe { load_icon_handle(key, full_path, is_dir) };
    if hicon == 0 {
        return 0;
    }
    let mut g = lock_icons();
    if let Some(&old) = g.map.get(key) {
        // 并发（理论上只有主线程）已经插入：丢掉新取到的
        unsafe {
            let _ = DestroyIcon(HICON(hicon as *mut c_void));
        }
        return old;
    }
    while g.order.len() >= MAX_ICON_CACHE {
        let Some(k) = g.order.pop_front() else { break };
        if let Some(old) = g.map.remove(&k) {
            unsafe {
                let _ = DestroyIcon(HICON(old as *mut c_void));
            }
        }
    }
    g.map.insert(key.to_string(), hicon);
    g.order.push_back(key.to_string());
    hicon
}

// ---------------------------------------------------------------- 字体

fn label_font(px: i32) -> HFONT {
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
    let face = to_wide("Microsoft YaHei");
    let hf = unsafe {
        CreateFontW(
            -px.max(8),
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
        )
    };
    g.0 = px;
    g.1 = hf.0 as isize;
    hf
}

// ---------------------------------------------------------------- 绘制

unsafe fn draw_text_centered(hdc: HDC, text: &str, rc: RECT, flags: u32) {
    unsafe {
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        if wide.is_empty() {
            return;
        }
        let mut rc = rc;
        DrawTextW(hdc, &mut wide, &mut rc, DRAW_TEXT_FORMAT(flags));
    }
}

fn fill_rect_solid(hdc: HDC, rc: &RECT, rgb: [u8; 3]) {
    if rc.right <= rc.left || rc.bottom <= rc.top {
        return;
    }
    unsafe {
        let br = CreateSolidBrush(colorref(rgb));
        if !br.0.is_null() {
            let _ = FillRect(hdc, rc, br);
            let _ = DeleteObject(HGDIOBJ(br.0));
        }
    }
}

/// 用与围栏面板完全相同的算法合成内容区背景（模糊壁纸 + 半透明圆角面板主体）
fn build_backdrop(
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

unsafe fn draw_content(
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
        if let Some(sel) = p.selected {
            if sel < p.entries.len() {
                let (cx, cy) = layout.cell_xy(sel as i32, p.scroll);
                let rc = RECT {
                    left: (cx + 3).max(0),
                    top: (cy + 2).max(0),
                    right: (cx + layout.cell_w - 3).min(w),
                    bottom: (cy + layout.cell_h - 2).min(h),
                };
                fill_rect_solid(mem, &rc, lighten(base, 0.20));
            }
        }
        if let Some(hv) = p.hover {
            if Some(hv) != p.selected && hv < p.entries.len() {
                let (cx, cy) = layout.cell_xy(hv as i32, p.scroll);
                let rc = RECT {
                    left: (cx + 3).max(0),
                    top: (cy + 2).max(0),
                    right: (cx + layout.cell_w - 3).min(w),
                    bottom: (cy + layout.cell_h - 2).min(h),
                };
                fill_rect_solid(mem, &rc, lighten(base, 0.08));
            }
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

unsafe fn paint_portal(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        paint_client(hwnd, hdc);
        let _ = EndPaint(hwnd, &mut ps);
    }
}

unsafe fn paint_client(hwnd: HWND, hdc: HDC) {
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
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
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

// ---------------------------------------------------------------- 交互

fn client_size(hwnd: HWND) -> (i32, i32) {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    (rc.right - rc.left, rc.bottom - rc.top)
}

fn cell_sizes() -> (i32, i32) {
    app::try_app()
        .and_then(|c| c.try_borrow().ok())
        .map(|a| (a.fence_cell_w.max(64), a.fence_cell_h.max(64)))
        .unwrap_or((91, 91))
}

fn fence_of_hwnd(hwnd: HWND) -> Option<u32> {
    let g = lock_mgr();
    g.portals.iter().find(|(_, p)| p.hwnd == hwnd.0 as isize).map(|(id, _)| *id)
}

fn lparam_xy(lparam: LPARAM) -> (i32, i32) {
    let v = lparam.0;
    let x = (v & 0xFFFF) as u16 as i16 as i32;
    let y = ((v >> 16) & 0xFFFF) as u16 as i16 as i32;
    (x, y)
}

fn open_path(target: &Path, workdir: &str) {
    unsafe {
        let file = to_wide(&target.to_string_lossy());
        let dir = to_wide(workdir);
        let r = ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(file.as_ptr()),
            None,
            PCWSTR(dir.as_ptr()),
            SW_SHOWNORMAL,
        );
        if (r.0 as usize) <= 32 {
            log_warn!("打开失败: {}", target.display());
        }
    }
}

fn open_entry(fid: u32, idx: usize) {
    let info = {
        let g = lock_mgr();
        g.portals.get(&fid).and_then(|p| {
            p.entries.get(idx).map(|e| (p.path.clone(), e.name.clone()))
        })
    };
    if let Some((dir, name)) = info {
        let target = Path::new(&dir).join(&name);
        open_path(&target, &dir);
    }
}

fn open_selected(fid: u32) {
    let info = {
        let g = lock_mgr();
        g.portals.get(&fid).and_then(|p| {
            p.selected
                .and_then(|i| p.entries.get(i).map(|e| (p.path.clone(), e.name.clone())))
        })
    };
    if let Some((dir, name)) = info {
        let target = Path::new(&dir).join(&name);
        open_path(&target, &dir);
    }
}

fn on_lbutton(hwnd: HWND, lparam: LPARAM, dbl: bool) {
        let Some(fid) = fence_of_hwnd(hwnd) else { return };
        let (w, h) = client_size(hwnd);
        let (cw, ch) = cell_sizes();
        let layout = grid_layout(w, h, cw, ch);
        let (x, y) = lparam_xy(lparam);
        let mut open_idx = None;
        {
            let mut g = lock_mgr();
            let Some(p) = g.portals.get_mut(&fid) else { return };
            let idx = hit_item(&layout, p.entries.len(), p.scroll, x, y);
            if dbl {
                if let Some(i) = idx {
                    open_idx = Some(i);
                    if p.selected != Some(i) {
                        p.selected = Some(i);
                        invalidate_portal(p);
                    }
                }
            } else if p.selected != idx || p.hover != idx {
                p.selected = idx;
                p.hover = idx;
                invalidate_portal(p);
            }
        }
        if let Some(i) = open_idx {
            open_entry(fid, i);
        }

}

unsafe fn on_mousemove(hwnd: HWND, lparam: LPARAM) {
    unsafe {
        let Some(fid) = fence_of_hwnd(hwnd) else { return };
        let (w, h) = client_size(hwnd);
        let (cw, ch) = cell_sizes();
        let layout = grid_layout(w, h, cw, ch);
        let (x, y) = lparam_xy(lparam);
        let mut g = lock_mgr();
        let Some(p) = g.portals.get_mut(&fid) else { return };
        if !p.tracking {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            if TrackMouseEvent(&mut tme).is_ok() {
                p.tracking = true;
            }
        }
        let hv = hit_item(&layout, p.entries.len(), p.scroll, x, y);
        if p.hover != hv {
            p.hover = hv;
            invalidate_portal(p);
        }
    }
}

fn on_mouseleave(hwnd: HWND) {
        let Some(fid) = fence_of_hwnd(hwnd) else { return };
        let mut g = lock_mgr();
        let Some(p) = g.portals.get_mut(&fid) else { return };
        p.tracking = false;
        if p.hover.take().is_some() {
            invalidate_portal(p);
        }

}

fn on_wheel(hwnd: HWND, wparam: WPARAM) {
        let Some(fid) = fence_of_hwnd(hwnd) else { return };
        let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
        if delta == 0 {
            return;
        }
        let (w, h) = client_size(hwnd);
        let (cw, ch) = cell_sizes();
        let layout = grid_layout(w, h, cw, ch);
        let mut g = lock_mgr();
        let Some(p) = g.portals.get_mut(&fid) else { return };
        let total = layout.total_rows(p.entries.len());
        let ns = scroll_for_wheel(p.scroll, delta, total, layout.vis_rows);
        if ns != p.scroll {
            p.scroll = ns;
            p.hover = None;
            invalidate_portal(p);
        }

}

unsafe fn on_rbutton(hwnd: HWND, lparam: LPARAM) {
    unsafe {
        let Some(fid) = fence_of_hwnd(hwnd) else { return };
        let (w, h) = client_size(hwnd);
        let (cw, ch) = cell_sizes();
        let layout = grid_layout(w, h, cw, ch);
        let (x, y) = lparam_xy(lparam);
        let has_sel = {
            let mut g = lock_mgr();
            let Some(p) = g.portals.get_mut(&fid) else { return };
            let idx = hit_item(&layout, p.entries.len(), p.scroll, x, y);
            if let Some(i) = idx {
                p.selected = Some(i);
                p.hover = Some(i);
                invalidate_portal(p);
            }
            p.selected.map(|i| i < p.entries.len()).unwrap_or(false)
        };
        show_portal_menu(hwnd, fid, true, has_sel);
    }
}

fn on_key(hwnd: HWND, vk: u32) {
        let Some(fid) = fence_of_hwnd(hwnd) else { return };
        let (w, h) = client_size(hwnd);
        let (cw, ch) = cell_sizes();
        let layout = grid_layout(w, h, cw, ch);
        let mut open_idx = None;
        let mut refresh = false;
        {
            let mut g = lock_mgr();
            let Some(p) = g.portals.get_mut(&fid) else { return };
            let n = p.entries.len();
            if n == 0 {
                return;
            }
            let cur = p.selected.unwrap_or(0) as i32;
            let total = layout.total_rows(n);
            let next = if vk == VK_RETURN.0 as u32 {
                open_idx = p.selected.filter(|i| *i < n);
                cur
            } else if vk == VK_F5.0 as u32 {
                refresh = true;
                cur
            } else if vk == VK_LEFT.0 as u32 {
                (cur - 1).max(0)
            } else if vk == VK_RIGHT.0 as u32 {
                (cur + 1).min(n as i32 - 1)
            } else if vk == VK_UP.0 as u32 {
                (cur - layout.cols).max(0)
            } else if vk == VK_DOWN.0 as u32 {
                (cur + layout.cols).min(n as i32 - 1)
            } else if vk == VK_HOME.0 as u32 {
                0
            } else if vk == VK_END.0 as u32 {
                n as i32 - 1
            } else {
                cur
            };
            if p.selected != Some(next as usize) {
                p.selected = Some(next as usize);
                let row = next / layout.cols.max(1);
                if row < p.scroll {
                    p.scroll = row;
                } else if row >= p.scroll + layout.vis_rows {
                    p.scroll = row - layout.vis_rows + 1;
                }
                p.scroll = clamp_scroll_row(p.scroll, total, layout.vis_rows);
                invalidate_portal(p);
            }
        }
        if refresh {
            force_refresh(fid);
        }
        if let Some(i) = open_idx {
            open_entry(fid, i);
        }

}

unsafe fn restore_portal_z(owner: HWND) {
    unsafe {
        if !IsWindow(Some(owner)).as_bool() || fence_of_hwnd(owner).is_none() {
            return;
        }
        if let Some(anchor) = desktop_anchor() {
            if IsWindow(Some(anchor)).as_bool() {
                let _ = SetWindowPos(
                    owner,
                    Some(anchor),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                );
            }
        }
    }
}

/// 弹出 Folder Portal 菜单。`with_open_entry` = true 用于门户内右键（「打开」针对选中条目），
/// false 用于围栏标题菜单（「打开文件夹」针对绑定文件夹本身）。owner 需是顶层/可作菜单宿主的窗口。
unsafe fn show_portal_menu(owner: HWND, fid: u32, with_open_entry: bool, has_sel: bool) {
    unsafe {
        let Some(path) = portal_path(fid) else { return };
        let Ok(menu) = CreatePopupMenu() else { return };
        if with_open_entry {
            let flags = if has_sel { MF_STRING } else { MF_STRING | MF_GRAYED };
            let _ = AppendMenuW(menu, flags, CMD_OPEN_ENTRY, w!("打开"));
            let _ = SetMenuDefaultItem(menu, CMD_OPEN_ENTRY as u32, 0);
        }
        let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN_FOLDER, w!("打开文件夹"));
        if !with_open_entry {
            let _ = SetMenuDefaultItem(menu, CMD_OPEN_FOLDER as u32, 0);
        }
        let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN_EXPLORER, w!("在资源管理器中打开"));
        let _ = AppendMenuW(menu, MF_STRING, CMD_REFRESH, w!("刷新"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, CMD_UNBIND, w!("解除 Folder Portal"));

        let portal_owner = fence_of_hwnd(owner).is_some();
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        if !owner.0.is_null() {
            let _ = SetForegroundWindow(owner);
        }
        if let Some(c) = app::try_app() {
            if let Ok(mut a) = c.try_borrow_mut() {
                a.menu_open = true;
            }
        }
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, None, owner, None).0
            as usize;
        if let Some(c) = app::try_app() {
            if let Ok(mut a) = c.try_borrow_mut() {
                a.menu_open = false;
            }
        }
        if !owner.0.is_null() {
            let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
        }
        let _ = DestroyMenu(menu);
        // SetForegroundWindow 可能把门户提到普通窗口之上：还原「紧贴桌面上方」
        if portal_owner {
            restore_portal_z(owner);
        }
        match cmd {
            CMD_OPEN_ENTRY => open_selected(fid),
            CMD_OPEN_FOLDER | CMD_OPEN_EXPLORER => open_path(Path::new(&path), &path),
            CMD_REFRESH => force_refresh(fid),
            CMD_UNBIND => unbind(fid),
            _ => {}
        }
    }
}

/// 「选择文件夹」对话框（IFileDialog，现代样式）：返回所选文件夹路径，取消或失败返回 None
unsafe fn pick_folder(initial: Option<&str>) -> Option<String> {
    unsafe {
        let dialog: IFileDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        if let Ok(opts) = dialog.GetOptions() {
            let _ = dialog.SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST);
        }
        let _ = dialog.SetTitle(w!("选择要绑定为 Folder Portal 的文件夹"));
        let _ = dialog.SetOkButtonLabel(w!("绑定此文件夹"));
        if let Some(dir) = initial {
            let wide = to_wide(dir);
            if let Ok(item) =
                SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wide.as_ptr()), None)
            {
                let _ = dialog.SetFolder(&item);
            }
        }
        if dialog.Show(None).is_err() {
            return None; // 用户取消
        }
        let item = dialog.GetResult().ok()?;
        let pw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = pw.to_string().ok()?;
        CoTaskMemFree(Some(pw.0 as *const c_void));
        let s = s.trim().to_string();
        if s.is_empty() || !Path::new(&s).is_dir() {
            return None;
        }
        Some(s)
    }
}

// ---------------------------------------------------------------- 门户窗口过程

unsafe extern "system" fn entry_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            // 点击不激活窗口：既不把门户抬到普通窗口上面，也不抢桌面 / 别的软件的焦点
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                paint_portal(hwnd);
                return LRESULT(0);
            }
            WM_LBUTTONDOWN => {
                on_lbutton(hwnd, lparam, false);
                return LRESULT(0);
            }
            WM_LBUTTONDBLCLK => {
                on_lbutton(hwnd, lparam, true);
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                on_mousemove(hwnd, lparam);
                return LRESULT(0);
            }
            WM_MOUSELEAVE => {
                on_mouseleave(hwnd);
                return LRESULT(0);
            }
            WM_MOUSEWHEEL => {
                on_wheel(hwnd, wparam);
                return LRESULT(0);
            }
            WM_RBUTTONUP => {
                on_rbutton(hwnd, lparam);
                return LRESULT(0);
            }
            WM_KEYDOWN => {
                on_key(hwnd, wparam.0 as u32);
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

// ---------------------------------------------------------------- 单元测试（纯逻辑，不创建窗口）

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TitlebarPos;

    fn fence(y: i32, title_pos: TitlebarPos) -> FenceConfig {
        FenceConfig { x: 100, y, w: 340, h: 260, title_pos, ..Default::default() }
    }

    #[test]
    fn content_rect_follows_titlebar_side_and_visibility() {
        // 非贴顶围栏默认标题栏在顶部：内容区从 y + TITLE_H 开始
        let f = fence(120, TitlebarPos::Top);
        assert_eq!(content_rect(&f, 260), Some((100, 120 + TITLE_H, 340, 260 - TITLE_H)));
        // 标题栏强制在底部：内容区从 y 开始
        let f = fence(120, TitlebarPos::Bottom);
        assert_eq!(content_rect(&f, 260), Some((100, 120, 340, 260 - TITLE_H)));
        // 折叠（可见高度只剩标题栏）→ 隐藏门户
        assert_eq!(content_rect(&f, TITLE_H), None);
        // 卷帘动画中途高度不够 → 隐藏；够最低高度 → 返回对应高度
        assert_eq!(content_rect(&f, TITLE_H + MIN_CONTENT_H - 1), None);
        assert_eq!(content_rect(&f, TITLE_H + MIN_CONTENT_H), Some((100, 120, 340, MIN_CONTENT_H)));
        let f = fence(0, TitlebarPos::Top);
        assert_eq!(content_rect(&f, 200), Some((100, TITLE_H, 340, 200 - TITLE_H)));
    }

    #[test]
    fn grid_layout_and_hit_test_are_consistent() {
        let l = grid_layout(340, 224, 91, 91);
        // (340 - 16) / 91 = 3 列；(224 - 12) / 91 = 2 行
        assert_eq!(l.cols, 3);
        assert_eq!(l.vis_rows, 2);
        assert_eq!(l.total_rows(7), 3);
        assert_eq!(l.total_rows(0), 0);
        assert_eq!(l.max_scroll(7), 1);
        assert_eq!(l.max_scroll(6), 0);
        let (x0, y0) = l.cell_xy(0, 0);
        let (x1, y1) = l.cell_xy(1, 0);
        assert_eq!(y0, y1);
        assert_eq!(x1 - x0, l.cell_w);
        let (x4, y4) = l.cell_xy(4, 0);
        assert_eq!(x4, x1);
        assert_eq!(y4 - y0, l.cell_h);
        // 命中：每个格子的中心都命回同一个下标
        for i in 0..6 {
            let (cx, cy) = l.cell_xy(i, 0);
            assert_eq!(
                hit_item(&l, 6, 0, cx + l.cell_w / 2, cy + l.cell_h / 2),
                Some(i as usize)
            );
        }
        // 滚动一行后，第 0 行滚出可见区，命中第 3 条出现在第 0 行位置
        let (cx3, cy3) = l.cell_xy(3, 1);
        assert_eq!(hit_item(&l, 7, 1, cx3 + 5, cy3 + 5), Some(3));
        assert_eq!(hit_item(&l, 7, 1, cx3 + 5, l.top - 5), None);
        // 空白 / 越界不命中
        assert_eq!(hit_item(&l, 6, 0, 2, 2), None);
        assert_eq!(hit_item(&l, 6, 0, 339, 223), None);
        assert_eq!(hit_item(&l, 0, 0, 60, 60), None);
        // 超大网格自动夹到 48px 图标 / 合适字号
        let big = grid_layout(1200, 900, 160, 160);
        assert_eq!(big.icon, 48);
        assert!(big.font_px >= 20);
    }

    #[test]
    fn scroll_row_is_clamped_and_wheel_scrolls_rows() {
        assert_eq!(clamp_scroll_row(-3, 5, 2), 0);
        assert_eq!(clamp_scroll_row(9, 5, 2), 3);
        assert_eq!(clamp_scroll_row(1, 1, 2), 0);
        // 向下滚（delta < 0）加行，向上滚减行
        assert_eq!(scroll_for_wheel(0, -120, 10, 3), 1);
        assert_eq!(scroll_for_wheel(1, 120, 10, 3), 0);
        assert_eq!(scroll_for_wheel(0, 120, 10, 3), 0);
        assert_eq!(scroll_for_wheel(2, -120, 10, 3), 3);
        assert_eq!(scroll_for_wheel(5, -240, 10, 3), 7);
        assert_eq!(scroll_for_wheel(5, -120, 4, 3), 1);
        assert_eq!(scroll_for_wheel(0, 0, 10, 3), 0);
    }

    #[test]
    fn entries_sort_folders_first_case_insensitive() {
        let mut v = vec![
            PortalEntry { name: "zeta.txt".into(), is_dir: false },
            PortalEntry { name: "Beta".into(), is_dir: true },
            PortalEntry { name: "alpha".into(), is_dir: true },
            PortalEntry { name: "Alpha.txt".into(), is_dir: false },
        ];
        sort_entries(&mut v);
        let names: Vec<&str> = v.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["alpha", "Beta", "Alpha.txt", "zeta.txt"]);
        // 同名大小写不同时按原样稳定排序
        let mut v2 = vec![
            PortalEntry { name: "b".into(), is_dir: false },
            PortalEntry { name: "B".into(), is_dir: false },
            PortalEntry { name: "a".into(), is_dir: false },
        ];
        sort_entries(&mut v2);
        assert_eq!(v2[0].name, "a");
        assert_eq!(v2[2].name, "b");
    }

    #[test]
    fn wrap_label_breaks_lines_and_ellipsizes() {
        // 纯 ASCII：每行 6 单位
        let lines = wrap_label("abcdefgh", 6, 2);
        assert_eq!(lines, vec!["abcdef".to_string(), "gh".to_string()]);
        // 放不下：末行截断并加省略号（预算 6 单位，省略号占 2）
        let lines = wrap_label("abcdefghijklm", 6, 2);
        assert_eq!(lines, vec!["abcdef".to_string(), "ghij…".to_string()]);
        // 中文按 2 单位：6 单位一行 3 个汉字
        let lines = wrap_label("一二三四五六七", 6, 2);
        assert_eq!(lines, vec!["一二三".to_string(), "四五…".to_string()]);
        // 单行放得下：不拆行、不加省略号
        assert_eq!(wrap_label("abc", 6, 2), vec!["abc".to_string()]);
        // 空白名
        assert!(wrap_label("   ", 6, 2).is_empty());
        // 只有 1 行预算
        let lines = wrap_label("abcdefgh", 6, 1);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].ends_with('…'));
    }

    #[test]
    fn icon_cache_keys_share_by_extension_but_not_executables() {
        assert_eq!(icon_cache_key("Docs", true, r"C:\x\Docs"), "dir");
        assert_eq!(icon_cache_key("a.TXT", false, r"C:\x\a.TXT"), "e:txt");
        assert_eq!(icon_cache_key("b.txt", false, r"C:\y\b.txt"), "e:txt");
        assert_eq!(icon_cache_key("readme", false, r"C:\x\readme"), "e:");
        assert_eq!(icon_cache_key("app.exe", false, r"C:\a\app.exe"), r"p:C:\a\app.exe");
        assert_ne!(
            icon_cache_key("app.exe", false, r"C:\a\app.exe"),
            icon_cache_key("app.exe", false, r"C:\b\app.exe")
        );
    }

    #[test]
    fn blend_over_solid_matches_premultiplied_formula() {
        // 50% 预乘白 + 不透明深色底 → 半透明白叠在底色上
        let data = vec![0x8080_8080u32];
        let out = blend_over_solid(&data, 1, 1, [100, 0, 200]);
        let r = (out[0] >> 16) & 0xFF;
        let g = (out[0] >> 8) & 0xFF;
        let b = out[0] & 0xFF;
        assert_eq!(r, 128 + (100 * 127 + 127) / 255);
        assert_eq!(g, 128);
        assert_eq!(b, 128 + (200 * 127 + 127) / 255);
        // 完全透明像素露出底色；不透明像素原样保留
        let out = blend_over_solid(&[0x0000_0000, 0xFF11_2233], 2, 1, [1, 2, 3]);
        assert_eq!(out[0], 0xFF01_0203);
        assert_eq!(out[1], 0xFF11_2233);
    }
}
