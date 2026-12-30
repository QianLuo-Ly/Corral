//! Win32 平台层：分层窗口、鼠标钩子、消息循环、弹出菜单。
//!
//! 对外门面：暴露 `set_dpi_awareness` / `screen_size` / `work_area` / `monitors` /
//! `virtual_screen` / `run`。
//! 内部按职能拆分为子模块，共享常量与状态集中在 mod.rs，子模块用 `use super::*` 访问。
//!
//! - `monitors` 多显示器枚举、缓存与纯几何判定
//! - `render`  围栏渲染与几何、Z 序自愈
//! - `rename`  深色命名框 / 规则编辑框
//! - `draft`   右键拖框创建与选区预览
//! - `highlight` 图标拖动落点高亮卡片（透明点击穿透浮窗）
//! - `rollup`  贴顶围栏悬停展开/折叠动画
//! - `hooks`   全局鼠标/键盘钩子与命中分发
//! - `menu`    右键菜单与命令执行
//! - `tray`    托盘 / 自启 / 退出
//! - `window`  围栏窗口过程与主消息循环

use crate::app::{self, DragKind, HitKind, EDGE_B, EDGE_L, EDGE_R, EDGE_T};
use crate::config::{FenceConfig, PALETTE, RADIUS, SHADOW_PAD, TITLE_H};
use crate::paint;
use anyhow::{Result, anyhow};
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, BeginPaint,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateCompatibleDC, CreateDIBSection, CreateFontW,
    CreateRoundRectRgn, CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_GUI_FONT, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, EndPaint, FillRect, GetDC, GetStockObject, GetTextMetricsW, HBRUSH, HDC, HFONT,
    HGDIOBJ, InvalidateRect, OUT_DEFAULT_PRECIS, PAINTSTRUCT, ReleaseDC, SelectObject, SetBkColor,
    SetTextColor, SetWindowRgn, SRCCOPY, StretchDIBits, TEXTMETRICW, UpdateWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, ReleaseCapture, SetCapture, SetFocus,
    VK_CONTROL, VK_ESCAPE, VK_F2, VK_LBUTTON, VK_MENU, VK_RBUTTON, VK_RETURN, VK_SHIFT, mouse_event,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};


// ---- 跨职能共享接口（显式 re-export，避免兄弟模块互相私用） ----
pub(crate) use overlay::draft::{
    build_draft_snap, flush_selection_preview, hide_selection_overlay, post_refresh_for_drag,
    preview_count, select_proc, snapped_draft,
};
pub(crate) use overlay::rename::{rename_host_class, rename_host_proc, show_rename};
pub(crate) use render::{
    apply_fence_scroll, apply_quick_hide_display, bump_wall_epoch, clear_icon_clipping,
    create_fence_window, ensure_mounted_zorder, forget_fence, finish_fence_drag, refresh_by_id,
    republish_panels, reset_caches as reset_render_caches, show_panels, sync_and_redraw,
    take_pending_refreshes, toggle_icons, update_icon_clipping,
};
pub(crate) use rollup::{
    apply_rollup_hover, set_edge_cursor, set_move_cursor, tick_rollup_anims, update_rollup, ROLLUP_PIN,
};
pub(crate) use reflow::{kill_reflow_timer, tick_reflow_anims};
pub(crate) use shell::hooks::{keyboard_hook, mouse_hook};
pub(crate) use overlay::highlight::{
    apply_drop_highlight, hide_drop_highlight, update_drop_highlight,
};
pub(crate) use overlay::quickhide::{close_quick_hide_hint, show_quick_hide_hint};
pub(crate) use shell::tray::{
    autostart_enabled, create_tray_window, exit_app, reattach_desktop, retry_desktop_view,
    selection_class, set_autostart,
};
pub(crate) use shell::menu::{
    activate_menu_host, exec_cmd, finish_pending_fence, restore_menu_host, show_create_menu,
    show_menu,
};
pub(crate) use shell::pages::switch_active_page;
pub(crate) use shell::tabs::{post_tab_switch, switch_tab};
/// Folder Portals 对外接口（菜单 / 其他模块接线用）
pub(crate) use overlay::portal::{
    bind_dialog, has_portal, portal_context_menu, sync_portals, unbind,
};
pub(crate) use settings::{
    close_settings_window, open_settings, request_open_settings, set_open_settings_on_start,
    take_open_settings_on_start,
};
pub use shell::monitors::{MonitorInfo, capture_screen_env, is_monitor_top, monitors, virtual_screen};
pub use crate::monitors::{monitor_at, monitor_for_rect};

/// 平台注入给 App 的动画定时器回调：App 需要逐帧推进换行 / 拖放补间时调用（见 `App::on_need_anim_timer`）
pub(crate) fn request_anim_timer() {
    unsafe { reflow::ensure_reflow_timer() }
}

/// 启动主消息循环：先确保 Folder Portal 宿主窗口与定时器就绪（幂等，无门户时只是空闲巡检）
pub fn run() -> Result<()> {
    overlay::portal::ensure_started();
    shell::window::run()
}

// ---- 职能子模块 ----
mod desk_io;
mod gdi;
mod overlay;
mod render;
mod reflow;
mod rollup;
mod settings;
mod shell;
mod state;

pub(crate) use desk_io::{
    apply_moves_async, clear_pin_group_settled, desk_io_active, desk_io_poll_tick,
    desk_io_owned_check, desk_io_request_press_snapshot, desk_io_request_sync, handle_desk_io,
    press_snapshot_pending,
    reset_desk_io,
};

// 子模块路径别名：外部仍按 `platform::portal` / `platform::quickhide` / `platform::peek` / `platform::rename` 访问
pub(crate) use overlay::{peek, quickhide, rename};

// 共享状态（消息 id / 定时器 / 输入快照结构）统一从 state 导出给各子模块
pub(crate) use state::*;
// GDI 公共工具（颜色 / DIB / 分层贴图 / 字体 / 画刷 / DPI 缩放）统一从 gdi 导出给各子模块
pub(crate) use gdi::*;
/// 转成以 0 结尾的 UTF-16：直接复用与 Dock 共用的协议层实现
pub(crate) use corral_dock_protocol::wide as to_wide;
pub(crate) use shell::mouse::{
    DRAG_THRESHOLD, apply_drag_step, handle_window_mouse, mouse_down_on_fence, mouse_up_title_click,
    title_mark_moved,
};

/// 静态字符串（类名 / 窗口名等）转常驻 UTF-16，同一字符串只分配一次（进程生命周期内有效）
pub(crate) fn static_wide(s: &'static str) -> &'static [u16] {
    static CACHE: Mutex<Vec<(&'static str, &'static [u16])>> = Mutex::new(Vec::new());
    let mut c = match CACHE.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    if let Some((_, w)) = c.iter().find(|(k, _)| *k == s) {
        return w;
    }
    let w: &'static [u16] = Box::leak(corral_dock_protocol::wide(s).into_boxed_slice());
    c.push((s, w));
    w
}

fn class_name() -> PCWSTR {
    PCWSTR(static_wide(CLASS_NAME).as_ptr())
}

fn hwnd_from(v: isize) -> HWND {
    HWND(v as *mut c_void)
}

pub fn set_dpi_awareness() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

pub fn screen_size() -> (i32, i32) {
    unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) }
}

/// 主屏可用工作区（扣除任务栏等）：(left, top, right, bottom)。
/// 围栏边界钳制必须用它而不是整屏尺寸，否则拖到底部会被任务栏盖掉一截。
pub fn work_area() -> (i32, i32, i32, i32) {
    let (sw, sh) = screen_size();
    unsafe {
        let mut r = RECT::default();
        let ok = SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut r as *mut RECT as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok();
        if ok && r.right > r.left && r.bottom > r.top {
            (r.left, r.top, r.right, r.bottom)
        } else {
            (0, 0, sw, sh)
        }
    }
}

/// 显示器拓扑 / 分辨率 / 工作区变化后的统一处理（WM_DISPLAYCHANGE 与主循环低频检查共用）：
/// 只有实时枚举结果与缓存不同才继续；刷新 App.monitors 并把各围栏重新钳制到所在屏工作区，
/// 再按需重建壁纸并刷新受影响围栏。返回是否真的发生了变化（幂等）。
pub(crate) fn handle_display_change() -> bool {
    let Some(fresh) = shell::monitors::refresh_monitors_if_changed() else {
        return false;
    };
    let changed_ids = match app::try_app().and_then(|c| c.try_borrow_mut().ok()) {
        Some(mut a) => {
            let env = crate::monitors::ScreenEnv { screen: screen_size(), work_area: work_area(), monitors: fresh };
            a.on_monitors_changed(env)
        }
        None => return false,
    };
    unsafe {
        for id in changed_ids {
            refresh_by_id(id);
        }
        update_icon_clipping();
        crate::dock::flush();
    }
    true
}

/// 检查壁纸是否变化（文件 / 修改时间 / 铺放参数 / 虚拟屏范围），有变化则重建并重绘全部围栏。
/// 6s 周期检查与 WM_DISPLAYCHANGE 共用；只在真的换了壁纸时重绘，平时只是几次轻量查询。
pub(crate) fn refresh_wallpaper_if_changed() -> bool {
    let changed = match app::try_app().and_then(|c| c.try_borrow_mut().ok()) {
        Some(mut a) => match a.wallpaper.as_mut() {
            Some(w) => w.refresh_if_changed(),
            None => false,
        },
        None => false,
    };
    if !changed {
        return false;
    }
    bump_wall_epoch();
    let ids: Vec<u32> = app::try_app()
        .and_then(|c| c.try_borrow().ok())
        .map(|a| a.cfg.fences.iter().map(|f| f.id).collect())
        .unwrap_or_default();
    unsafe {
        for id in ids {
            refresh_by_id(id);
        }
    }
    true
}

/// Alt / Shift：临时关闭围栏移动/缩放吸附，做像素级精确摆放；
/// 设置里关闭「摆放吸附」时等同于一直按住 Alt
pub(crate) fn snap_disabled() -> bool {
    let snap_enabled = app::try_app()
        .and_then(|c| c.try_borrow().ok())
        .map(|a| a.cfg.settings.snap_enabled)
        .unwrap_or(true);
    if !snap_enabled {
        return true;
    }
    unsafe {
        let menu = (GetAsyncKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
        let shift = (GetAsyncKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
        menu || shift
    }
}

/// 15ms 光标维持定时器是否在跑（仅在鼠标悬停缩放边时需要；空闲不唤醒）
static CURSOR_TIMER_ON: AtomicBool = AtomicBool::new(false);
/// 卷帘动画帧定时器是否在跑（仅动画期间运行；空闲不唤醒）
static ROLLUP_TIMER_ON: AtomicBool = AtomicBool::new(false);
/// 当前安装的低层鼠标钩子句柄（看门狗重装与管理）
static MOUSE_HOOK: AtomicIsize = AtomicIsize::new(0);
/// 低层键盘钩子句柄（右键拖框期间截获 ESC；退出时摘掉）
static KB_HOOK: AtomicIsize = AtomicIsize::new(0);
/// 线程级定时器 id（SetTimer(NULL, …) 的返回值，消息循环按它分派）：桌面同步 / 看门狗 / 延迟接入
static SYNC_TIMER_ID: AtomicUsize = AtomicUsize::new(0);
static WATCHDOG_TIMER_ID: AtomicUsize = AtomicUsize::new(0);
static ATTACH_TIMER_ID: AtomicUsize = AtomicUsize::new(0);
/// 右键桌面菜单出现后的排序警戒窗口：右键「排序方式」后短时高频预检，
/// 把 Explorer 原生排序造成的中间乱排从最长 1.5s 压到约 120ms，平时仍保持低频不耗 CPU。
const SORT_WATCH_MS: u64 = 8000;
const SORT_FAST_INTERVAL_MS: u32 = 120;
const SORT_IDLE_INTERVAL_MS: u32 = 1500;
static SORT_WATCH_AT: AtomicU64 = AtomicU64::new(0);
static SYNC_INTERVAL_MS: AtomicU32 = AtomicU32::new(SORT_IDLE_INTERVAL_MS);

/// 右键抬起时开启排序警戒窗口（低层钩子里只写一个时间戳，零开销）
pub(crate) fn begin_sort_watch() {
    unsafe {
        SORT_WATCH_AT.store(GetTickCount64(), Ordering::Relaxed);
        // 立刻把同步定时器切到 120ms 高频：不能等下一次（最长 1.5s 后的）定时器拍到了再切，
        // 否则右键菜单里点「排序方式 / 刷新」后 Explorer 已经重排完了，这边还要等一两秒才响应
        apply_sync_timer_interval();
    }
}

/// 已确认并处理完一次 Explorer 原生排序：把 8s 警戒收短到 1.2s，
/// 覆盖 Explorer 排序动画尾段（防止动画把刚归位的图标又拉走），随后恢复低频同步
pub(crate) fn settle_sort_watch() {
    unsafe {
        let now = GetTickCount64();
        let start = SORT_WATCH_AT.load(Ordering::Relaxed);
        if start != 0 {
            let tail = 1200u64;
            let elapsed = now.saturating_sub(start);
            if elapsed + tail < SORT_WATCH_MS {
                SORT_WATCH_AT.store(now - (SORT_WATCH_MS - tail), Ordering::Relaxed);
            }
        }
    }
}

/// 桌面图标增删后的短高频同步窗口：覆盖「删除/新建后两拍确认 + 重排」，
/// 过期自动回落 1500ms 低频，不增加常驻 CPU 开销。
const DESK_CHANGE_WATCH_MS: u64 = 900;
/// 图标拖放松手后的快速观察窗（毫秒）：拖入回收站的删除由 Explorer 异步完成（可能 1s 以上），
/// 松手即切到 60ms 预检节拍并持续数秒，即使 DLL 的桌面增删通知漏发 / 被落位复核窗口挡住，
/// 定时预检也能按图标数变化立刻触发同步重排，不必掉回 1500ms 兜底轮询。
/// 必须比 `app::sync` 的 `RECYCLE_HOLD_MS`（4000ms）长：删除被取消 / 失败时，等待名单到期
/// 要在观察窗内被预检发现并完成收尾，否则会掉回 1500ms 节拍白等一两秒才归位。
const DROP_WATCH_MS: u64 = 4500;
/// 增删事件窗口内的同步节拍：两拍确认 + 补位起身要快，过期回落 120ms
const DESK_CHANGE_FAST_INTERVAL_MS: u32 = 60;
static DESK_CHANGE_WATCH_AT: AtomicU64 = AtomicU64::new(0);
static DROP_WATCH_UNTIL: AtomicU64 = AtomicU64::new(0);
/// 下一次轻量预检无条件升级为全量读取：桌面事件不改变图标数量时（如重命名结束）用，
/// 数量没变但名字变了，只有读回图标列表才能按新名字重排
static DESK_FULL_ONCE: AtomicBool = AtomicBool::new(false);

pub(crate) fn request_desk_full_once() {
    DESK_FULL_ONCE.store(true, Ordering::Release);
}

pub(crate) fn take_desk_full_once() -> bool {
    DESK_FULL_ONCE.swap(false, Ordering::AcqRel)
}

pub(crate) fn on_desk_changed() {
    hold_desk_change_watch();
    // 改名结束这类不改变图标数量的桌面事件也要立刻读回新名单
    request_desk_full_once();
    if desktop_drag_pending() {
        return;
    }
    let busy = app::app()
        .try_borrow()
        .map(|a| {
            a.drag.is_some()
                || a.sliding()
                || !a.reflows.is_empty()
                || !a.rollup_anims.is_empty()
                || !a.avoid.is_empty()
        })
        .unwrap_or(false);
    if busy {
        return;
    }
    if crate::platform::desk_io_active() {
        // 跨进程预检在后台线程执行，主线程不阻塞，也不受「鼠标 250ms 内活跃跳过」限制
        crate::platform::desk_io_poll_tick();
    } else if !mouse_recently_active(250) {
        // 后台线程不可用：退回主线程同步预检。桌面事件可能不改变图标数量（改名结束），
        // poll_sync_needed 看不出来，必须消费一次性全量标记；App 正被借用时不消费标记。
        let need = match app::try_app().and_then(|c| c.try_borrow_mut().ok()) {
            Some(mut a) => {
                let force = take_desk_full_once();
                let need = force || a.poll_sync_needed();
                if need {
                    a.detect_external_sort = true;
                    a.animate_rearrange = any_desk_watch_active();
                }
                need
            }
            None => false,
        };
        if need {
            unsafe { sync_and_redraw(false, None) };
            let handled = {
                let mut a = app::app().borrow_mut();
                a.animate_rearrange = false;
                a.detect_external_sort = false;
                let h = a.external_sort_handled;
                a.external_sort_handled = false;
                h
            };
            if handled {
                settle_sort_watch();
            }
        }
    }
}

/// 内联重命名（新建文件夹 / F2）还在进行：续期增删快速同步窗口。
/// 编辑期间维持 60ms 预检节拍，用户按回车 / 点空白结束编辑后下一拍就能发现变化并开始重排，
/// 不会因为编辑超过 900ms 窗口过期而回落到 1500ms 兜底轮询。
pub(crate) fn hold_desk_change_watch() {
    DESK_CHANGE_WATCH_AT.store(unsafe { GetTickCount64() }, Ordering::Relaxed);
    unsafe { apply_sync_timer_interval() };
}

/// 桌面增删事件触发的快速窗口（不含回收站拖放的观察窗）
pub(crate) fn desk_change_watch_active() -> bool {
    let now = unsafe { GetTickCount64() };
    let at = DESK_CHANGE_WATCH_AT.load(Ordering::Relaxed);
    at != 0 && now.saturating_sub(at) < DESK_CHANGE_WATCH_MS
}

/// 回收站拖放的快速观察窗是否仍有效（与桌面增删窗口分开：拖放后不应让其他
/// 排序 / 同步逻辑误以为自己处在「桌面增删事件」窗口里）
pub(crate) fn drop_watch_active() -> bool {
    let now = unsafe { GetTickCount64() };
    now < DROP_WATCH_UNTIL.load(Ordering::Relaxed)
}

/// 任意桌面变化快速观察窗（增删事件 / 回收站拖放）：决定快速预检节拍与补位动画
pub(crate) fn any_desk_watch_active() -> bool {
    desk_change_watch_active() || drop_watch_active()
}

/// 图标拖放松手后开启快速观察窗：短时维持 60ms 预检节拍，覆盖 Explorer 异步删除 / 移动收尾。
pub(crate) fn begin_drop_watch() {
    let until = unsafe { GetTickCount64() } + DROP_WATCH_MS;
    DROP_WATCH_UNTIL.fetch_max(until, Ordering::Relaxed);
    unsafe { apply_sync_timer_interval() };
}

/// 回收站图标已从桌面消失（或等待期结束被放回普通流程）：立刻结束拖放快速观察窗，
/// 不让剩余时间继续以 60ms 节拍空转预检。返回是否真的结束了观察窗。
pub(crate) fn clear_drop_watch() {
    if DROP_WATCH_UNTIL.swap(0, Ordering::Relaxed) != 0 {
        unsafe { apply_sync_timer_interval() };
    }
}

pub(crate) fn sort_watch_active() -> bool {
    let at = SORT_WATCH_AT.load(Ordering::Relaxed);
    (at != 0 && unsafe { GetTickCount64() }.saturating_sub(at) < SORT_WATCH_MS)
        || desk_change_watch_active()
}

/// 最近 `ms` 毫秒内是否收到过真实鼠标事件（低层钩子心跳）。
/// 主线程同时承载低层鼠标钩子和同步定时器：定时器里的跨进程查询一旦卡住主线程，
/// 全系统鼠标输入都会跟着排队（点击/双击变迟钝），所以用户正在动鼠标时先跳过轮询同步。
pub(crate) fn mouse_recently_active(ms: u64) -> bool {
    let last = HOOK_LAST_EVENT.load(Ordering::Relaxed);
    last != 0 && unsafe { GetTickCount64() }.saturating_sub(last) < ms
}

/// 按桌面增删 / 排序警戒状态幂等切换同步定时器间隔（60ms / 120ms / 1500ms）
pub(crate) unsafe fn apply_sync_timer_interval() {
    unsafe {
        // 增删事件后需要两拍确认缺失图标（防止残缺读清归属），60ms 让确认 + 补位补间
        // 在约 0.3s 内一气呵成；窗口过期自动回落 120ms / 1500ms，不增加常驻开销。
        let ms = if any_desk_watch_active() {
            DESK_CHANGE_FAST_INTERVAL_MS
        } else if sort_watch_active() {
            SORT_FAST_INTERVAL_MS
        } else {
            SORT_IDLE_INTERVAL_MS
        };
        if SYNC_INTERVAL_MS.load(Ordering::Relaxed) == ms {
            return;
        }
        let id = SYNC_TIMER_ID.swap(0, Ordering::AcqRel);
        if id != 0 {
            let _ = KillTimer(None, id);
        }
        let new_id = SetTimer(None, TIMER_SYNC, ms, None);
        SYNC_TIMER_ID.store(new_id, Ordering::Relaxed);
        SYNC_INTERVAL_MS.store(ms, Ordering::Relaxed);
    }
}
/// 看门狗上一次看到的光标位置与变化时刻
static WATCHDOG_STATE: Mutex<(i32, i32, u64)> = Mutex::new((i32::MIN, i32::MIN, 0));

/// 安装桌面接管所需的低层钩子与线程定时器（幂等）。
/// 启动时已连上桌面、以及纯窗口模式下延迟接入桌面（开机自启早于 explorer / 登出重登）都走这里。
pub(crate) unsafe fn install_desk_runtime() {
    unsafe {
        // 低层鼠标钩子：围栏在桌面图标之下，空白区域的点击/拖动/右键由这里截获
        if MOUSE_HOOK.load(Ordering::Acquire) == 0 {
            match SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), None, 0) {
                Ok(h) => {
                    MOUSE_HOOK.store(h.0 as isize, Ordering::Release);
                    HOOK_LAST_EVENT.store(GetTickCount64(), Ordering::Relaxed);
                }
                Err(e) => log_error!("安装鼠标钩子失败: {e}"),
            }
        }
        // 低层键盘钩子：仅在右键拖框期间截获 ESC 取消
        if KB_HOOK.load(Ordering::Acquire) == 0 {
            match SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), None, 0) {
                Ok(h) => KB_HOOK.store(h.0 as isize, Ordering::Release),
                Err(e) => log_error!("安装键盘钩子失败: {e}"),
            }
        }
        // 线程定时器（hwnd = NULL）由系统分配实际 ID，未必等于传入的 nIDEvent，记录返回值供消息循环匹配
        if SYNC_TIMER_ID.load(Ordering::Relaxed) == 0 {
            let id = SetTimer(None, TIMER_SYNC, SORT_IDLE_INTERVAL_MS, None);
            if id != 0 {
                SYNC_TIMER_ID.store(id, Ordering::Relaxed);
            }
        }
        // 看门狗每 200ms 检查一次钩子是否被系统摘掉 / 清理残留按下态
        if WATCHDOG_TIMER_ID.load(Ordering::Relaxed) == 0 {
            let id = SetTimer(None, TIMER_WATCHDOG, 200, None);
            if id != 0 {
                WATCHDOG_TIMER_ID.store(id, Ordering::Relaxed);
            }
        }
    }
}

/// 桌面尚未就绪（纯窗口模式启动）时启动 1s 一拍的延迟接入重试定时器（幂等）
pub(crate) unsafe fn start_attach_timer() {
    unsafe {
        if ATTACH_TIMER_ID.load(Ordering::Relaxed) == 0 {
            let id = SetTimer(None, TIMER_ATTACH, 1000, None);
            if id != 0 {
                ATTACH_TIMER_ID.store(id, Ordering::Relaxed);
            }
        }
    }
}

/// 桌面已延迟接入：停掉重试定时器
pub(crate) unsafe fn stop_attach_timer() {
    unsafe {
        let id = ATTACH_TIMER_ID.swap(0, Ordering::AcqRel);
        if id != 0 {
            let _ = KillTimer(None, id);
        }
    }
}

/// 退出时摘掉全部低层钩子与线程定时器
pub(crate) unsafe fn uninstall_desk_runtime() {
    unsafe {
        for slot in [&SYNC_TIMER_ID, &WATCHDOG_TIMER_ID, &ATTACH_TIMER_ID] {
            let id = slot.swap(0, Ordering::AcqRel);
            if id != 0 {
                let _ = KillTimer(None, id);
            }
        }
        let hook = MOUSE_HOOK.swap(0, Ordering::AcqRel);
        if hook != 0 {
            let _ = UnhookWindowsHookEx(HHOOK(hook as *mut c_void));
        }
        let kb = KB_HOOK.swap(0, Ordering::AcqRel);
        if kb != 0 {
            let _ = UnhookWindowsHookEx(HHOOK(kb as *mut c_void));
        }
        DROP_WATCH_UNTIL.store(0, Ordering::Relaxed);
    }
}

/// 托盘窗口级按需定时器统一启停：`on` 为对应定时器的启停标志，重复调用幂等
pub(crate) unsafe fn ensure_tray_timer(on: &AtomicBool, id: usize, ms: u32) {
    if on.load(Ordering::Relaxed) {
        return;
    }
    let tray = TRAY_HWND.load(Ordering::Relaxed);
    if tray == 0 {
        return;
    }
    unsafe {
        if SetTimer(Some(hwnd_from(tray)), id, ms, None) != 0 {
            on.store(true, Ordering::Relaxed);
        }
    }
}

pub(crate) unsafe fn kill_tray_timer(on: &AtomicBool, id: usize) {
    if !on.swap(false, Ordering::AcqRel) {
        return;
    }
    let tray = TRAY_HWND.load(Ordering::Relaxed);
    if tray != 0 {
        unsafe {
            let _ = KillTimer(Some(hwnd_from(tray)), id);
        }
    }
}

pub(crate) unsafe fn arm_cursor_timer() {
    unsafe { ensure_tray_timer(&CURSOR_TIMER_ON, TIMER_CURSOR, 15) };
}

pub(crate) unsafe fn kill_cursor_timer() {
    unsafe { kill_tray_timer(&CURSOR_TIMER_ON, TIMER_CURSOR) };
}

/// 托盘窗口定时器：维持缩放边光标；状态清空后自动停表
pub(crate) unsafe fn tick_hover_cursor() {
    let c = HOVER_CURSOR.load(Ordering::Relaxed);
    if c == 0 {
        unsafe { kill_cursor_timer() };
        return;
    }
    let mut cp = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut cp);
        // 只有光标确实在桌面上才抢光标；一旦划到别的软件窗口立刻放手
        if over_desktop_context((cp.x, cp.y)) {
            SetCursor(Some(HCURSOR(c as *mut c_void)));
        }
    }
}

pub(crate) unsafe fn ensure_rollup_timer() {
    unsafe { ensure_tray_timer(&ROLLUP_TIMER_ON, TIMER_ROLLUP, 16) };
}

pub(crate) unsafe fn kill_rollup_timer() {
    unsafe { kill_tray_timer(&ROLLUP_TIMER_ON, TIMER_ROLLUP) };
}

/// 看门狗：清理钩子漏掉的残留按下态；光标在动但钩子 700ms 无事件 → 系统摘钩，立刻重装
pub(crate) unsafe fn tick_hover_watchdog() {
    unsafe {
        let now = GetTickCount64();
        // 左键其实已经松开了、但 DRAG_ICON 还留着（松手事件被别的钩子吞掉 / 钩子当时刚好被摘）。
        // 注意：围栏拖动/右键交互的按下被我们的钩子吞掉了，系统异步键状态不会更新为按下，
        // 按住期间 GetAsyncKeyState 一直是 0，必须结合 SWALLOWED 标志判断，否则拖动 200ms 就被腰斩。
        let btn_down = (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0
            || LBTN_SWALLOWED.load(Ordering::Relaxed);
        if !btn_down {
            // 真实左键已抬起：任何残留的拖放落点高亮立即收掉（松手事件丢失 / 钩子被摘时的自愈）
            hide_drop_highlight();
            let mut stale = false;
            if let Ok(mut d) = DRAG_ICON.lock() {
                if let Some(p) = d.as_ref()
                    && now.saturating_sub(p.tick) > 300 {
                        stale = true;
                    }
                if stale {
                    *d = None;
                }
            }
            if stale
                && let Ok(mut g) = PRESS_SNAPSHOT.lock() {
                    *g = None;
                }
            // 更严重的中断：松手事件整个丢失时 a.drag / TITLE_CLICK 会永久卡住（之后不再响应卷折、
            // 桌面点击也会被当成拖动中）。真实左键已抬起就收尾落盘，恢复正常交互。
            if !DEBUG_NUDGE_ACTIVE.load(Ordering::Relaxed) {
                let stale_drag = app::try_app().and_then(|c| {
                    c.try_borrow_mut().ok().and_then(|mut a| a.drag.take().map(|d| d.fence_id))
                });
                if let Some(id) = stale_drag {
                    finish_fence_drag(id);
                }
                if let Ok(mut t) = TITLE_CLICK.lock() {
                    t.id = 0;
                    t.moved = false;
                }
            }
        }
        // 右键同理会丢抬起事件：清掉悬着的「等抬起弹菜单 / 右键拖框」状态，别让光标永远被当成框选中
        let rbtn_down = (GetAsyncKeyState(VK_RBUTTON.0 as i32) as u16 & 0x8000) != 0
            || RBTN_SWALLOWED.load(Ordering::Relaxed);
        if !rbtn_down {
            let _ = PENDING_MENU.swap(0, Ordering::Relaxed);
            let was_desk = PENDING_DESKTOP.swap(false, Ordering::Relaxed);
            let was_drag = match RIGHT_DRAG.lock() {
                Ok(mut rd) => {
                    let w = rd.down || rd.creating;
                    rd.down = false;
                    rd.creating = false;
                    w
                }
                Err(_) => false,
            };
            if was_desk || was_drag {
                if let Ok(mut g) = PENDING_RECT.lock() {
                    *g = None;
                }
                if let Ok(mut g) = DRAFT_SNAP.lock() {
                    *g = None;
                }
                hide_selection_overlay();
            }
        }
        let mut cp = POINT::default();
        let _ = GetCursorPos(&mut cp);
        let cursor_moved_at = match WATCHDOG_STATE.lock() {
            Ok(mut st) => {
                if (cp.x, cp.y) != (st.0, st.1) {
                    st.0 = cp.x;
                    st.1 = cp.y;
                    st.2 = now;
                }
                st.2
            }
            Err(_) => now,
        };
        // 光标在动、鼠标钩子却 700ms 没收到任何事件 → 系统已把低层钩子静默摘掉
        // （LowLevelHooksTimeout）。立刻重装，保证之后的拖放/交互不变成「没反应」。
        // 200ms 一拍，用 500ms 的变化窗口保证至少有两拍能观察到移动。
        if now.saturating_sub(cursor_moved_at) < 500
            && now.saturating_sub(HOOK_LAST_EVENT.load(Ordering::Relaxed)) > 700
        {
            let old = MOUSE_HOOK.swap(0, Ordering::AcqRel);
            if old != 0 {
                let _ = UnhookWindowsHookEx(HHOOK(old as *mut c_void));
            }
            match SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), None, 0) {
                Ok(h) => {
                    MOUSE_HOOK.store(h.0 as isize, Ordering::Release);
                    HOOK_LAST_EVENT.store(now, Ordering::Relaxed);
                    // 钩子被系统摘掉期间可能已经松手：清零被吞标志，让下一拍看门狗按真实键状态清理残留
                    LBTN_SWALLOWED.store(false, Ordering::Relaxed);
                    RBTN_SWALLOWED.store(false, Ordering::Relaxed);
                }
                Err(e) => log_error!("重装鼠标钩子失败: {e}"),
            }
        }
    }
}

pub(crate) fn post_to_fence(id: u32, msg: u32) {
    // 低层钩子回调里也可能走到这里：用 try_borrow，绝不能因为别处正持有可变借用而 panic
    let h = app::try_app()
        .and_then(|c| c.try_borrow().ok())
        .and_then(|a| a.hwnds.get(&id).copied());
    if let Some(v) = h {
        unsafe {
            let _ = PostMessageW(Some(hwnd_from(v)), msg, WPARAM(id as usize), LPARAM(0));
        }
    }
}

/// 给任意一个顶层窗口投递消息（桌面空白菜单 / 图标显隐这类不属于单个围栏的动作）。
/// 托盘窗口始终存在，优先投递给它（没有任何围栏时也能弹出桌面菜单）。
fn post_any(msg: u32) {
    let tray = TRAY_HWND.load(Ordering::Relaxed);
    let h = if tray != 0 {
        Some(tray)
    } else {
        app::try_app()
            .and_then(|c| c.try_borrow().ok())
            .and_then(|a| a.hwnds.values().next().copied())
    };
    if let Some(v) = h {
        unsafe {
            let _ = PostMessageW(Some(hwnd_from(v)), msg, WPARAM(0), LPARAM(0));
        }
    }
}

/// 窗口类名匹配（不分配 String：低层鼠标钩子每次移动都会调用，不能在里面做堆分配）
fn class_matches(h: HWND, names: &[&str]) -> bool {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(h, &mut buf) } as usize;
    if n == 0 || n > buf.len() {
        return false;
    }
    let got = &buf[..n];
    names.iter().any(|name| {
        let b = name.as_bytes();
        got.len() == b.len() && got.iter().zip(b).all(|(c, b)| *c == *b as u16)
    })
}

/// 光标下的顶层窗口是否属于桌面 / 本程序。
/// 低级鼠标钩子是全局的：会看到微信等所有软件的事件。如果别的窗口盖在围栏坐标上，
/// 必须一律放行，绝不能按“坐标落在围栏矩形里”就吞掉人家的点击——那会让微信切不了会话。
unsafe fn over_desktop_context(pt: (i32, i32)) -> bool {
    unsafe {
        let h = WindowFromPoint(POINT { x: pt.0, y: pt.1 });
        if h.0.is_null() {
            return false;
        }
        let root = GetAncestor(h, GA_ROOT);
        let top = if root.0.is_null() { h } else { root };
        class_matches(
            top,
            &[
                "Progman",
                "WorkerW",
                "SysListView32",
                "SHELLDLL_DefView",
                CLASS_NAME,
                SELECT_CLASS,
                RENAME_HOST_CLASS,
                QUICK_HIDE_HINT_CLASS,
                TRAY_CLASS,
            ],
        )
    }
}

/// 图标拖放链路是否正处于「按下未松手 / 松手后等待落位 / 落位复核」阶段。
/// 这期间 1500ms 轮询和卷帘动画收尾都不得强制把已归属图标搬回格子：
/// 否则用户刚拖出去的图标会被轮询抢在归属判定之前拽回围栏，表现为「拖出失败 / 又弹回去」。
pub(crate) fn desktop_drag_pending() -> bool {
    SETTLE_LEFT.load(Ordering::Relaxed) > 0
        || DRAG_ICON.lock().map(|d| d.is_some()).unwrap_or(false)
        || PENDING_DESKTOP_DROP.lock().map(|d| d.is_some()).unwrap_or(false)
        // 正在拖动/缩放围栏：轮询的 sync_icons 绝不能插手。此时真实图标还停在拖动起点，
        // 画面靠 pins 平移；轮询会把真实图标硬搬到半路，触发 Explorer 自己的移动补间，跟面板打架
        || app::app().try_borrow().map(|a| a.drag.is_some()).unwrap_or(false)
}

/// 光标下是否是桌面空白区域（不是围栏交互区、不是任何图标）：
/// 用于右键拖框新建围栏 / 双击隐藏图标。
/// 注意：这里可能被低层鼠标钩子直接调用，只能查内存缓存（`icon_screen`），
/// **绝不能跨进程 SendMessage 调 LVM_HITTEST**——Explorer 一忙钩子就超时被系统摘掉。
fn desktop_blank(pt: (i32, i32)) -> bool {
    let (desk_ok, quick_covering, hit) = {
        match app::app().try_borrow() {
            Ok(a) => (a.desk.is_some(), a.quick_hide_covering(), a.icon_hit_cached(pt.0, pt.1)),
            Err(_) => return false,
        }
    };
    if !desk_ok {
        return false;
    }
    let h = unsafe { WindowFromPoint(POINT { x: pt.0, y: pt.1 }) };
    if h.0.is_null() {
        return false;
    }
    if quick_covering {
        // 速隐遮盖（非 Peek 预览）时列表视图不可见，点到的是宿主/壁纸层
        return class_matches(h, &["Progman", "WorkerW"]);
    }
    // 不同 Windows 版本桌面上 WindowFromPoint 可能返回 ListView / DefView / Progman / WorkerW，
    // 只认 SysListView32 会在 Win11 提升桌面上把桌面右键漏给系统菜单
    if !class_matches(h, &["SysListView32", "SHELLDLL_DefView", "Progman", "WorkerW"]) {
        return false;
    }
    !hit
}

/// 弹 Explorer 原生桌面右键菜单（查看 / 排序方式 / 刷新 / 新建 / 显示设置…）：
/// 向桌面视图容器 `SHELLDLL_DefView` 投递 `WM_CONTEXTMENU`（lParam = 光标屏幕坐标）。
/// 只 `PostMessageW` 不等待：菜单在 Explorer 里是模态循环，`SendMessage` 会把本进程主线程
/// 卡到菜单关闭为止（菜单期间钩子 / 重绘全停）。
pub(crate) unsafe fn show_native_desktop_menu() {
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let defview = match app::app().try_borrow() {
            Ok(a) => a.desk.as_ref().map(|d| d.defview),
            Err(_) => None,
        };
        let Some(dv) = defview else { return };
        // 让桌面视图成为前台窗口：Explorer 弹新式菜单要以前台窗口身份才能正常激活、
        // 命令上下文（如「新建 → 文件夹」）才完整；失败（本进程非前台）也不影响继续投递。
        let _ = SetForegroundWindow(dv);
        let lp = LPARAM(((((pt.y as u32) & 0xFFFF) << 16) | ((pt.x as u32) & 0xFFFF)) as isize);
        let _ = PostMessageW(Some(dv), WM_CONTEXTMENU, WPARAM(dv.0 as usize), lp);
    }
}
