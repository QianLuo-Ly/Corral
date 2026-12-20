//! 多显示器枚举与缓存（Win32 侧）；不依赖 Win32 的纯几何判定见 `crate::monitors`。
//!
//! - Win32 侧：`EnumDisplayMonitors` + `GetMonitorInfoW` 取每块屏的真实矩形（含负坐标副屏）
//!   与工作区，`GetDpiForMonitor` 取 DPI（失败回退 96）；结果缓存在进程内快照里。
//! - 纯逻辑侧（`crate::monitors`）：点/矩形归属哪块屏、所在屏工作区、顶边吸附、虚拟屏并集，
//!   以及交给 `App` 的 `ScreenEnv` 快照——不依赖 Win32，可直接用假数据单测。
//! - 刷新时把各屏顶边 y 坐标写进 `config::set_edge_tops`，使 `FenceConfig::is_edge_top`
//!   对任意显示器顶边（例如左侧副屏 y=-1080 起）都成立，渲染/卷折/命中自动支持多屏。

use crate::platform::*;
use windows::core::BOOL;
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

// 纯几何部分在 crate::monitors；这里重新导出，保持 `platform::*` 对外的既有路径不变
pub use crate::monitors::{MonitorInfo, ScreenEnv, is_top_edge, virtual_screen_of};

/// `MONITORINFO::dwFlags` 里的主屏标志位
const MONITORINFOF_PRIMARY: u32 = 1;

// ---------------------------------------------------------------- Win32 枚举 + 缓存

unsafe extern "system" fn enum_proc(hmon: HMONITOR, _hdc: HDC, _clip: *mut RECT, lparam: LPARAM) -> BOOL {
    unsafe {
        let out = &mut *(lparam.0 as *mut Vec<MonitorInfo>);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut info).as_bool() {
            let (rl, rt, rr, rb) = (
                info.rcMonitor.left,
                info.rcMonitor.top,
                info.rcMonitor.right,
                info.rcMonitor.bottom,
            );
            if rr > rl && rb > rt {
                let (mut wl, mut wt, mut wr, mut wb) = (
                    info.rcWork.left,
                    info.rcWork.top,
                    info.rcWork.right,
                    info.rcWork.bottom,
                );
                if wr <= wl || wb <= wt {
                    (wl, wt, wr, wb) = (rl, rt, rr, rb);
                }
                let mut dx = 96u32;
                let mut dy = 96u32;
                let dpi = match GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) {
                    Ok(()) if dx >= 48 => dx,
                    _ => 96,
                };
                out.push(MonitorInfo {
                    rect: (rl, rt, rr, rb),
                    work: (wl, wt, wr, wb),
                    primary: (info.dwFlags & MONITORINFOF_PRIMARY) != 0,
                    dpi,
                });
            }
        }
    }
    BOOL(1)
}

/// 枚举失败 / 没有任何显示器时的兜底：按主屏尺寸与主屏工作区造一块屏，保持旧单屏行为
fn fallback_monitor() -> MonitorInfo {
    let (sw, sh) = screen_size();
    let (sw, sh) = if sw > 0 && sh > 0 { (sw, sh) } else { (1920, 1080) };
    let w = work_area();
    let work = if w.2 > w.0 && w.3 > w.1 { w } else { (0, 0, sw, sh) };
    MonitorInfo {
        rect: (0, 0, sw, sh),
        work,
        primary: true,
        dpi: 96,
    }
}

/// 实时枚举所有显示器（主屏排最前，其余按左上角坐标排序）
pub fn enumerate_monitors() -> Vec<MonitorInfo> {
    let mut list: Vec<MonitorInfo> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_proc),
            LPARAM(&mut list as *mut Vec<MonitorInfo> as isize),
        );
    }
    if list.is_empty() {
        list.push(fallback_monitor());
    }
    list.sort_by_key(|m| (!m.primary, m.rect.0, m.rect.1, m.rect.2, m.rect.3));
    list
}

/// 进程内显示器快照（首次访问时才枚举）
static MONITOR_CACHE: Mutex<Vec<MonitorInfo>> = Mutex::new(Vec::new());

fn store_monitors(list: Vec<MonitorInfo>) {
    if let Ok(mut g) = MONITOR_CACHE.lock() {
        *g = list.clone();
    }
    let tops: Vec<i32> = list.iter().map(|m| m.rect.1).collect();
    crate::config::set_edge_tops(tops);
}

/// 重新枚举显示器并刷新缓存 / 配置里的顶边集合（启动、Explorer 重连、显示设置变化时调用）
pub fn refresh_monitors() -> Vec<MonitorInfo> {
    let list = enumerate_monitors();
    store_monitors(list.clone());
    list
}

/// 当前显示器快照（缓存为空时先枚举一次）
pub fn monitors() -> Vec<MonitorInfo> {
    if let Ok(g) = MONITOR_CACHE.lock()
        && !g.is_empty() {
            return g.clone();
        }
    refresh_monitors()
}

/// 低频检查显示器拓扑 / 分辨率 / 工作区是否变化：变了才刷新缓存并返回新快照
pub fn refresh_monitors_if_changed() -> Option<Vec<MonitorInfo>> {
    let fresh = enumerate_monitors();
    let same = match MONITOR_CACHE.lock() {
        Ok(g) => !g.is_empty() && *g == fresh,
        Err(_) => false,
    };
    if same {
        return None;
    }
    store_monitors(fresh.clone());
    Some(fresh)
}

// ---------------------------------------------------------------- 全局便捷函数

/// 当前所有显示器的虚拟屏并集 (x, y, w, h)（含副屏负坐标）
pub fn virtual_screen() -> (i32, i32, i32, i32) {
    virtual_screen_of(&monitors())
}

/// 全局判断：y 是否贴在某个显示器顶边（供不持有 App 快照的调用方使用）
pub fn is_monitor_top(y: i32) -> bool {
    is_top_edge(&monitors(), y)
}

/// 采集一份显示环境快照交给 App（分辨率 / 主屏工作区 / 重新枚举后的显示器列表）
pub fn capture_screen_env() -> ScreenEnv {
    ScreenEnv {
        screen: screen_size(),
        work_area: work_area(),
        monitors: refresh_monitors(),
    }
}
