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
mod tests;
