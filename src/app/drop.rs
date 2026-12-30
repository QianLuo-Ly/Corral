//! 图标拖放归属判定与自由图标的桌面网格吸附。
//!
//! 拖放归属：按下时锁定被拖图标（含多选整组），
//! 松手后只按松手点与图标真实位置改归属；归属变了再由 `sync` 把图标摆回围栏格子。

use super::*;

/// 桌面系统虚拟图标：不是公共/用户桌面目录里的文件，按名称排序时 Explorer 固定排在最前。
fn is_system_icon_name(name: &str) -> bool {
    matches!(
        name,
        "此电脑" | "回收站" | "控制面板" | "网络" | "用户的文件"
            | "This PC" | "Recycle Bin" | "Control Panel" | "Network" | "User's Files"
    )
}

/// 桌面回收站图标名（中英系统语言）：松手压在它上面视为拖入回收站。
pub(crate) fn is_recycle_bin_name(name: &str) -> bool {
    matches!(name, "回收站" | "Recycle Bin")
}

/// 自由图标排序比较器：系统虚拟图标在最前，组内同样按名称排（`StrCmpLogicalW`，
/// 中文拼音序 此电脑 < 回收站）；其余与 Explorer「按名称」一致（数字自然序、中文按拼音、英文在前）。
/// **绝不能按 ListView 项索引排**：桌面是「系统项 + 公共桌面 + 用户桌面」合并视图，
/// 项索引只是各来源目录内部的枚举顺序（公共桌面整组在前、用户桌面整组在后），
/// 按它排会把 Corral / geek.exe 排到微信后面；系统项之间若返回 Equal 靠稳定排序，
/// 也会沿用桌面默认的「回收站、此电脑」枚举序，导致回收站永远压在左上角第一格。
pub(crate) fn free_icon_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    match (is_system_icon_name(a), is_system_icon_name(b)) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => super::sort::name_cmp(a, b),
    }
}

impl App {
    /// 松手点是否压在回收站图标上（拖入回收站）。`pressed` 是按下时锁定的被拖图标名（可缺省）：
    /// - 拖的就是回收站自己不算删除；
    /// - 松手点在某个围栏内时，只有该围栏确实拥有回收站（回收站被收编成围栏图标）才算命中；
    ///   面板盖住了桌面上的回收站（未归属该围栏）时用户看到的是围栏，按放进围栏处理，不能误删。
    pub fn drop_on_recycle_bin(&self, pt: (i32, i32), pressed: Option<&str>) -> bool {
        if pressed.is_some_and(is_recycle_bin_name) {
            return false;
        }
        let Some(hit) = self.icon_cached_at(pt.0, pt.1) else { return false };
        if !is_recycle_bin_name(hit) {
            return false;
        }
        match self.drop_target_at(pt.0, pt.1) {
            Some(i) => self.cfg.fences[i].icons.iter().any(|n| n == hit),
            None => true,
        }
    }

    /// 图标拖放归属判定。纯状态变更，不碰桌面。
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
        // 拖向回收站：图标马上被 Explorer 删除，不按松手点改归属（删除确认后由缺失清理收走）
        if drop.to_recycle_bin {
            return false;
        }
        let target = self.drop_target_index(drop);
        let vw = super::appearance::icon_visual_w(self.cell_w);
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
                    } else if drop.over_desktop && target.is_none() {
                        let still_inside = actual
                            .iter()
                            .find(|(_, n, _, _)| n == name)
                            .map(|&(_, _, ax, ay)| {
                                let (cx, cy) = super::appearance::icon_center(ax, ay, vw);
                                self.point_in_fence_visible(&self.cfg.fences[idx], cx, cy)
                            })
                            .unwrap_or(false);
                        if !still_inside {
                            self.cfg.fences[idx].icons.retain(|n| n != name);
                            changed = true;
                        }
                    }
                }
                None => {
                    if let Some(t) = target {
                        if !self.cfg.fences[t].icons.contains(name) {
                            self.cfg.fences[t].icons.push(name.clone());
                        }
                        changed = true;
                    }
                }
            }
        }
        changed
    }

    /// 拖放松手瞬间的乐观归属：图标落在围栏上时先把归属写进内存，并把它计入待确认集合，
    /// 让钩子立刻把它留在面板之上（`keep`），不必等 130ms 落位等待结束才露面。
    /// 否则松手后图标先被面板整块盖住、延迟一拍才重新出现再滑向格子，表现为「闪一下 + 顿一下」。
    /// 只做与 `apply_drop_ownership` 相同的归属变更（追加到目标围栏末尾），不调整顺序、不落盘；
    /// 完整同步到达后照常做归属判定与排位。返回是否有图标被预认领。
    pub fn preclaim_drop(&mut self, drop: &IconDrop) -> bool {
        if drop.names.is_empty() || !drop.over_desktop || drop.to_recycle_bin {
            return false;
        }
        let Some(t) = self.drop_target_index(drop) else { return false };
        let target_id = self.cfg.fences[t].id;
        // 全部图标本来就属于目标围栏 = 围栏内调整顺序，走正常的排序链路，不做预认领
        if drop.names.iter().all(|n| self.cfg.fences[t].icons.iter().any(|x| x == n)) {
            return false;
        }
        let mut claimed = false;
        for name in &drop.names {
            // 只认当前桌面列表里认得的图标：ListView 索引已知才能进 keep
            if !self.icon_indices.contains_key(name) {
                continue;
            }
            let owner = self.cfg.fences.iter().position(|f| f.icons.iter().any(|n| n == name));
            if let Some(idx) = owner
                && self.cfg.fences[idx].id != target_id
            {
                self.cfg.fences[idx].icons.retain(|n| n != name);
            }
            if owner.is_none_or(|idx| self.cfg.fences[idx].id != target_id) {
                let f = &mut self.cfg.fences[t];
                if !f.icons.iter().any(|n| n == name) {
                    f.icons.push(name.clone());
                }
            }
            self.preclaimed.insert(name.clone());
            // 预认领期间图标实际位置就是松手点：脏区按它标，write_shared 也不拿旧格子校验位置
            if let Some(&pos) = self.icon_screen_idx.get(name) {
                self.icon_screen[pos].1 = drop.point.0;
                self.icon_screen[pos].2 = drop.point.1;
            } else {
                self.icon_screen.push((name.clone(), drop.point.0, drop.point.1));
                self.rebuild_icon_screen_index();
            }
            claimed = true;
        }
        claimed
    }

    /// 这次拖放是不是「围栏内调整图标顺序」（松手点在同一围栏里，且被拖图标都归属于它）。
    /// 平台层据此缩短落位等待：自家的排序动画要尽快接上，不能停在 Explorer 把图标
    /// 压在目标格上的过渡画面里反复闪。
    pub fn is_internal_reorder(&self, drop: &IconDrop) -> bool {
        if drop.names.is_empty() || drop.to_recycle_bin {
            return false;
        }
        let Some(t) = self.drop_target_index(drop) else {
            return false;
        };
        let f = &self.cfg.fences[t];
        f.icons.len() > 1 && drop.names.iter().all(|n| f.icons.iter().any(|x| x == n))
    }

    /// 围栏内拖动图标调整排列顺序：松手点换算成目标格子下标，
    /// 被拖图标（含多选整组）从原位置取出后插到该下标处，其余图标顺次让位。
    /// 返回配置是否变化。跨围栏 / 拖出围栏的归属由 `apply_drop_ownership` 处理，
    /// 这里只对已经归属目标围栏的图标排序；松手点在自己原来的格子上时顺序不变。
    pub(super) fn apply_internal_reorder(&mut self, drop: &IconDrop) -> bool {
        if drop.names.is_empty() || drop.to_recycle_bin {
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

    /// 桌面图标网格锚点：
    /// - 横向是原生列原点 = 格中心 - 图标中心偏移（100% DPI 下 76/2 - 24 = 14），
    ///   不能从当前图标坐标反推：图标一偏离原生网格（例如被人为挪过）就会把错误位置当成新网格；
    /// - 纵向取图标坐标对步进取余的众数（原生 100% DPI 下是 y=2，随图标大小/主题/DPI 变化）。
    pub(super) fn grid_anchor<F: Fn(&str) -> bool>(
        &self,
        actual: &[(i32, String, i32, i32)],
        owned: F,
        cw: i32,
        ch: i32,
    ) -> Option<(i32, i32)> {
        let cw = cw.max(1);
        let ch = ch.max(1);
        let mut ys: Vec<i32> = Vec::new();
        for (_, n, _, y) in actual {
            if !owned(n) {
                ys.push(*y);
            }
        }
        if ys.len() < 3 {
            // 几乎全被收进围栏时自由图标太少，就退而用全部图标求众数
            ys = actual.iter().map(|(_, _, _, y)| *y).collect();
        }
        if ys.is_empty() {
            return None;
        }
        let mut cnt: HashMap<i32, usize> = HashMap::new();
        for y in &ys {
            *cnt.entry(y.rem_euclid(ch)).or_insert(0) += 1;
        }
        let ay = cnt
            .into_iter()
            .max_by_key(|&(r, c)| (c, std::cmp::Reverse(r)))
            .map(|(r, _)| r)?;
        let (bl, _, _, _) = self.desktop_bounds();
        let vw = super::appearance::icon_visual_w(cw);
        let ax = bl + cw / 2 - super::appearance::icon_center_offset(vw);
        Some((ax, ay))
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
                if best.is_none_or(|(_, bd)| d < bd) {
                    best = Some(((x0, y0), d));
                }
            }
        }
        best.map(|(p, _)| p)
    }

    /// 把未归属围栏的自由图标按**列优先（纵向）**依次填进桌面空网格：
    /// 从上到下填满第一列，再换下一列，跳过围栏覆盖区与任务栏。
    ///
    /// 触发场景：Corral 接管、拖放改归属、拖动围栏松手，以及用户右键用 Explorer 原生
    /// 「排序方式」后 `sync_icons` 把归属图标搬回围栏。
    ///
    /// 顺序用与 Explorer 一致的全局名称排序（系统图标最前 + `StrCmpLogicalW`），
    /// 不再沿用 ListView 项索引：桌面合并视图里的项索引只是「公共桌面整组 → 用户桌面整组」
    /// 的目录枚举顺序，不是全局名称序。
    pub(super) fn reflow_free_icons(
        &mut self,
        actual: &[(i32, String, i32, i32)],
        owned_expected: &HashMap<String, (i32, i32)>,
        moves: &mut Vec<(i32, i32, i32)>,
        overrides: &mut HashMap<String, (i32, i32)>,
    ) {
        let cw = self.cell_w.max(1);
        let ch = self.cell_h.max(1);
        let mut free: Vec<(i32, String, i32, i32)> = actual
            .iter()
            .filter(|(_, n, _, _)| !owned_expected.contains_key(n.as_str()) && !self.recycling.contains_key(n.as_str()))
            .cloned()
            .collect();
        if free.is_empty() {
            return;
        }
        free.sort_by(|a, b| free_icon_cmp(&a.1, &b.1));
        let Some(anchor) = self.grid_anchor(
            actual,
            |n| owned_expected.contains_key(n) || self.recycling.contains_key(n),
            cw,
            ch,
        ) else {
            return;
        };
        self.free_anchor = Some(anchor);
        let names: Vec<&str> = free.iter().map(|(_, n, _, _)| n.as_str()).collect();
        let slots = self.free_icon_slots(&names, anchor, cw, ch);
        for ((idx, name, sx, sy), &(gx, gy)) in free.iter().zip(slots.iter()) {
            overrides.insert(name.clone(), (gx, gy));
            if (sx - gx).abs() > 2 || (sy - gy).abs() > 2 {
                moves.push((*idx, gx, gy));
            }
        }
    }

    /// 按列优先（纵向）给 `names` 依次分配桌面空闲网格坐标，跳过围栏覆盖区与任务栏。
    /// 返回与 `names` 一一对应的目标格；空间不足时长度可能更短。
    pub(super) fn free_icon_slots(
        &self,
        names: &[&str],
        anchor: (i32, i32),
        cw: i32,
        ch: i32,
    ) -> Vec<(i32, i32)> {
        let (bl, bt, br, bb) = self.desktop_bounds();
        let x0 = bl + (anchor.0 - bl).rem_euclid(cw);
        let y0 = bt + (anchor.1 - bt).rem_euclid(ch);
        let cols = ((br - x0) / cw).max(1) as usize;
        let rows = ((bb - y0) / ch).max(1) as usize;
        let hits_fence = |x: i32, y: i32| {
            self.cfg.fences.iter().any(|f| {
                x < f.x + f.w && x + cw > f.x && y < f.y + f.h && y + ch > f.y
            })
        };
        let mut out = Vec::with_capacity(names.len());
        let mut start_cell = 0usize;
        for _ in names {
            let mut chosen = None;
            for cell in start_cell..cols.saturating_mul(rows) {
                let col = (cell / rows) as i32;
                let row = (cell % rows) as i32;
                let x = x0 + col * cw;
                let y = y0 + row * ch;
                if x < bl || y < bt || x + cw > br || y + ch > bb || hits_fence(x, y) {
                    continue;
                }
                // 逐格按所在显示器工作区判断：图标不会排进任务栏 / 多显示器缝隙
                let (wl, wt, wr, wb) = self.work_for_rect_xywh(x, y, cw, ch);
                if x < wl || y < wt || x + cw > wr || y + ch > wb {
                    continue;
                }
                chosen = Some((cell, x, y));
                break;
            }
            let Some((cell, gx, gy)) = chosen else { break };
            start_cell = cell + 1;
            out.push((gx, gy));
        }
        out
    }

    /// 拖放结束后，把已落到桌面的**自由图标**吸附到最近的空闲网格格子。
    ///
    /// 接管期间为了能让围栏把图标摆到自己的格子上，Explorer 的「对齐到网格」必须关掉
    /// （实测只开它也会把非网格坐标弹回去），所以拖出/桌面内拖动后的网格对齐由这里代劳：
    /// 拖出围栏的图标仍然整齐地落在桌面网格上，不会停在任意像素。
    pub(super) fn snap_dropped_free_icons(
        &self,
        drop: &IconDrop,
        actual: &[(i32, String, i32, i32)],
        moves: &mut Vec<(i32, i32, i32)>,
        overrides: &mut HashMap<String, (i32, i32)>,
    ) {
        if drop.to_recycle_bin {
            return;
        }
        let cw = self.cell_w.max(1);
        let ch = self.cell_h.max(1);
        let is_owned = |name: &str| {
            self.cfg
                .fences
                .iter()
                .any(|f| f.icons.iter().any(|n| n == name))
        };
        let Some(anchor) = self.grid_anchor(actual, is_owned, cw, ch) else {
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
        // 桌面范围 = 所有显示器并集（虚拟屏）；无显示器数据时退回主屏 0..screen
        let bounds = self.desktop_bounds();
        for name in &drop.names {
            // 落进围栏的图标归围栏格子管，不需要桌面网格
            if is_owned(name) {
                continue;
            }
            // 正等待删除的回收站图标（例如取消删除前）不参与吸附
            if self.recycling.contains_key(name) {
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
        let cfg = Config { fences, ..Default::default() };
        let mut app = App::new(cfg, PathBuf::new(), None, None, crate::app::test_util::test_env());
        // 测试进程无桌面：清空真实显示器快照，桌面范围退回测试里固定的主屏尺寸 a.screen
        app.monitors.clear();
        app
    }

    fn drop_of(names: &[&str], point: (i32, i32), over_desktop: bool) -> IconDrop {
        IconDrop {
            names: names.iter().map(|s| s.to_string()).collect(),
            point,
            over_desktop,
            to_recycle_bin: false,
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
    fn reflow_free_icons_fills_column_top_to_bottom_in_explorer_order() {
        let mut a = app_with(vec![]);
        a.cell_w = 76;
        a.cell_h = 100;
        a.screen = (228, 300);
        a.work_area = (0, 0, 228, 300);
        // 构造一个与 ListView 项索引顺序不同的输入：必须按全局名称序（a..e）排，索引顺序被忽略
        let actual = vec![
            (0, "b".to_string(), 0, 200),
            (1, "e".to_string(), 76, 100),
            (2, "a".to_string(), 0, 0),
            (3, "d".to_string(), 152, 100),
            (4, "c".to_string(), 76, 0),
        ];
        let mut moves = Vec::new();
        let mut ov = HashMap::new();
        a.reflow_free_icons(&actual, &HashMap::new(), &mut moves, &mut ov);
        // 原生网格原点 (14,0)，列优先从上到下 a/b/c，再第二列 d/e
        let expected = [
            ("a", (14, 0)), ("b", (14, 100)), ("c", (14, 200)),
            ("d", (90, 0)), ("e", (90, 100)),
        ];
        for (name, pos) in expected {
            assert_eq!(ov.get(name), Some(&pos), "{name} 应纵向落在 {pos:?}");
        }
        assert_eq!(moves.len(), 5);
    }

    #[test]
    fn reflow_free_icons_places_single_new_icon() {
        let mut a = app_with(vec![]);
        a.cell_w = 76;
        a.cell_h = 100;
        a.screen = (228, 300);
        a.work_area = (0, 0, 228, 300);
        // 桌面上只剩一颗自由图标（比如新拷贝进来的文件）：也要排回首格，不能停在 Explorer 随手丢的位置
        let actual = vec![(0, "新建文件夹".to_string(), 500, 300)];
        let mut moves = Vec::new();
        let mut ov = HashMap::new();
        a.reflow_free_icons(&actual, &HashMap::new(), &mut moves, &mut ov);
        assert_eq!(ov.get("新建文件夹"), Some(&(14, 0)));
        assert_eq!(moves, vec![(0, 14, 0)]);
    }

    #[test]
    fn reflow_free_icons_keeps_system_icons_first_and_sorts_globally_by_name() {
        let mut a = app_with(vec![]);
        a.cell_w = 76;
        a.cell_h = 100;
        a.screen = (228, 500);
        a.work_area = (0, 0, 228, 500);
        // 真实桌面：此电脑 / 回收站是系统虚拟项；桌面默认布局里回收站排在前面，ListView 项索引
        // 里也常是回收站在前。公共桌面整组排在用户桌面整组前面（ListView 项索引），
        // 但「按名称排序」必须把所有自由图标合并后按名称排：系统项最前（组内名称序
        // 此电脑 < 回收站），随后 2026... < AI 空间 < Argus
        let actual = vec![
            (0, "回收站".to_string(), 90, 102),
            (1, "此电脑".to_string(), 14, 702),
            (2, "AI 空间".to_string(), 14, 2),
            (3, "Argus".to_string(), 14, 102),
            (4, "2026年度工作总结-刘煜.docx".to_string(), 1086, 10),
        ];
        let mut moves = Vec::new();
        let mut ov = HashMap::new();
        a.reflow_free_icons(&actual, &HashMap::new(), &mut moves, &mut ov);
        // 网格原点保持原生 (14,2)，与原桌面位置一致
        assert_eq!(ov.get("此电脑"), Some(&(14, 2)), "系统图标应留在最左上角");
        assert_eq!(ov.get("回收站"), Some(&(14, 102)));
        assert_eq!(ov.get("2026年度工作总结-刘煜.docx"), Some(&(14, 202)));
        assert_eq!(ov.get("AI 空间"), Some(&(14, 302)));
        assert_eq!(ov.get("Argus"), Some(&(90, 2)), "第五项换到第二列顶部");
    }

    #[test]
    fn reflow_free_icons_sorts_public_and_user_desktop_together() {
        // 公共桌面项（微信、Corral 等）在 ListView 里整组排在用户桌面项（Corral、geek、抖音）之前；
        // 全局名称排序后 Corral 应在 AI 空间 / Argus 之后、Microsoft Edge 之前，而不是被挤到微信后面
        let mut a = app_with(vec![]);
        a.cell_w = 76;
        a.cell_h = 100;
        a.screen = (228, 600);
        a.work_area = (0, 0, 228, 600);
        let actual = vec![
            (0, "微信".to_string(), 14, 0),
            (1, "AI 空间".to_string(), 14, 200),
            (2, "Corral".to_string(), 14, 100),
            (3, "geek.exe - 快捷方式".to_string(), 14, 300),
            (4, "抖音".to_string(), 14, 400),
        ];
        let mut moves = Vec::new();
        let mut ov = HashMap::new();
        a.reflow_free_icons(&actual, &HashMap::new(), &mut moves, &mut ov);
        let expected = [
            ("AI 空间", (14, 0)),
            ("Corral", (14, 100)),
            ("geek.exe - 快捷方式", (14, 200)),
            ("抖音", (14, 300)),
            ("微信", (14, 400)),
        ];
        for (name, pos) in expected {
            assert_eq!(ov.get(name), Some(&pos), "{name} 应按名称落在 {pos:?}");
        }
    }

    #[test]
    fn reflow_free_icons_skips_fence_cells_and_taskbar() {
        let mut a = app_with(vec![]);
        // 绕过启动防重叠校正，精确控制围栏几何（200×140，压住首两行）
        a.cfg.fences.push(fence(1, 0, 0, 200, 140, &[]));
        a.cell_w = 76;
        a.cell_h = 100;
        a.screen = (380, 500);
        a.work_area = (0, 0, 380, 400); // 底行 y=400..500 是任务栏
        let actual = vec![
            (0, "a".to_string(), 152, 100),
            (1, "b".to_string(), 76, 200),
            (2, "c".to_string(), 0, 0),
        ];
        let mut moves = Vec::new();
        let mut ov = HashMap::new();
        a.reflow_free_icons(&actual, &HashMap::new(), &mut moves, &mut ov);
        // 列优先：(14,0)/(14,100) 被围栏占，(14,400) 被任务栏挡 → a/b 落在 (14,200)/(14,300)，c 换到第二列 (90,200)
        assert_eq!(ov.get("a"), Some(&(14, 200)));
        assert_eq!(ov.get("b"), Some(&(14, 300)));
        assert_eq!(ov.get("c"), Some(&(90, 200)));
    }

    #[test]
    fn recycle_bin_drop_skips_ownership_snap_and_reorder() {
        let mut a = app_with(vec![fence(1, 100, 100, 300, 300, &["a.txt", "b.txt"])]);
        let f = a.fence(1).unwrap().clone();
        let cells = a.icon_cell_positions(&f);
        let cw = a.fence_cell_w;
        let ch = a.fence_cell_h;
        let mut d = drop_of(&["a.txt"], (cells[1].0 + cw / 2, cells[1].1 + ch / 2), true);
        d.to_recycle_bin = true;
        let actual = vec![(0, "a.txt".to_string(), 160, 150), (1, "b.txt".to_string(), 220, 150)];
        assert!(!a.apply_drop_ownership(&d, &actual), "拖入回收站不改归属（删除后由缺失清理收走）");
        assert_eq!(a.cfg.fences[0].icons, vec!["a.txt".to_string(), "b.txt".to_string()]);
        assert!(!a.preclaim_drop(&d));
        assert!(!a.is_internal_reorder(&d));
        assert!(!a.apply_internal_reorder(&d));
        // 自由图标拖到回收站也不吸附回桌面网格
        let actual2 = vec![(0, "x".to_string(), 14, 110)];
        let mut d2 = drop_of(&["x"], (30, 140), true);
        d2.to_recycle_bin = true;
        let mut moves = Vec::new();
        let mut ov = HashMap::new();
        a.snap_dropped_free_icons(&d2, &actual2, &mut moves, &mut ov);
        assert!(moves.is_empty());
        assert!(ov.is_empty());
    }

    #[test]
    fn reflow_free_icons_excludes_icons_pending_recycle() {
        let mut a = app_with(vec![]);
        a.cell_w = 76;
        a.cell_h = 100;
        a.screen = (228, 300);
        a.work_area = (0, 0, 228, 300);
        a.recycling.insert("b".to_string(), Instant::now() + std::time::Duration::from_secs(4));
        let actual = vec![
            (0, "a".to_string(), 14, 0),
            (1, "b".to_string(), 14, 100),
            (2, "c".to_string(), 14, 200),
        ];
        let mut moves = Vec::new();
        let mut ov = HashMap::new();
        a.reflow_free_icons(&actual, &HashMap::new(), &mut moves, &mut ov);
        assert_eq!(ov.get("a"), Some(&(14, 0)));
        assert_eq!(ov.get("c"), Some(&(14, 100)), "等待删除的图标不占槽位，后面的照常顺次补位");
        assert!(!ov.contains_key("b"), "等待删除的图标不参与补位");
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

    #[test]
    fn recycle_bin_drop_detection_requires_visible_recycle_target() {
        let mut a = app_with(vec![fence(1, 900, 900, 300, 300, &[])]);
        a.cell_w = 76;
        a.cell_h = 100;
        a.icon_screen = vec![
            ("回收站".to_string(), 14, 102),
            ("a.txt".to_string(), 14, 2),
        ];
        a.rebuild_icon_screen_index();
        // 桌面自由区域的回收站：命中
        assert!(a.drop_on_recycle_bin((24, 132), Some("a.txt")));
        // 拖的是回收站自己：不算删除
        assert!(!a.drop_on_recycle_bin((24, 132), Some("回收站")));
        // 普通空白处：不命中
        assert!(!a.drop_on_recycle_bin((500, 500), Some("a.txt")));

        // 围栏面板盖住回收站位置但没拥有它：掉进围栏不算回收站
        a.cfg.fences[0].x = 0;
        a.cfg.fences[0].y = 100;
        assert!(!a.drop_on_recycle_bin((24, 132), Some("a.txt")));
        // 回收站被该围栏收编：同一点才是拖入回收站
        a.cfg.fences[0].icons.push("回收站".to_string());
        assert!(a.drop_on_recycle_bin((24, 132), Some("a.txt")));
    }
}
