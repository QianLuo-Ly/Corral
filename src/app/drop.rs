//! 图标拖放归属判定与自由图标的桌面网格吸附。
//!
//! 对标 Fences 的 `HitTestedItem → ptDrop` / `IconsSelected`：按下时锁定被拖图标（含多选整组），
//! 松手后只按松手点与图标真实位置改归属；归属变了再由 `sync` 把图标摆回围栏格子。

use super::*;

impl App {
    /// 图标拖放归属判定（对照 Fences `HitTestedItem → ptDrop`）。纯状态变更，不碰桌面。
    ///
    /// 规则：
    /// - 松手点落在某个围栏的**可见区域**内 → 目标就是该围栏（顶层优先）；
    /// - 已归属图标松手在桌面但没有落进任何围栏 → 只有图标确实被移出原围栏格子才取消归属，
    ///   避免「拖到别的窗口（复制）/投放没生效」时把归属误删；
    /// - 松手在别的程序窗口上（`over_desktop=false`）→ 不按坐标改归属，图标真正被移走/删除时由清理步骤处理。
    /// - 归属只由松手点决定，不再套用自动归类规则（规则只在设置/整理时用，手动拖放必须说了算）。
    ///
    /// 必须在 `sync_icons` 读到的同一份 `actual` 快照上调用，保证「图标是否还在原围栏」判断一致。
    pub(super) fn apply_drop_ownership(
        &mut self,
        drop: &IconDrop,
        actual: &[(i32, String, i32, i32)],
    ) -> bool {
        let target = self.drop_target_index(drop);
        let cw = self.cell_w.max(1);
        let ch = self.cell_h.max(1);
        let dbg = std::env::var_os("CORRAL_DEBUG").is_some();
        let mut changed = false;
        for name in &drop.names {
            let owner = self
                .cfg
                .fences
                .iter()
                .position(|f| f.icons.iter().any(|n| n == name));
            match owner {
                Some(idx) => {
                    let own_id = self.cfg.fences[idx].id;
                    let t = target.filter(|&t| self.cfg.fences[t].id != own_id);
                    if let Some(t) = t {
                        self.cfg.fences[idx].icons.retain(|n| n != name);
                        if !self.cfg.fences[t].icons.contains(name) {
                            self.cfg.fences[t].icons.push(name.clone());
                        }
                        changed = true;
                        if dbg {
                            eprintln!("[dbg] drop move {name} fence#{own_id} -> fence#{}", self.cfg.fences[t].id);
                        }
                    } else if drop.over_desktop && target.is_none() {
                        let still_inside = actual
                            .iter()
                            .find(|(_, n, _, _)| n == name)
                            .map(|&(_, _, ax, ay)| {
                                let cx = ax + cw / 2;
                                let cy = ay + ch / 2;
                                self.point_in_fence_visible(&self.cfg.fences[idx], cx, cy)
                            })
                            .unwrap_or(false);
                        if !still_inside {
                            self.cfg.fences[idx].icons.retain(|n| n != name);
                            changed = true;
                            if dbg {
                                eprintln!("[dbg] drop remove {name} from fence#{own_id}");
                            }
                        }
                    }
                }
                None => {
                    if let Some(t) = target {
                        if !self.cfg.fences[t].icons.contains(name) {
                            self.cfg.fences[t].icons.push(name.clone());
                        }
                        changed = true;
                        if dbg {
                            eprintln!("[dbg] drop add {name} -> fence#{}", self.cfg.fences[t].id);
                        }
                    }
                }
            }
        }
        changed
    }

    /// 这次拖放是不是「围栏内调整图标顺序」（松手点在同一围栏里，且被拖图标都归属于它）。
    /// 平台层据此缩短落位等待：自家的排序动画要尽快接上，不能停在 Explorer 把图标
    /// 压在目标格上的过渡画面里反复闪。
    pub fn is_internal_reorder(&self, drop: &IconDrop) -> bool {
        if drop.names.is_empty() {
            return false;
        }
        let Some(t) = self.drop_target_index(drop) else {
            return false;
        };
        let f = &self.cfg.fences[t];
        f.icons.len() > 1 && drop.names.iter().all(|n| f.icons.iter().any(|x| x == n))
    }

    /// 围栏内拖动图标调整排列顺序（对标 Fences 拖拽排序）：松手点换算成目标格子下标，
    /// 被拖图标（含多选整组）从原位置取出后插到该下标处，其余图标顺次让位。
    /// 返回配置是否变化。跨围栏 / 拖出围栏的归属由 `apply_drop_ownership` 处理，
    /// 这里只对已经归属目标围栏的图标排序；松手点在自己原来的格子上时顺序不变。
    pub(super) fn apply_internal_reorder(&mut self, drop: &IconDrop) -> bool {
        if drop.names.is_empty() {
            return false;
        }
        let Some(t) = self.drop_target_index(drop) else {
            return false;
        };
        {
            let f = &self.cfg.fences[t];
            if !drop.names.iter().all(|n| f.icons.iter().any(|x| x == n)) {
                return false;
            }
        }
        let f = &self.cfg.fences[t];
        let n = f.icons.len();
        if n <= 1 {
            return false;
        }
        let (cw, ch) = self.cell_for(f);
        let cw = cw.max(1);
        let ch = ch.max(1);
        let cols = self.cols_for(f).max(1);
        let gx = self.grid_left(f);
        // 溢出滚动偏移：网格顶部随滚动行上移整行，松手点换算到滚动后的真实行下标
        let (_, total_rows, vis_rows, _max_scroll) = scroll_metrics(f, cw, ch);
        let scroll = clamp_scroll_row(f.scroll_row, total_rows, vis_rows);
        let top = f.y + f.content_top_offset() + CELL_PAD_TOP - scroll * ch;
        // 松手点换算成格子下标：列钳在 [0, cols-1]，落在最后一行下方视为排到末尾
        let col = ((drop.point.0 - gx) / cw).clamp(0, cols - 1);
        let row = ((drop.point.1 - top) / ch).max(0);
        let target = ((row * cols + col) as usize).min(n - 1);
        let old = f.icons.clone();
        let moving: Vec<String> = old.iter().filter(|name| drop.names.contains(name)).cloned().collect();
        let mut rest: Vec<String> = old.iter().filter(|name| !drop.names.contains(name)).cloned().collect();
        let insert = target.min(rest.len());
        rest.splice(insert..insert, moving);
        if rest == old {
            return false;
        }
        let id = self.cfg.fences[t].id;
        if std::env::var_os("CORRAL_DEBUG").is_some() {
            eprintln!("[dbg] reorder fence#{id} names={:?} target={target} -> {:?}", drop.names, rest);
        }
        self.cfg.fences[t].icons = rest;
        true
    }

    /// 图标左上角坐标在网格里的格子索引（四舍五入）
    fn grid_cell_of(pos: (i32, i32), anchor: (i32, i32), cw: i32, ch: i32) -> (i32, i32) {
        (
            ((pos.0 - anchor.0) as f64 / cw as f64).round() as i32,
            ((pos.1 - anchor.1) as f64 / ch as f64).round() as i32,
        )
    }

    /// 从现有图标坐标反推桌面图标网格锚点：图标坐标对步进取余后的众数即网格边距。
    /// Windows 的图标位置 = 网格原点 + 边距（随图标大小/主题/DPI 变化），不能硬编码。
    fn grid_anchor<F: Fn(&str) -> bool>(
        actual: &[(i32, String, i32, i32)],
        owned: F,
        cw: i32,
        ch: i32,
    ) -> Option<(i32, i32)> {
        fn mode_residue(vals: &[i32], m: i32) -> Option<i32> {
            if vals.is_empty() {
                return None;
            }
            let mut cnt: HashMap<i32, usize> = HashMap::new();
            for v in vals {
                *cnt.entry(v.rem_euclid(m)).or_insert(0) += 1;
            }
            cnt.into_iter()
                .max_by_key(|&(r, c)| (c, std::cmp::Reverse(r)))
                .map(|(r, _)| r)
        }
        let mut xs: Vec<i32> = Vec::new();
        let mut ys: Vec<i32> = Vec::new();
        for (_, n, x, y) in actual {
            if !owned(n) {
                xs.push(*x);
                ys.push(*y);
            }
        }
        if xs.len() < 3 {
            // 几乎全被收进围栏时自由图标太少，就退而用全部图标求众数
            xs = actual.iter().map(|(_, _, x, _)| *x).collect();
            ys = actual.iter().map(|(_, _, _, y)| *y).collect();
        }
        Some((mode_residue(&xs, cw)?, mode_residue(&ys, ch)?))
    }

    /// 离 pos 最近、未被占用、不压围栏、整格都在虚拟桌面内的桌面网格格子（返回图标左上角坐标）。
    /// `bounds` 为 (left, top, right, bottom)：多显示器并集（含副屏负坐标）。
    #[allow(clippy::too_many_arguments)]
    fn nearest_free_grid_cell(
        pos: (i32, i32),
        anchor: (i32, i32),
        cw: i32,
        ch: i32,
        occupied: &HashSet<(i32, i32)>,
        fences: &[FenceConfig],
        bounds: (i32, i32, i32, i32),
    ) -> Option<(i32, i32)> {
        let base = Self::grid_cell_of(pos, anchor, cw, ch);
        let mut best: Option<((i32, i32), i64)> = None;
        const R: i32 = 12;
        for dy in -R..=R {
            for dx in -R..=R {
                let (cx, cy) = (base.0 + dx, base.1 + dy);
                if occupied.contains(&(cx, cy)) {
                    continue;
                }
                let x0 = anchor.0 + cx * cw;
                let y0 = anchor.1 + cy * ch;
                if x0 < bounds.0 || y0 < bounds.1 || x0 + cw > bounds.2 || y0 + ch > bounds.3 {
                    continue;
                }
                let hits_fence = fences.iter().any(|f| {
                    x0 < f.x + f.w && x0 + cw > f.x && y0 < f.y + f.h && y0 + ch > f.y
                });
                if hits_fence {
                    continue;
                }
                let (ddx, ddy) = ((x0 - pos.0) as i64, (y0 - pos.1) as i64);
                let d = ddx * ddx + ddy * ddy;
                if best.map_or(true, |(_, bd)| d < bd) {
                    best = Some(((x0, y0), d));
                }
            }
        }
        best.map(|(p, _)| p)
    }

    /// 拖放结束后，把已落到桌面的**自由图标**吸附到最近的空闲网格格子。
    ///
    /// 接管期间为了能让围栏把图标摆到自己的格子上，Explorer 的「对齐到网格」必须关掉
    /// （实测只开它也会把非网格坐标弹回去），所以拖出/桌面内拖动后的网格对齐由这里代劳：
    /// 与 Fences 一致——拖出围栏的图标仍然整齐地落在桌面网格上，不会停在任意像素。
    pub(super) fn snap_dropped_free_icons(
        &self,
        drop: &IconDrop,
        actual: &[(i32, String, i32, i32)],
        moves: &mut Vec<(i32, i32, i32)>,
        overrides: &mut HashMap<String, (i32, i32)>,
    ) {
        let cw = self.cell_w.max(1);
        let ch = self.cell_h.max(1);
        let is_owned = |name: &str| {
            self.cfg
                .fences
                .iter()
                .any(|f| f.icons.iter().any(|n| n == name))
        };
        let Some(anchor) = Self::grid_anchor(actual, is_owned, cw, ch) else {
            return;
        };
        // 其它图标已经占住的格子
        let mut occupied: HashSet<(i32, i32)> = HashSet::new();
        for (_, name, x, y) in actual {
            if drop.names.iter().any(|d| d == name) {
                continue;
            }
            occupied.insert(Self::grid_cell_of((*x, *y), anchor, cw, ch));
        }
        let dbg = std::env::var_os("CORRAL_DEBUG").is_some();
        // 桌面范围 = 所有显示器并集（虚拟屏）；无显示器数据时退回主屏 0..screen
        let bounds = self.desktop_bounds();
        for name in &drop.names {
            // 落进围栏的图标归围栏格子管，不需要桌面网格
            if is_owned(name) {
                continue;
            }
            let Some(&(idx, _, sx, sy)) = actual.iter().find(|(_, n, _, _)| n == name) else {
                continue;
            };
            let Some((gx, gy)) =
                Self::nearest_free_grid_cell((sx, sy), anchor, cw, ch, &occupied, &self.cfg.fences, bounds)
            else {
                continue;
            };
            occupied.insert(Self::grid_cell_of((gx, gy), anchor, cw, ch));
            overrides.insert(name.clone(), (gx, gy));
            if (sx - gx).abs() > 2 || (sy - gy).abs() > 2 {
                moves.push((idx, gx, gy));
                if dbg {
                    eprintln!("[dbg] snap_free {name} ({sx},{sy}) -> ({gx},{gy})");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, Rule};
    use std::path::PathBuf;

    fn fence(id: u32, x: i32, y: i32, w: i32, h: i32, icons: &[&str]) -> FenceConfig {
        FenceConfig {
            id,
            title: format!("f{id}"),
            x,
            y,
            w,
            h,
            icons: icons.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    fn app_with(fences: Vec<FenceConfig>) -> App {
        let mut cfg = Config::default();
        cfg.fences = fences;
        let mut app = App::new(cfg, PathBuf::new(), None, None);
        // 测试进程无桌面：清空真实显示器快照，桌面范围退回测试里固定的主屏尺寸 a.screen
        app.monitors.clear();
        app
    }

    fn drop_of(names: &[&str], point: (i32, i32), over_desktop: bool) -> IconDrop {
        IconDrop {
            names: names.iter().map(|s| s.to_string()).collect(),
            point,
            over_desktop,
            target: DropTarget::Live,
        }
    }

    #[test]
    fn drop_free_icon_into_fence_adds_ownership() {
        let mut a = app_with(vec![fence(1, 100, 100, 300, 300, &[])]);
        let actual = vec![(0, "a.txt".to_string(), 10, 10)];
        assert!(a.apply_drop_ownership(&drop_of(&["a.txt"], (200, 200), true), &actual));
        assert_eq!(a.cfg.fences[0].icons, vec!["a.txt".to_string()]);
        // 复核拍重复调用必须幂等
        assert!(!a.apply_drop_ownership(&drop_of(&["a.txt"], (200, 200), true), &actual));
        assert_eq!(a.cfg.fences[0].icons.len(), 1);
    }

    #[test]
    fn drag_out_on_desktop_removes_ownership_when_icon_moved_out() {
        let mut a = app_with(vec![fence(1, 100, 100, 300, 300, &["a.txt"])]);
        // Explorer 把图标落到了桌面远处（中心在围栏外）
        let actual = vec![(0, "a.txt".to_string(), 900, 500)];
        assert!(a.apply_drop_ownership(&drop_of(&["a.txt"], (930, 550), true), &actual));
        assert!(a.cfg.fences[0].icons.is_empty());
    }

    #[test]
    fn copy_drag_to_other_app_keeps_ownership() {
        let mut a = app_with(vec![
            fence(1, 100, 100, 300, 300, &["a.txt"]),
            fence(2, 500, 100, 300, 300, &[]),
        ]);
        // 松手在别的程序窗口上（哪怕坐标压在围栏 2 上），图标实际仍在围栏 1 格子里 → 归属不动
        let actual = vec![(0, "a.txt".to_string(), 160, 150)];
        assert!(!a.apply_drop_ownership(&drop_of(&["a.txt"], (600, 200), false), &actual));
        assert_eq!(a.cfg.fences[0].icons, vec!["a.txt".to_string()]);
        assert!(a.cfg.fences[1].icons.is_empty());
    }

    #[test]
    fn release_outside_but_icon_still_inside_keeps_ownership() {
        // 取消的拖放 / 投放没生效：图标仍在原围栏可见范围内 → 不取消归属
        let mut a = app_with(vec![fence(1, 100, 100, 300, 300, &["a.txt"])]);
        let actual = vec![(0, "a.txt".to_string(), 160, 150)];
        assert!(!a.apply_drop_ownership(&drop_of(&["a.txt"], (900, 500), true), &actual));
        assert_eq!(a.cfg.fences[0].icons, vec!["a.txt".to_string()]);
    }

    #[test]
    fn drag_between_fences_transfers_ownership() {
        let mut a = app_with(vec![
            fence(1, 100, 100, 300, 300, &["a.txt"]),
            fence(2, 500, 100, 300, 300, &[]),
        ]);
        let actual = vec![(0, "a.txt".to_string(), 610, 150)];
        assert!(a.apply_drop_ownership(&drop_of(&["a.txt"], (620, 200), true), &actual));
        assert!(a.cfg.fences[0].icons.is_empty());
        assert_eq!(a.cfg.fences[1].icons, vec!["a.txt".to_string()]);
    }

    #[test]
    fn collapsed_fence_only_accepts_drop_on_visible_bar() {
        // 贴顶围栏初始折叠：可见区只有底部标题条（y 0..36）
        let mut a = app_with(vec![fence(1, 100, 0, 300, 300, &[])]);
        assert!(a.cfg.fences[0].collapsed);
        // 落在展开态的隐形区域（标题条下方）不算命中
        let actual = vec![(0, "a.txt".to_string(), 10, 10)];
        assert!(!a.apply_drop_ownership(&drop_of(&["a.txt"], (150, 200), true), &actual));
        assert!(a.cfg.fences[0].icons.is_empty());
        // 落在标题条上才收
        assert!(a.apply_drop_ownership(&drop_of(&["a.txt"], (150, 10), true), &actual));
        assert_eq!(a.cfg.fences[0].icons, vec!["a.txt".to_string()]);
    }

    #[test]
    fn internal_drop_reorders_icons_to_drop_cell() {
        let mut a = app_with(vec![fence(1, 100, 100, 388, 354, &["a", "b", "c"])]);
        let f = a.fence(1).unwrap().clone();
        let cells = a.icon_cell_positions(&f);
        let cw = a.fence_cell_w;
        let ch = a.fence_cell_h;
        // 把第一个拖到第三格中心 → 顺序变成 [b, c, a]
        let p = (cells[2].0 + cw / 2, cells[2].1 + ch / 2);
        let d = drop_of(&["a"], p, true);
        assert!(a.is_internal_reorder(&d));
        assert!(a.apply_internal_reorder(&d));
        assert_eq!(a.cfg.fences[0].icons, vec!["b", "c", "a"]);
        // 原地松手不变
        let p0 = (cells[0].0 + cw / 2, cells[0].1 + ch / 2);
        assert!(!a.apply_internal_reorder(&drop_of(&["b"], p0, true)));
        assert_eq!(a.cfg.fences[0].icons, vec!["b", "c", "a"]);
        // 把最后一个拖回第一格 → 顺序变成 [a, b, c]
        assert!(a.apply_internal_reorder(&drop_of(&["a"], p0, true)));
        assert_eq!(a.cfg.fences[0].icons, vec!["a", "b", "c"]);
    }

    #[test]
    fn external_drop_into_fence_is_not_treated_as_internal_reorder() {
        let mut a = app_with(vec![fence(1, 100, 100, 388, 354, &["a", "b"])]);
        let f = a.fence(1).unwrap().clone();
        let cells = a.icon_cell_positions(&f);
        let d = drop_of(&["x"], (cells[0].0 + 10, cells[0].1 + 10), true);
        assert!(!a.is_internal_reorder(&d));
        assert!(!a.apply_internal_reorder(&d));
        assert_eq!(a.cfg.fences[0].icons, vec!["a", "b"]);
    }

    #[test]
    fn dropped_free_icon_snaps_to_nearest_free_grid_cell() {
        let mut a = app_with(vec![]);
        a.cell_w = 76;
        a.cell_h = 100;
        a.screen = (1920, 1080);
        let drop = drop_of(&["a.txt"], (320, 340), true);
        let actual = vec![
            (0, "此电脑".to_string(), 14, 2),
            (1, "回收站".to_string(), 14, 102),
            (2, "AI 空间".to_string(), 90, 2),
            (3, "a.txt".to_string(), 288, 330),
        ];
        let mut moves = Vec::new();
        let mut ov = HashMap::new();
        a.snap_dropped_free_icons(&drop, &actual, &mut moves, &mut ov);
        assert_eq!(moves, vec![(3, 318, 302)]);
        assert_eq!(ov.get("a.txt"), Some(&(318, 302)));
    }

    #[test]
    fn snap_skips_occupied_grid_cell() {
        let mut a = app_with(vec![]);
        a.cell_w = 76;
        a.cell_h = 100;
        a.screen = (1920, 1080);
        let drop = drop_of(&["a.txt"], (320, 340), true);
        let actual = vec![
            (0, "此电脑".to_string(), 14, 2),
            (1, "回收站".to_string(), 14, 102),
            (2, "AI 空间".to_string(), 90, 2),
            (3, "b.txt".to_string(), 318, 302), // 目标格子已被别的图标占住
            (4, "a.txt".to_string(), 288, 330),
        ];
        let mut moves = Vec::new();
        let mut ov = HashMap::new();
        a.snap_dropped_free_icons(&drop, &actual, &mut moves, &mut ov);
        assert_eq!(moves, vec![(4, 242, 302)]);
    }

    #[test]
    fn snap_skips_cells_inside_fences() {
        let mut a = app_with(vec![fence(1, 318, 302, 76, 100, &[])]);
        a.cell_w = 76;
        a.cell_h = 100;
        a.screen = (1920, 1080);
        let drop = drop_of(&["a.txt"], (320, 340), true);
        let actual = vec![
            (0, "此电脑".to_string(), 14, 2),
            (1, "回收站".to_string(), 14, 102),
            (2, "AI 空间".to_string(), 90, 2),
            (3, "a.txt".to_string(), 288, 330),
        ];
        let mut moves = Vec::new();
        let mut ov = HashMap::new();
        a.snap_dropped_free_icons(&drop, &actual, &mut moves, &mut ov);
        assert_eq!(moves, vec![(3, 242, 302)]);
    }

    #[test]
    fn owned_icon_dropped_into_fence_is_not_snapped_to_desktop_grid() {
        let mut a = app_with(vec![fence(1, 100, 100, 300, 300, &[])]);
        // 先走归属判定：落在围栏里 → 收编
        let drop = drop_of(&["a.txt"], (200, 200), true);
        let actual = vec![
            (0, "此电脑".to_string(), 14, 2),
            (1, "回收站".to_string(), 14, 102),
            (2, "AI 空间".to_string(), 90, 2),
            (3, "a.txt".to_string(), 200, 200),
        ];
        assert!(a.apply_drop_ownership(&drop, &actual));
        let mut moves = Vec::new();
        let mut ov = HashMap::new();
        a.snap_dropped_free_icons(&drop, &actual, &mut moves, &mut ov);
        assert!(moves.is_empty(), "已归属围栏的图标不应再吸附桌面网格");
    }

    #[test]
    fn manual_drop_outside_fences_is_not_reclassified_by_rules() {
        let mut a = app_with(vec![fence(1, 100, 100, 300, 300, &[])]);
        a.cfg.rules.push(Rule { fence_id: 1, pattern: "*.txt".to_string() });
        let actual = vec![(0, "a.txt".to_string(), 800, 600)];
        assert!(!a.apply_drop_ownership(&drop_of(&["a.txt"], (820, 620), true), &actual));
        assert!(a.cfg.fences[0].icons.is_empty());
    }

    #[test]
    fn opening_fence_accepts_drop_below_current_animation_height() {
        // 拖拽悬停把贴顶围栏展开的过程中（collapsed=false，动画还在半途），
        // 落点判定按展开后的目标高度，不会把下方格子判成围栏外
        let mut a = app_with(vec![fence(1, 100, 0, 300, 300, &[])]);
        a.cfg.fences[0].collapsed = false;
        a.cfg.fences[0].y = 0;
        let f = a.cfg.fences[0].clone();
        a.rollup_anims.insert(
            1,
            RollAnim { from: TITLE_H, to: 300, start: std::time::Instant::now(), dur_ms: 270 },
        );
        assert!(a.visible_h(&a.cfg.fences[0]) < 250, "测试前提：动画刚开始时实时高度还很小");
        assert_eq!(a.drop_target_at(250, 250), Some(0), "展开动画中途仍应能落进下方格子");
        assert_eq!(a.drop_target_at(250, f.y + 300 + 10), None, "超出目标高度之外不算命中");
    }

    #[test]
    fn snapshot_drop_target_survives_later_collapse_and_mouse_leave() {
        // 松手瞬间锁定的目标围栏：之后指针移开、围栏卷起也不影响延迟落位判定
        let mut a = app_with(vec![fence(1, 100, 0, 300, 300, &[])]);
        a.cfg.fences[0].collapsed = false;
        let mut d = drop_of(&["a.txt"], (250, 200), true);
        d.target = DropTarget::Snapshot(Some(1));
        // 松手后指针移开：围栏重新折叠成标题条
        a.cfg.fences[0].collapsed = true;
        assert_eq!(a.drop_target_at(250, 200), None, "测试前提：折叠后实时判定已落不进去");
        let actual = vec![(0, "a.txt".to_string(), 200, 200)];
        assert!(a.apply_drop_ownership(&d, &actual));
        assert_eq!(a.cfg.fences[0].icons, vec!["a.txt".to_string()]);
    }

    #[test]
    fn snapshot_without_target_does_not_assign_even_if_point_is_inside() {
        // 松手瞬间没落在围栏上（例如松手后又移进/变化）：快照为 None 时不得按坐标误收
        let mut a = app_with(vec![fence(1, 100, 100, 300, 300, &[])]);
        let mut d = drop_of(&["a.txt"], (200, 200), true);
        d.target = DropTarget::Snapshot(None);
        let actual = vec![(0, "a.txt".to_string(), 10, 10)];
        assert!(!a.apply_drop_ownership(&d, &actual));
        assert!(a.cfg.fences[0].icons.is_empty());
    }

    #[test]
    fn snapshot_target_is_ignored_when_released_off_desktop_context() {
        // 松手在别的程序窗口上（over_desktop=false）：即使快照有目标也不能改归属
        let mut a = app_with(vec![fence(1, 100, 100, 300, 300, &["a.txt"])]);
        let mut d = drop_of(&["a.txt"], (200, 200), false);
        d.target = DropTarget::Snapshot(Some(1));
        let actual = vec![(0, "a.txt".to_string(), 160, 120)];
        assert!(!a.apply_drop_ownership(&d, &actual));
        assert_eq!(a.cfg.fences[0].icons, vec!["a.txt".to_string()]);
    }
}
