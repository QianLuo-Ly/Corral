//! 多显示器枚举与几何判定。
//!
//! - Win32 侧：`EnumDisplayMonitors` + `GetMonitorInfoW` 取每块屏的真实矩形（含负坐标副屏）
//!   与工作区，`GetDpiForMonitor` 取 DPI（失败回退 96）；结果缓存在进程内快照里。
//! - 纯逻辑侧：点/矩形归属哪块屏、所在屏工作区、顶边吸附、虚拟屏并集——不依赖 Win32，
//!   可直接用假的 `MonitorInfo` 切片单测。
//! - 刷新时把各屏顶边 y 坐标写进 `config::set_edge_tops`，使 `FenceConfig::is_edge_top`
//!   对任意显示器顶边（例如左侧副屏 y=-1080 起）都成立，渲染/卷折/命中自动支持多屏。

use crate::platform::*;
use crate::config::EDGE_SNAP;
use windows::core::BOOL;
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

/// `MONITORINFO::dwFlags` 里的主屏标志位
const MONITORINFOF_PRIMARY: u32 = 1;

/// 单块显示器：`rect` / `work` 均为 (left, top, right, bottom) 全局屏幕坐标（副屏可能为负）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MonitorInfo {
    pub rect: (i32, i32, i32, i32),
    pub work: (i32, i32, i32, i32),
    pub primary: bool,
    pub dpi: u32,
}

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
    if let Ok(g) = MONITOR_CACHE.lock() {
        if !g.is_empty() {
            return g.clone();
        }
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

// ---------------------------------------------------------------- 纯几何逻辑（可单测）

/// 点是否落在矩形 (left, top, right, bottom) 内（左闭右开）
fn rect_contains(r: (i32, i32, i32, i32), pt: (i32, i32)) -> bool {
    pt.0 >= r.0 && pt.0 < r.2 && pt.1 >= r.1 && pt.1 < r.3
}

/// 点到矩形的最短距离平方（点在矩形内为 0）
fn dist_sq_to_rect(pt: (i32, i32), r: (i32, i32, i32, i32)) -> i64 {
    let dx = if pt.0 < r.0 {
        r.0 - pt.0
    } else if pt.0 >= r.2 {
        pt.0 - r.2 + 1
    } else {
        0
    };
    let dy = if pt.1 < r.1 {
        r.1 - pt.1
    } else if pt.1 >= r.3 {
        pt.1 - r.3 + 1
    } else {
        0
    };
    (dx as i64) * (dx as i64) + (dy as i64) * (dy as i64)
}

/// 两个矩形 `(l, t, r, b)` 的交集面积
pub fn overlap_area_ltrb(a: (i32, i32, i32, i32), b: (i32, i32, i32, i32)) -> i64 {
    let w = (a.2.min(b.2) - a.0.max(b.0)).max(0) as i64;
    let h = (a.3.min(b.3) - a.1.max(b.1)).max(0) as i64;
    w * h
}

/// 点所在的显示器；落在显示器之间的缝隙时取最近的一块
pub fn monitor_at(monitors: &[MonitorInfo], pt: (i32, i32)) -> Option<usize> {
    if monitors.is_empty() {
        return None;
    }
    if let Some(i) = monitors.iter().position(|m| rect_contains(m.rect, pt)) {
        return Some(i);
    }
    monitors
        .iter()
        .enumerate()
        .min_by_key(|(_, m)| dist_sq_to_rect(pt, m.rect))
        .map(|(i, _)| i)
}

/// 矩形（left, top, right, bottom）归属的显示器：交集面积最大；
/// 面积打平（含完全不相交的全 0 情形）时取包含矩形中心的屏，再平手取主屏、再按枚举顺序。
pub fn monitor_for_rect(monitors: &[MonitorInfo], rect: (i32, i32, i32, i32)) -> Option<usize> {
    if monitors.is_empty() {
        return None;
    }
    let cx = ((rect.0 as i64 + rect.2 as i64) / 2) as i32;
    let cy = ((rect.1 as i64 + rect.3 as i64) / 2) as i32;
    let mut best: Option<(usize, i64, u8, u8)> = None;
    for (i, m) in monitors.iter().enumerate() {
        let score = (
            overlap_area_ltrb(rect, m.rect),
            rect_contains(m.rect, (cx, cy)) as u8,
            m.primary as u8,
        );
        if best.map_or(true, |(_, a, c, p)| score > (a, c, p)) {
            best = Some((i, score.0, score.1, score.2));
        }
    }
    best.map(|(i, _, _, _)| i)
}

/// 矩形所在显示器的工作区 (left, top, right, bottom)；没有显示器数据时退回 fallback_work
pub fn work_for_rect(
    monitors: &[MonitorInfo],
    rect: (i32, i32, i32, i32),
    fallback_work: (i32, i32, i32, i32),
) -> (i32, i32, i32, i32) {
    monitor_for_rect(monitors, rect)
        .and_then(|i| monitors.get(i))
        .map(|m| m.work)
        .unwrap_or(fallback_work)
}

/// y 在任一显示器顶边 `EDGE_SNAP` 像素内时返回该屏顶边坐标，否则 None。
/// monitors 为空时按旧单屏行为以 fallback 作为唯一顶边。
pub fn snap_top_edge(monitors: &[MonitorInfo], y: i32, fallback: i32) -> Option<i32> {
    if monitors.is_empty() {
        return (y <= fallback + EDGE_SNAP).then_some(fallback);
    }
    monitors
        .iter()
        .filter(|m| (y - m.rect.1).abs() <= EDGE_SNAP)
        .min_by_key(|m| (y - m.rect.1).abs())
        .map(|m| m.rect.1)
}

/// y 是否距任一显示器顶边不超过 `EDGE_SNAP`（无显示器数据时按主屏顶边 0 兼容旧行为）
pub fn is_top_edge(monitors: &[MonitorInfo], y: i32) -> bool {
    if monitors.is_empty() {
        return y <= EDGE_SNAP;
    }
    monitors.iter().any(|m| (y - m.rect.1).abs() <= EDGE_SNAP)
}

/// 所有显示器矩形的并集：(x, y, w, h)；空列表返回 (0, 0, 0, 0)
pub fn virtual_screen_of(monitors: &[MonitorInfo]) -> (i32, i32, i32, i32) {
    let mut it = monitors.iter();
    let Some(first) = it.next() else {
        return (0, 0, 0, 0);
    };
    let (mut l, mut t, mut r, mut b) = first.rect;
    for m in it {
        l = l.min(m.rect.0);
        t = t.min(m.rect.1);
        r = r.max(m.rect.2);
        b = b.max(m.rect.3);
    }
    (l, t, (r - l).max(0), (b - t).max(0))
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

#[cfg(test)]
mod tests {
    use super::*;

    fn mon(rect: (i32, i32, i32, i32), work: (i32, i32, i32, i32), primary: bool) -> MonitorInfo {
        MonitorInfo { rect, work, primary, dpi: 96 }
    }

    /// 主屏 1920x1080 + 右侧并排副屏 1920..3840（底部各扣 40 任务栏）
    fn side_by_side() -> Vec<MonitorInfo> {
        vec![
            mon((0, 0, 1920, 1080), (0, 0, 1920, 1040), true),
            mon((1920, 0, 3840, 1080), (1920, 0, 3840, 1040), false),
        ]
    }

    /// 左侧副屏（负坐标、不同尺寸、上下错位）+ 主屏
    fn left_negative() -> Vec<MonitorInfo> {
        vec![
            mon((-1600, -200, 0, 700), (-1600, -200, 0, 660), false),
            mon((0, 0, 1920, 1080), (0, 0, 1920, 1040), true),
        ]
    }

    #[test]
    fn side_by_side_monitors_hit_and_work_area() {
        let ms = side_by_side();
        assert_eq!(monitor_at(&ms, (100, 100)), Some(0));
        assert_eq!(monitor_at(&ms, (1919, 1079)), Some(0));
        assert_eq!(monitor_at(&ms, (1920, 0)), Some(1));
        assert_eq!(monitor_at(&ms, (3000, 500)), Some(1));
        // 跨两屏的矩形：交集面积大的胜出（右屏 180*300 > 左屏 120*300）
        assert_eq!(monitor_for_rect(&ms, (1800, 100, 2100, 400)), Some(1));
        // 完全落在左屏
        assert_eq!(monitor_for_rect(&ms, (100, 100, 500, 400)), Some(0));
        // 工作区各自扣除任务栏
        assert_eq!(work_for_rect(&ms, (100, 100, 500, 400), (0, 0, 1, 1)), (0, 0, 1920, 1040));
        assert_eq!(work_for_rect(&ms, (2000, 100, 2400, 400), (0, 0, 1, 1)), (1920, 0, 3840, 1040));
        // 虚拟屏并集
        assert_eq!(virtual_screen_of(&ms), (0, 0, 3840, 1080));
    }

    #[test]
    fn monitor_for_rect_tie_prefers_center_then_primary() {
        let ms = side_by_side();
        // 刚好各压一半（10*10 对 10*10）：中心 x=1920 落在右屏
        assert_eq!(monitor_for_rect(&ms, (1910, 10, 1930, 20)), Some(1));
        // 完全不相交（轴对齐接触边界，面积 0）：退回主屏
        assert_eq!(monitor_for_rect(&ms, (5000, 5000, 5100, 5100)), Some(0));
        // 主屏不是枚举下标 0 时也能按 primary 标志回退
        let mut reordered = ms.clone();
        reordered.swap(0, 1);
        assert_eq!(monitor_for_rect(&reordered, (5000, 5000, 5100, 5100)), Some(1));
    }

    #[test]
    fn monitor_at_gap_picks_nearest() {
        // 两屏之间有 100px 缝隙
        let ms = vec![
            mon((0, 0, 1920, 1080), (0, 0, 1920, 1080), true),
            mon((2020, 0, 3940, 1080), (2020, 0, 3940, 1080), false),
        ];
        assert_eq!(monitor_at(&ms, (1950, 500)), Some(0));
        assert_eq!(monitor_at(&ms, (1990, 500)), Some(1));
        assert_eq!(monitor_at(&ms, (2000, 500)), Some(1)); // 距左 80、距右 20 → 右屏
        assert_eq!(monitor_at(&ms, (1969, 500)), Some(0)); // 距左最近像素 50、距右 51 → 左屏
    }

    #[test]
    fn left_negative_offset_monitor_maps_points_rects_and_tops() {
        let ms = left_negative();
        // 负坐标区域归左侧副屏
        assert_eq!(monitor_at(&ms, (-10, 100)), Some(0));
        assert_eq!(monitor_at(&ms, (-1600, -200)), Some(0));
        // (0,0) 是主屏左上角
        assert_eq!(monitor_at(&ms, (0, 0)), Some(1));
        // 缝隙里的点取最近：(-1000, 800) 在副屏下方、主屏左侧，离副屏更近
        assert_eq!(monitor_at(&ms, (-1000, 800)), Some(0));
        // 矩形归属按交集面积
        assert_eq!(monitor_for_rect(&ms, (-100, 500, 50, 650)), Some(0));
        assert_eq!(monitor_for_rect(&ms, (-100, 600, 100, 800)), Some(1));
        // 工作区带负坐标与不同高度
        assert_eq!(work_for_rect(&ms, (-500, 100, -200, 300), (0, 0, 1, 1)), (-1600, -200, 0, 660));
        // 顶边吸附：副屏顶边 -200，主屏顶边 0
        assert_eq!(snap_top_edge(&ms, -200, 0), Some(-200));
        assert_eq!(snap_top_edge(&ms, -195, 0), Some(-200));
        assert_eq!(snap_top_edge(&ms, -205, 0), Some(-200));
        assert_eq!(snap_top_edge(&ms, -190, 0), None);
        // y=-500 远离两个顶边（不能被主屏 y<=8 的旧判定误伤）
        assert_eq!(snap_top_edge(&ms, -500, 0), None);
        assert_eq!(snap_top_edge(&ms, 3, 0), Some(0));
        assert_eq!(snap_top_edge(&ms, 100, 0), None);
        assert!(is_top_edge(&ms, -200));
        assert!(is_top_edge(&ms, -199));
        assert!(!is_top_edge(&ms, -300));
        assert!(!is_top_edge(&ms, -500));
        assert!(is_top_edge(&ms, 0));
        assert!(!is_top_edge(&ms, 9));
        // 虚拟屏并集覆盖负原点与最高/最右边界
        assert_eq!(virtual_screen_of(&ms), (-1600, -200, 3520, 1280));
    }

    #[test]
    fn empty_monitors_fall_back_to_legacy_primary_behaviour() {
        let none: &[MonitorInfo] = &[];
        assert_eq!(monitor_at(none, (10, 10)), None);
        assert_eq!(monitor_for_rect(none, (0, 0, 100, 100)), None);
        assert_eq!(work_for_rect(none, (0, 0, 100, 100), (0, 0, 1920, 1080)), (0, 0, 1920, 1080));
        assert_eq!(snap_top_edge(none, 5, 0), Some(0));
        assert_eq!(snap_top_edge(none, 50, 0), None);
        assert!(is_top_edge(none, 0));
        assert!(is_top_edge(none, -3));
        assert!(!is_top_edge(none, 50));
        assert_eq!(virtual_screen_of(none), (0, 0, 0, 0));
    }
}
