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

use crate::platform::*;
use crate::app::appearance;
use crate::app::{clamp_scroll_row, scroll_for_wheel};
use crate::config::FenceConfig;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, DrawTextW, SetBkMode, DIB_RGB_COLORS, SRCCOPY,
    DRAW_TEXT_FORMAT, DT_CENTER, DT_END_ELLIPSIS, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, TRANSPARENT,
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

// ---------------------------------------------------------------- 子模块
mod input;
mod model;
mod render;
use input::*;
pub(crate) use model::*;
use render::*;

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


// ---------------------------------------------------------------- 运行时状态

static HOST_HWND: AtomicIsize = AtomicIsize::new(0);
static TIMER_MS: AtomicU32 = AtomicU32::new(0);

fn host_class() -> PCWSTR {
    PCWSTR(static_wide(HOST_CLASS).as_ptr())
}

fn entry_class() -> PCWSTR {
    PCWSTR(static_wide(ENTRY_CLASS).as_ptr())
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

