//! 围栏布局的纯几何算法：轴吸附、移动/缩放的防重叠、新围栏找空位。
//!
//! 不依赖窗口系统与全局状态，便于单测；`geometry` 里的拖动逻辑只负责
//! 把光标位移换算成期望矩形，再交给这里的函数做吸附与碰撞修正。
//!
//! 对标 Fences：围栏像磁贴一样贴边对齐，但任何两块围栏不能互相重叠：
//! - 移动时撞到别的围栏会被挡住并贴着它的边缘滑动，不能直接穿过去；
//! - 缩放时被拖的边碰到别的围栏会被挡住；
//! - 启动 / 新建时若发现重叠，就近找一个不重叠的空位摆好。

use crate::config::{EDGE_SNAP, FenceConfig, MIN_H, MIN_W};

/// 屏幕矩形 (x, y, w, h)
pub type Rect = (i32, i32, i32, i32);
/// 工作区 (left, top, right, bottom)
pub type WorkArea = (i32, i32, i32, i32);

/// 布局算法的"其他围栏"只需矩形几何：拖动热路径上直接传裸 `Rect` 切片，
/// 避免每次鼠标移动都克隆整份 `FenceConfig`（含 title / icons 字符串向量）
pub trait FenceLike {
    fn rect(&self) -> Rect;
}
impl FenceLike for FenceConfig {
    fn rect(&self) -> Rect {
        (self.x, self.y, self.w, self.h)
    }
}
impl FenceLike for Rect {
    fn rect(&self) -> Rect {
        *self
    }
}

pub fn fence_rect<F: FenceLike + ?Sized>(f: &F) -> Rect {
    f.rect()
}

/// 边缘方向位掩码（与 app 模块的 EDGE_* 常量一致；这里避免反向依赖）
const EDGE_L: u8 = 1;
const EDGE_R: u8 = 2;
const EDGE_T: u8 = 4;
const EDGE_B: u8 = 8;

pub fn overlaps(a: Rect, b: Rect) -> bool {
    a.0 < b.0 + b.2 && b.0 < a.0 + a.2 && a.1 < b.1 + b.3 && b.1 < a.1 + a.3
}

/// 把矩形钳制进工作区（尺寸超过工作区时贴着左上角放）
pub fn clamp_to_work(r: Rect, work: WorkArea) -> Rect {
    let max_x = (work.2 - r.2).max(work.0);
    let max_y = (work.3 - r.3).max(work.1);
    (r.0.clamp(work.0, max_x), r.1.clamp(work.1, max_y), r.2, r.3)
}

fn pick_snap(v: i32, cand: i32, lo: i32, hi: i32, best: &mut i32, best_d: &mut i32) {
    if cand < lo || cand > hi {
        return;
    }
    let d = (v - cand).abs();
    if d < *best_d {
        *best_d = d;
        *best = cand;
    }
}

/// 单轴吸附：候选线包括其他围栏的同边对齐、紧贴（无间距）与留 `gap` 间距的相邻摆放、
/// 以及工作区两端边界。超出 `[lo, hi]` 的候选直接忽略，避免吸附后被钳制丢掉对齐。
#[allow(clippy::too_many_arguments)]
fn snap_axis<T: FenceLike>(
    v: i32,
    size: i32,
    others: &[T],
    gap: i32,
    thresh: i32,
    vertical: bool,
    lo: i32,
    hi: i32,
) -> i32 {
    let mut best = v.clamp(lo, hi);
    let mut best_d = thresh + 1;
    for o in others {
        let (ox, oy, ow, oh) = o.rect();
        let (start, end) = if vertical { (oy, oy + oh) } else { (ox, ox + ow) };
        // 同边对齐 / 两块紧贴 / 留间距相邻
        for c in [start, end, end - size, start - size, start - size - gap, end + gap] {
            pick_snap(v, c, lo, hi, &mut best, &mut best_d);
        }
    }
    pick_snap(v, lo, lo, hi, &mut best, &mut best_d);
    pick_snap(v, hi, lo, hi, &mut best, &mut best_d);
    best
}

/// 移动吸附：把期望位置吸附到其他围栏的对齐线 / 紧贴线和工作区边界。
pub fn snap_move<T: FenceLike>(rect: Rect, others: &[T], work: WorkArea, gap: i32, thresh: i32) -> Rect {
    let (x, y, w, h) = clamp_to_work(rect, work);
    let hi_x = (work.2 - w).max(work.0);
    let hi_y = (work.3 - h).max(work.1);
    let nx = snap_axis(x, w, others, gap, thresh, false, work.0, hi_x);
    let ny = snap_axis(y, h, others, gap, thresh, true, work.1, hi_y);
    (nx, ny, w, h)
}

/// 移动防重叠：若期望矩形压到别的围栏，就沿穿透较小的方向把它推出去；
/// 推出方向取决于「拖动前在对方哪一侧」，所以拖进邻居会被顶住并贴着边缘滑动，
/// 不会穿过邻居、也不会在两块之间来回抖。推出去后若越出工作区，换另一侧 / 另一轴再试。
pub fn resolve_move_overlap<T: FenceLike>(desired: Rect, prev: (i32, i32), others: &[T], work: WorkArea) -> Rect {
    let (_, _, w, h) = desired;
    let mut x = desired.0;
    let mut y = desired.1;
    let pcx = prev.0 + w / 2;
    let pcy = prev.1 + h / 2;
    let max_x = (work.2 - w).max(work.0);
    let max_y = (work.3 - h).max(work.1);
    for _ in 0..12 {
        let cur = (x, y, w, h);
        let Some(o) = others.iter().map(|o| o.rect()).find(|&o| overlaps(cur, o)) else {
            break;
        };
        let ocx = o.0 + o.2 / 2;
        let ocy = o.1 + o.3 / 2;
        let pen_x = ((o.0 + o.2) - x).min((x + w) - o.0).max(0);
        let pen_y = ((o.1 + o.3) - y).min((y + h) - o.1).max(0);
        let left = o.0 - w;
        let right = o.0 + o.2;
        let up = o.1 - h;
        let down = o.1 + o.3;
        // 先推穿透较小的轴，该轴上优先推回「拖动前所在的一侧」
        let xs = if pcx <= ocx { [left, right] } else { [right, left] };
        let ys = if pcy <= ocy { [up, down] } else { [down, up] };
        let cands = if pen_x <= pen_y {
            [(xs[0], y), (xs[1], y), (x, ys[0]), (x, ys[1])]
        } else {
            [(x, ys[0]), (x, ys[1]), (xs[0], y), (xs[1], y)]
        };
        let fits = |nx: i32, ny: i32| nx >= work.0 && nx <= max_x && ny >= work.1 && ny <= max_y;
        let Some(&(nx, ny)) = cands.iter().find(|&&(nx, ny)| fits(nx, ny)) else {
            break;
        };
        if (nx, ny) == (x, y) {
            break;
        }
        x = nx;
        y = ny;
    }
    // 多块围栏围成的窄缝里左右推挤会来回振荡、12 轮仍重叠：此时退回拖动前（合法）位置，
    // 绝不停在与邻居重叠的状态——否则拖动会让两块围栏叠在一起
    let cur = (x, y, w, h);
    if others.iter().any(|o| overlaps(cur, o.rect())) {
        let bx = prev.0.clamp(work.0, max_x);
        let by = prev.1.clamp(work.1, max_y);
        let back = (bx, by, w, h);
        if !others.iter().any(|o| overlaps(back, o.rect())) {
            return back;
        }
    }
    (x, y, w, h)
}

/// 缩放防重叠：只挡住正在拖的边（右/左/下/上），碰到别的围栏就停在它的边缘。
/// 返回修正后的 (l, t, r, b)；调用方随后再做最小尺寸与工作区收尾。
pub fn resolve_resize_overlap<T: FenceLike>(
    mut l: i32,
    mut t: i32,
    mut r: i32,
    mut b: i32,
    edges: u8,
    others: &[T],
    _work: WorkArea,
) -> (i32, i32, i32, i32) {
    for _ in 0..12 {
        let cur = (l, t, r - l, b - t);
        let Some(o) = others.iter().map(|o| o.rect()).find(|&o| overlaps(cur, o)) else {
            break;
        };
        let mut moved = false;
        if edges & EDGE_R != 0 && o.0 >= l + MIN_W {
            let nr = r.min(o.0);
            if nr != r {
                r = nr;
                moved = true;
            }
        } else if edges & EDGE_L != 0 && o.0 + o.2 <= r - MIN_W {
            let nl = l.max(o.0 + o.2);
            if nl != l {
                l = nl;
                moved = true;
            }
        }
        if !moved {
            if edges & EDGE_B != 0 && o.1 >= t + MIN_H {
                let nb = b.min(o.1);
                if nb != b {
                    b = nb;
                    moved = true;
                }
            } else if edges & EDGE_T != 0 && o.1 + o.3 <= b - MIN_H {
                let nt = t.max(o.1 + o.3);
                if nt != t {
                    t = nt;
                    moved = true;
                }
            }
        }
        if !moved {
            break;
        }
    }
    (l, t, r, b)
}

/// 在 `others` 之外找离 `pref` 最近的、不重叠且完整落在工作区内的位置。
/// 找不到时退回钳制后的首选位置（极端拥挤时允许重叠）。
pub fn find_free_spot<T: FenceLike>(pref: Rect, others: &[T], work: WorkArea) -> Rect {
    let (_, _, w, h) = pref;
    let max_x = (work.2 - w).max(work.0);
    let max_y = (work.3 - h).max(work.1);
    // 非贴顶围栏不要被"就近"摆到顶边卷折区里，除非首选位置本身就在顶边。
    // 顶边相对 work.1 计算，兼容副屏负坐标 / 上下错位的显示器工作区。
    let top = work.1;
    // 只有「首选位置本身就在顶边吸附带内」才允许落到顶边卷折区；远在工作区上方
    // （例如从已拔掉的副屏遗留的负 y）仍按普通位置钳进工作区，不能被当成贴顶围栏
    let y_floor = if (pref.1 - top).abs() <= EDGE_SNAP { top } else { top + EDGE_SNAP + 1 };
    let max_y = max_y.max(y_floor);
    let px = pref.0.clamp(work.0, max_x);
    let py = pref.1.clamp(y_floor, max_y);
    let collides = |x: i32, y: i32| {
        let r = (x, y, w, h);
        others.iter().any(|o| overlaps(r, o.rect()))
    };
    if !collides(px, py) {
        return (px, py, w, h);
    }
    const STEP: i32 = 16;
    let mut best: Option<(i32, i32)> = None;
    let mut best_d = i64::MAX;
    let nx = ((max_x - work.0) / STEP).max(0);
    let ny = ((max_y - y_floor) / STEP).max(0);
    for iy in 0..=ny {
        for ix in 0..=nx {
            let x = work.0 + ix * STEP;
            let y = y_floor + iy * STEP;
            let ddx = (x - px) as i64;
            let ddy = (y - py) as i64;
            let d = ddx * ddx + ddy * ddy;
            if d >= best_d || collides(x, y) {
                continue;
            }
            best = Some((x, y));
            best_d = d;
        }
    }
    match best {
        Some((x, y)) => (x, y, w, h),
        None => (px, py, w, h),
    }
}

/// 启动自检：按配置顺序检查围栏，发现与前面的围栏重叠就把后来者挪到最近空位。
/// 返回被挪动过的围栏 id，调用方据此决定是否需要重排图标。
pub fn resolve_startup_overlaps(fences: &mut [FenceConfig], work: WorkArea) -> Vec<u32> {
    let mut moved = Vec::new();
    for i in 0..fences.len() {
        let cur = fence_rect(&fences[i]);
        let clash = fences[..i].iter().any(|o| overlaps(cur, fence_rect(o)));
        if !clash {
            continue;
        }
        // 空位要避开所有其他围栏（含后面还没检查的），免得挪过去又把别人挤走
        let others: Vec<FenceConfig> = fences
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != i)
            .map(|(_, f)| f.clone())
            .collect();
        let spot = find_free_spot(cur, &others, work);
        if spot.0 != cur.0 || spot.1 != cur.1 {
            fences[i].x = spot.0;
            fences[i].y = spot.1;
            moved.push(fences[i].id);
        }
    }
    moved
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fc(id: u32, x: i32, y: i32, w: i32, h: i32) -> FenceConfig {
        FenceConfig { id, x, y, w, h, ..Default::default() }
    }

    const WORK: WorkArea = (0, 0, 1920, 1080);

    #[test]
    fn move_stops_flush_against_neighbor_instead_of_overlapping() {
        let others = vec![fc(2, 500, 100, 300, 300)];
        // 从左侧往右拖进邻居：被挡在 500-300 = 200
        let r = resolve_move_overlap((260, 100, 300, 300), (100, 100), &others, WORK);
        assert_eq!((r.0, r.1), (200, 100));
        assert!(!overlaps(r, fence_rect(&others[0])));
        // 从右侧往左拖进邻居：被挡在 500+300 = 800
        let r = resolve_move_overlap((700, 100, 300, 300), (900, 100), &others, WORK);
        assert_eq!((r.0, r.1), (800, 100));
    }

    #[test]
    fn move_slides_along_neighbor_edge() {
        let others = vec![fc(2, 0, 0, 1920, 100)]; // 顶部横条
        // 从下方往上顶：只改 y，x 不受影响
        let r = resolve_move_overlap((400, 60, 300, 200), (400, 300), &others, WORK);
        assert_eq!((r.0, r.1), (400, 100));
        // 从更下方上推没撞到则原样返回
        let r = resolve_move_overlap((400, 400, 300, 200), (400, 400), &others, WORK);
        assert_eq!((r.0, r.1), (400, 400));
    }

    #[test]
    fn move_neighbor_at_screen_edge_pushes_to_other_side() {
        let others = vec![fc(2, 800, 0, 300, 1080)];
        // 从左边撞上去但左侧放不下（x 会被推成负数）：退回左侧不可行 → 尝试其他候选
        let r = resolve_move_overlap((790, 100, 300, 300), (400, 100), &others, WORK);
        // 至少不再重叠，且仍在工作区内
        assert!(!overlaps(r, fence_rect(&others[0])));
        assert!(r.0 >= 0 && r.0 + r.2 <= 1920);
    }

    #[test]
    fn resize_right_edge_stops_at_neighbor() {
        let others = vec![fc(2, 700, 100, 300, 300)];
        let (l, t, r, b) =
            resolve_resize_overlap(100, 100, 760, 400, EDGE_R, &others, WORK);
        assert_eq!((l, t, r, b), (100, 100, 700, 400));
        // 没碰到邻居时不变
        let (l, t, r, b) =
            resolve_resize_overlap(100, 100, 500, 400, EDGE_R, &others, WORK);
        assert_eq!((l, t, r, b), (100, 100, 500, 400));
    }

    #[test]
    fn resize_bottom_edge_stops_at_neighbor() {
        let others = vec![fc(2, 100, 600, 300, 200)];
        let (l, t, r, b) =
            resolve_resize_overlap(100, 100, 400, 900, EDGE_B, &others, WORK);
        assert_eq!((l, t, r, b), (100, 100, 400, 600));
    }

    #[test]
    fn snap_aligns_and_tiles_flush() {
        let others = vec![fc(2, 500, 100, 300, 300)];
        // 左边缘靠近 500 → 对齐；同时右边缘紧贴 800 附近也能吸附
        let r = snap_move((493, 100, 300, 300), &others, WORK, 8, 10);
        assert_eq!(r.0, 500);
        // 紧贴邻居左侧（y 无关）
        let r = snap_move((206, 100, 300, 300), &others, WORK, 8, 10);
        assert_eq!(r.0, 200);
        // 工作区右边界吸附
        let r = snap_move((1625, 100, 300, 300), &others, WORK, 8, 10);
        assert_eq!(r.0, 1620);
    }

    #[test]
    fn snap_keeps_y_at_top_edge() {
        let r = snap_move((100, 3, 300, 300), &[] as &[FenceConfig], WORK, 8, 10);
        assert_eq!(r.1, 0);
    }

    #[test]
    fn startup_relocates_overlapping_fences() {
        let mut fences = vec![
            fc(1, 100, 100, 300, 300),
            fc(2, 120, 120, 300, 300), // 与 1 重叠
            fc(3, 600, 100, 300, 300), // 不重叠，保持
        ];
        let moved = resolve_startup_overlaps(&mut fences, WORK);
        assert_eq!(moved, vec![2]);
        assert!(!overlaps(fence_rect(&fences[0]), fence_rect(&fences[1])));
        assert_eq!((fences[2].x, fences[2].y), (600, 100));
    }

    #[test]
    fn find_free_spot_keeps_preferred_when_free() {
        let others = vec![fc(2, 500, 500, 300, 300)];
        let r = find_free_spot((100, 100, 300, 240), &others, WORK);
        assert_eq!(r, (100, 100, 300, 240));
    }

    #[test]
    fn find_free_spot_avoids_overlap() {
        let others = vec![fc(2, 100, 100, 300, 240)];
        let r = find_free_spot((100, 100, 300, 240), &others, WORK);
        assert!(!overlaps(r, fence_rect(&others[0])));
        assert!(r.0 >= 0 && r.1 > EDGE_SNAP);
    }

    #[test]
    fn find_free_spot_treats_far_above_pref_as_non_top() {
        // 首选 y 远在工作区上方（残留负坐标/拔屏遗留）：不是贴顶围栏，不能落进顶边卷折带
        let r = find_free_spot((100, -100, 300, 200), &[] as &[FenceConfig], WORK);
        assert_eq!(r, (100, EDGE_SNAP + 1, 300, 200));
        let r = find_free_spot((100, -4096, 300, 200), &[] as &[FenceConfig], WORK);
        assert_eq!(r.1, EDGE_SNAP + 1);
        // 首选本身就在顶边吸附带内（含略高于顶边）→ 允许贴顶
        for y in [0, 4, EDGE_SNAP, -3, -EDGE_SNAP] {
            let r = find_free_spot((100, y, 300, 200), &[] as &[FenceConfig], WORK);
            assert_eq!(r.1, y.max(0), "y={y} 应留在顶边吸附带内（钳进工作区但不被踢出顶边）");
            assert!(r.1 <= EDGE_SNAP, "y={y} 不该被推到非顶边位置");
        }
        let r = find_free_spot((100, EDGE_SNAP + 1, 300, 200), &[] as &[FenceConfig], WORK);
        assert_eq!(r.1, EDGE_SNAP + 1);
    }

    #[test]
    fn find_free_spot_uses_secondary_monitor_work_with_negative_origin() {
        // 左置副屏工作区：负坐标、底部扣任务栏
        let work = (-1920, 0, 0, 1040);
        let others = vec![fc(2, -1800, 100, 300, 240)];
        let r = find_free_spot((-1800, 100, 300, 240), &others, work);
        assert!(!overlaps(r, fence_rect(&others[0])));
        assert!(r.0 >= -1920 && r.0 + r.2 <= 0, "必须留在副屏工作区: {r:?}");
        assert!(r.1 > EDGE_SNAP && r.1 >= work.1 && r.1 + r.3 <= work.3, "y 避开顶边卷折区且在副屏底部之上: {r:?}");
        // 更矮的偏移副屏（顶部在 -200）：y 下限相对 work.1 而不是固定 0
        let work_top = (-1600, -200, 0, 660);
        let r = find_free_spot((-1500, -200, 300, 200), &[] as &[FenceConfig], work_top);
        assert_eq!(r, (-1500, -200, 300, 200), "首选本身在顶边时应贴屏顶而不是 y=9");
        let r = find_free_spot((-1500, 50, 300, 200), &[] as &[FenceConfig], work_top);
        assert!(r.1 > work_top.1 + EDGE_SNAP && r.1 + r.3 <= work_top.3, "{r:?}");
    }

    #[test]
    fn move_overlap_resolution_from_valid_start_never_leaves_overlap() {
        // 三块围栏围成凹形：从任意合法起点拖到任意目标位置，结果都不得与别块重叠且落在工作区内
        let others = vec![fc(2, 100, 100, 200, 200), fc(3, 320, 100, 200, 200), fc(4, 200, 320, 220, 200)];
        let (w, h) = (180, 180);
        let clear = |x: i32, y: i32| {
            let r = (x, y, w, h);
            x >= 0
                && y >= 0
                && x + w <= 1920
                && y + h <= 1080
                && others.iter().all(|o| !overlaps(r, fence_rect(o)))
        };
        let mut prevs: Vec<(i32, i32)> = Vec::new();
        for y in (0..=1080 - h).step_by(60) {
            for x in (0..=1920 - w).step_by(60) {
                if clear(x, y) {
                    prevs.push((x, y));
                }
            }
        }
        assert!(prevs.len() > 10, "测试前置：必须存在足够多合法起点");
        for &(dx, dy) in &[(100, 120), (250, 120), (330, 140), (210, 340), (500, 100), (90, 500), (1100, 700)] {
            for &(px, py) in &prevs {
                let r = resolve_move_overlap((dx, dy, w, h), (px, py), &others, WORK);
                assert!(r.0 >= 0 && r.0 + w <= 1920 && r.1 >= 0 && r.1 + h <= 1080, "越出工作区: {r:?}");
                assert!(
                    !others.iter().any(|o| overlaps(r, fence_rect(o))),
                    "移动后仍重叠 {r:?}（期望 {dx},{dy} 起点 {px},{py}）"
                );
            }
        }
    }

    #[test]
    fn resize_hits_common_neighbor_without_overlap() {
        // 单独一块邻居时，缩放被拖的边精确停在邻居边缘
        let others = vec![fc(2, 400, 80, 200, 400)];
        // 起点矩形 (60,80,260,200) 不重叠邻居；拉右边到 460 撞到邻居左缘 400
        let (l, t, r, b) = resolve_resize_overlap(60, 80, 460, 280, EDGE_R, &others, WORK);
        assert_eq!((r, l, t, b), (400, 60, 80, 280));
        // 拉底边撞到下方邻居上缘 400
        let below = vec![fc(2, 60, 400, 260, 200)];
        let (l, t, r, b) = resolve_resize_overlap(60, 80, 320, 480, EDGE_B, &below, WORK);
        assert_eq!((b, l, t, r), (400, 60, 80, 320));
        // 从上向下拉顶边撞邻居下缘：被挡在 80，不压进邻居
        let above = vec![fc(2, 60, 20, 260, 60)];
        let (l, t, r, b) = resolve_resize_overlap(60, 40, 320, 280, EDGE_T, &above, WORK);
        assert_eq!((l, t, r, b), (60, 80, 320, 280));
    }

    #[test]
    fn find_free_spot_when_completely_crowded_falls_back_inside_work() {
        // 工作区被一块同尺寸大围栏完全占满：找不到空位时应退回钳制后的首选（仍在工作区内）
        let others = vec![fc(2, 0, 0, 1920, 1080)];
        let r = find_free_spot((50, 50, 300, 200), &others, WORK);
        assert_eq!(r, (50, 50, 300, 200), "极端拥挤时退回钳制后的首选位置，不越出工作区");
        let r = find_free_spot((-500, 5000, 300, 200), &others, WORK);
        assert_eq!(r, (0, 880, 300, 200));
    }
}
