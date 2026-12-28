use super::*;

/// 贴顶围栏展开 / 收起动画时长（毫秒），ease-in-out
pub const ROLLUP_OPEN_MS: u64 = 270;
pub const ROLLUP_CLOSE_MS: u64 = 280;
/// 拖动图标时卷折条下方的额外感应缓冲（像素）：指针停在卷折条上或刚越过条下沿一点就展开，
/// 方便把图标直接拖进围栏格子。
pub const DRAG_ROLLUP_BAND: i32 = 24;

/// 纯逻辑：选出「当前悬停 / 被拖入」的贴顶围栏 id（`0` = 不在任何贴顶围栏上）。
///
/// - `fences` 保持配置顺序（越靠后越在上层，与 `hit_test` 的层叠顺序一致）；
/// - `pt` 为屏幕坐标，`pad` 为悬停外扩像素，`eligible` 过滤不参与命中的围栏（如速隐隐藏项）；
/// - `drag` = 正在按住左键拖动图标：折叠态的卷折条底部额外放宽 `DRAG_ROLLUP_BAND`，
///   让指针带着被拖图标靠近卷折条时就触发展开；
/// - 判定区用 `display_h()`（折叠 = TITLE_H，展开 = f.h）而不是动画实时高度：两态外扩一致，
///   展开后判定区只大不小，不会出现「展开 → 判定区缩小 → 判为离开 → 折叠 → 再展开」的抖动；
///   拖动缓冲带同样是展开区的子集，展开后不会来回振荡；
/// - 先精确命中（不带外扩）再退化到带 `pad` 外扩：并排贴顶的围栏外扩区会互相重叠，
///   带 pad 直接找会把光标在 A 边缘（仍在 B 的 pad 内）误判成悬停 B，导致 A 收 B 开。
pub fn pick_rollup_target(
    fences: &[FenceConfig],
    pt: (i32, i32),
    pad: i32,
    drag: bool,
    eligible: impl Fn(&FenceConfig) -> bool,
) -> u32 {
    let band = if drag { DRAG_ROLLUP_BAND } else { 0 };
    let inside = |f: &FenceConfig, p: i32| {
        let h = f.display_h() + if f.collapsed { band } else { 0 };
        pt.0 >= f.x - p && pt.0 < f.x + f.w + p && pt.1 >= f.y - p && pt.1 < f.y + h + p
    };
    fences
        .iter()
        .rev()
        .filter(|f| eligible(f) && f.is_edge_top())
        .find(|f| inside(f, 0))
        .or_else(|| {
            fences
                .iter()
                .rev()
                .filter(|f| eligible(f) && f.is_edge_top())
                .find(|f| inside(f, pad))
        })
        .map(|f| f.id)
        .unwrap_or(0)
}

impl App {
    /// 贴顶围栏是否处于卷起状态（只由运行时悬停决定，不写进配置）
    pub fn is_edge_top(f: &FenceConfig) -> bool {
        f.is_edge_top()
    }

    /// 围栏当前需要被面板盖住的图标区域（屏幕矩形 x, y, w, h 列表）。
    ///
    /// 面板只留可见高度 `vis_h`，标题带占 `TITLE_H`：
    /// - 标题栏在底部（贴顶自动 / 强制底部）：图标从面板顶端排、标题条在底部
    ///   `[vis_h-TITLE_H, vis_h]`，图标只能画在 `[0, vis_h-TITLE_H]` 内，隐藏区为
    ///   `[vis_h-TITLE_H, f.h]`；
    /// - 标题栏在顶部（普通围栏 / 强制顶部）：可见内容区是 `[TITLE_H, vis_h)`，图标位于
    ///   内容区（不会落在标题带里），隐藏区为 `[vis_h, f.h]`——完全展开时为空，手动卷起
    ///   （collapsed 且 vis_h=TITLE_H）时整块内容区都被隐藏。
    ///
    /// 溢出滚动时滚出可见区的行停放在围栏左上角，不列入绘制 keep 集合（由面板可见区盖住），
    /// 所以这里只返回卷帘/折叠相关矩区，避免与可见行格子重叠误裁。
    /// 绘制裁剪（DLL）、点击数命中（`icon_hit_cached`）共用这一份矩区，避免两边算法漂移。
    /// 单块版（点击命中热路径用：不分配 Vec）；语义见 `icon_hidden_rects`
    pub fn icon_hidden_rect(&self, f: &FenceConfig) -> Option<(i32, i32, i32, i32)> {
        // 非当前页围栏整体隐藏：返回覆盖整个围栏（图标格 + 标签余量）的隐藏矩形；
        // 绘制钩子路径用 keep 标志位逐项隐藏，这里主要给 region 降级路径与几何测试使用。
        if self.fence_page_hidden(f) {
            return Some(self.page_hidden_rect(f));
        }
        // Tab 组非激活成员：图标已停放到虚拟桌面之外，不需要（也不能）用整块 hidden 矩形——
        // 组内成员共享同一矩形，加矩形会把激活成员的图标一并裁掉
        if self.fence_tab_hidden(f) {
            return None;
        }
        if f.icons.is_empty() {
            return None;
        }
        let vis_h = self.visible_h(f).clamp(TITLE_H, f.h);
        if vis_h >= f.h {
            return None;
        }
        if f.titlebar_at_bottom() {
            Some((f.x, f.y + vis_h - TITLE_H, f.w, f.h - vis_h + TITLE_H))
        } else {
            Some((f.x, f.y + vis_h, f.w, f.h - vis_h))
        }
    }

    /// 非当前页围栏的整块隐藏矩形（屏幕坐标）：覆盖整块围栏面板，并在底部多留一个图标格，
    /// 供 region 裁剪降级路径（`SetWindowRgn`）整块挖掉；钩子路径下非当前页归属图标改由
    /// keep 标志位 `KEEP_FLAG_HIDDEN` 逐项隐藏，不再依赖该几何矩形（避免跨页围栏位置重叠时
    /// 把当前页围栏的图标一并裁掉）。
    pub fn page_hidden_rect(&self, f: &FenceConfig) -> (i32, i32, i32, i32) {
        let extra_y = self.cell_h.max(1).max(self.fence_cell_h.max(1));
        (f.x, f.y, f.w.max(1), f.h.max(1).saturating_add(extra_y))
    }

    /// 多矩区版（绘制裁剪用）：卷帘 / 折叠隐藏矩区之外，溢出滚动围栏在**面板未完全展开**
    /// （折叠 / 卷帘动画中途）时追加停放点隐藏矩区——此时面板可见区收缩，停在围栏左上角的
    /// 隐藏行图标改列入绘制 keep 并由这块矩区整块盖掉，绝不从收缩后的面板下方漏到桌面。
    /// 面板完全展开时不追加（隐藏行不列入 keep，由面板可见区 cover 隐藏，避免误裁可见行）。
    /// 非当前页围栏只返回整块隐藏矩形（不叠加卷帘 / 停放区，避免占用多余的隐藏矩形槽位）。
    /// 多矩区版（测试用；热路径改用不分配 Vec 的 `with_icon_hidden_rects`）
    #[cfg(test)]
    pub fn icon_hidden_rects(&self, f: &FenceConfig) -> Vec<(i32, i32, i32, i32)> {
        let mut out = Vec::new();
        self.with_icon_hidden_rects(f, |r| out.push(r));
        out
    }

    /// 不分配 Vec 的 `icon_hidden_rects`：逐块回调给调用方（绘制裁剪热路径每帧都会调用）
    pub fn with_icon_hidden_rects(&self, f: &FenceConfig, mut emit: impl FnMut((i32, i32, i32, i32))) {
        if self.fence_page_hidden(f) {
            emit(self.page_hidden_rect(f));
            return;
        }
        // Tab 组非激活成员不贡献任何隐藏矩形（图标停放到屏幕外，共享矩形归激活成员管）
        if self.fence_tab_hidden(f) {
            return;
        }
        let Some(hidden) = self.icon_hidden_rect(f) else { return };
        emit(hidden);
        let (cw, ch) = self.cell_for(f);
        let (_, _, _, max_scroll) = crate::app::scroll_metrics(f, cw, ch);
        if max_scroll > 0 {
            // 停放点在围栏左上角：矩区从围栏左上角起，宽覆盖一列图标（含标签余量），
            // 高取整块围栏，保证任意多行标签的停放项都完整落在隐藏区内
            let park_w = (ICON_PARK_OFFSET.0 + cw.max(self.cell_w.max(1)) + 32).min(f.w.max(1));
            emit((f.x, f.y, park_w, f.h.max(1)));
        }
    }

    /// 更新贴顶围栏的卷起状态：返回 (id, 是否展开) 列表。
    /// 卷帘行为：collapsed 立即切到目标态，面板高度用运行时动画过渡
    /// （动画不写盘）。只有贴顶围栏由悬停自动卷起/展开；非贴顶围栏的折叠态是用户手动
    /// 「视图 > 卷起」切换并持久化的，这里不覆盖。
    pub fn refresh_rollup(&mut self, hovered_id: u32) -> Vec<(u32, bool)> {
        let mut changed = Vec::new();
        // 先按围栏顺序收集变更，最后再改 rollup_anims，避开同时借用 cfg 与 anims
        let mut pending: Vec<(u32, i32, i32)> = Vec::new();
        let enabled = self.cfg.settings.rollup_enabled;
        // Tab 组非激活成员与激活成员共享矩形：不单独参与悬停卷折（由激活成员的卷折状态代表全组）
        let tab_hidden_ids: HashSet<u32> = self
            .cfg
            .fences
            .iter()
            .filter(|f| self.fence_tab_hidden(f))
            .map(|f| f.id)
            .collect();
        for f in &mut self.cfg.fences {
            if !Self::is_edge_top(f) {
                continue;
            }
            // 非当前页围栏不参与悬停卷折：保持原状，切回该页后再按悬停重新落定
            if !page_visible(f.page, self.cfg.active_page) {
                continue;
            }
            if tab_hidden_ids.contains(&f.id) {
                continue;
            }
            let want = enabled && f.id != hovered_id;
            if f.collapsed != want {
                let from = self
                    .rollup_anims
                    .get(&f.id)
                    .map(|a| a.current_h())
                    .unwrap_or_else(|| f.display_h());
                f.collapsed = want;
                let to = f.display_h();
                if from != to {
                    pending.push((f.id, from, to));
                }
            }
        }
        // Tab 组非激活成员跳过悬停卷折：把激活成员刚定下的折叠态同步给同组全部成员，
        // 保证共享面板状态一致（拆组 / 删除激活成员时不会露出过期折叠态）
        let mut align: Vec<(u32, bool)> = Vec::new();
        {
            let mut seen: HashSet<u32> = HashSet::new();
            for f in &self.cfg.fences {
                if f.tab_group == 0 || !seen.insert(f.tab_group) {
                    continue;
                }
                if !crate::app::tabs::tab_group_valid(f.tab_group, &self.cfg.fences) {
                    continue;
                }
                let active = crate::app::tabs::resolve_active(f.tab_group, &self.cfg.fences, &self.tab_active);
                if let Some(collapsed) = self.cfg.fences.iter().find(|g| g.id == active).map(|g| g.collapsed) {
                    align.push((f.tab_group, collapsed));
                }
            }
        }
        for (group, collapsed) in align {
            for f in &mut self.cfg.fences {
                if f.tab_group == group {
                    f.collapsed = collapsed;
                }
            }
        }
        for (id, from, to) in pending {
            let expanding = to > from;
            // 动画时长与缓动：展开 ~270ms、收起 ~280ms，ease-in-out
            let dur_ms = if expanding { ROLLUP_OPEN_MS } else { ROLLUP_CLOSE_MS };
            self.rollup_anims.insert(
                id,
                RollAnim {
                    from,
                    to,
                    start: Instant::now(),
                    dur_ms,
                },
            );
            changed.push((id, expanding));
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::set_edge_tops;

    fn fence(id: u32, x: i32, y: i32, w: i32, h: i32, collapsed: bool) -> FenceConfig {
        FenceConfig { id, x, y, w, h, collapsed, ..Default::default() }
    }

    fn all(_: &FenceConfig) -> bool {
        true
    }

    #[test]
    fn normal_hover_only_hits_edge_top_fences() {
        set_edge_tops(vec![0]);
        let fences = vec![
            fence(1, 100, 0, 300, 300, true),
            fence(2, 600, 120, 300, 300, false),
        ];
        // 贴顶折叠围栏：标题条命中
        assert_eq!(pick_rollup_target(&fences, (150, 10), 10, false, all), 1);
        // 非贴顶围栏即使指针在内部也不参与卷折
        assert_eq!(pick_rollup_target(&fences, (700, 200), 10, false, all), 0);
    }

    #[test]
    fn collapsed_fence_ignores_body_in_normal_hover() {
        set_edge_tops(vec![0]);
        let fences = vec![fence(1, 100, 0, 300, 300, true)];
        let pad = 10;
        // 精确命中标题条
        assert_eq!(pick_rollup_target(&fences, (150, TITLE_H - 1), pad, false, all), 1);
        // 超出 pad 的条下方（折叠态不可见区域）不算悬停
        assert_eq!(pick_rollup_target(&fences, (150, TITLE_H + pad + 1), pad, false, all), 0);
        assert_eq!(pick_rollup_target(&fences, (150, 200), pad, false, all), 0);
        // pad 内的底部缓冲仍算悬停
        assert_eq!(pick_rollup_target(&fences, (150, TITLE_H + pad - 1), pad, false, all), 1);
    }

    #[test]
    fn drag_hover_opens_collapsed_bar_with_extra_buffer_band() {
        set_edge_tops(vec![0]);
        let fences = vec![fence(1, 100, 0, 300, 300, true)];
        let pad = 10;
        // 拖拽中：卷折条及其下方缓冲带（比普通悬停多 DRAG_ROLLUP_BAND）都命中
        let inside = TITLE_H + DRAG_ROLLUP_BAND + pad - 1;
        assert_eq!(pick_rollup_target(&fences, (150, 10), pad, true, all), 1);
        assert_eq!(pick_rollup_target(&fences, (150, TITLE_H + DRAG_ROLLUP_BAND), pad, true, all), 1);
        assert_eq!(pick_rollup_target(&fences, (150, inside), pad, true, all), 1);
        // 超出缓冲带 → 不展开
        assert_eq!(pick_rollup_target(&fences, (150, inside + 1), pad, true, all), 0);
        // 非拖拽时同一位置不触发（保持原有悬停手感）
        assert_eq!(pick_rollup_target(&fences, (150, inside), pad, false, all), 0);
    }

    #[test]
    fn drag_hover_region_is_stable_after_fence_expands() {
        set_edge_tops(vec![0]);
        let pad = 10;
        let collapsed = vec![fence(1, 100, 0, 300, 300, true)];
        let expanded = vec![fence(1, 100, 0, 300, 300, false)];
        // 展开动画开始后 collapsed 立刻变 false，命中区按完整 f.h：原先在条/缓冲带内的点仍命中
        for pt in [(150, 10), (150, TITLE_H + DRAG_ROLLUP_BAND)] {
            assert_eq!(pick_rollup_target(&collapsed, pt, pad, true, all), 1);
            assert_eq!(pick_rollup_target(&expanded, pt, pad, true, all), 1);
            assert_eq!(pick_rollup_target(&expanded, pt, pad, false, all), 1);
        }
        // 展开后整个面板区域都能接收拖放（不因动画高度收缩而判为移出）
        assert_eq!(pick_rollup_target(&expanded, (150, 250), pad, true, all), 1);
        // 移到围栏外 → 目标归零（恢复折叠）
        assert_eq!(pick_rollup_target(&expanded, (150, 300 + pad + 1), pad, true, all), 0);
        assert_eq!(pick_rollup_target(&expanded, (100 - pad - 1, 20), pad, true, all), 0);
    }

    #[test]
    fn drag_hover_skips_hidden_fences_and_respects_topmost_order() {
        set_edge_tops(vec![0]);
        let fences = vec![
            fence(1, 100, 0, 300, 300, true),
            fence(2, 100, 0, 300, 300, true),
        ];
        // 重叠时后加入（上层）的围栏优先
        assert_eq!(pick_rollup_target(&fences, (150, 10), 10, true, all), 2);
        // 速隐隐藏的围栏不可被拖拽悬停唤醒（由 eligible 过滤）
        let only_visible = |f: &FenceConfig| f.id != 2;
        assert_eq!(pick_rollup_target(&fences, (150, 10), 10, true, only_visible), 1);
        let none_visible = |_: &FenceConfig| false;
        assert_eq!(pick_rollup_target(&fences, (150, 10), 10, true, none_visible), 0);
    }

    #[test]
    fn side_by_side_top_fences_prefer_exact_hit_over_neighbor_pad() {
        set_edge_tops(vec![0]);
        let pad = 10;
        let fences = vec![
            fence(1, 100, 0, 200, 300, true), // x: 100..300
            fence(2, 300, 0, 200, 300, true), // x: 300..500
        ];
        // 指针在 A 右边缘（仍在 B 的 pad 范围 290..300 内）：精确命中 A，不能错判成 B
        assert_eq!(pick_rollup_target(&fences, (295, 10), pad, true, all), 1);
        // 指针在 B 左侧 pad 内（A 精确命中范围外）：退化到 pad 命中 B
        assert_eq!(pick_rollup_target(&fences, (302, 10), pad, true, all), 2);
        assert_eq!(pick_rollup_target(&fences, (100 - pad + 1, 10), pad, true, all), 1);
        // 两侧外扩都够不到 → 无目标
        assert_eq!(pick_rollup_target(&fences, (100 - pad - 1, 10), pad, true, all), 0);
    }
}
