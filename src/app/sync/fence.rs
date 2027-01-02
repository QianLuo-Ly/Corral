//! 拖动 / 缩放围栏与滚轮滚动后的图标同步。

use super::*;

impl App {
    /// 拖动 / 缩放围栏时，让该围栏里的真实桌面图标跟着面板同步走。
    ///
    /// 绘制钩子可用时（正常情况）**不搬真实图标**：跨进程 `SelectAndPositionItems` 会让 Explorer
    /// 给图标做一段自己的移动补间，图标总是慢面板半拍。这里改为把「画在哪个位置」钉给
    /// explorer 里的钩子（`dock::set_pins`），面板拖到哪图标就跟到哪；松手后由
    /// `platform::finish_fence_drag` 一次性提交真实位置，补间期间同一份钉子继续压住画面。
    /// 钩子不可用（注入失败）时才退回逐帧搬图标。卷帘动画期间**绝不**调用。
    ///
    /// 溢出滚动围栏：局部坐标与 `icon_cell_positions` 同一套规则——可见行按 `row - scroll`
    /// 上移排布，滚出可见区的行停在围栏左上角 `ICON_PARK_OFFSET`（不列入绘制 keep）。
    pub fn sync_fence_icons(&mut self, id: u32) {
        if self.sliding() {
            self.finish_slides();
        }
        let pinned = self.dock_active();
        let lv_origin = self.desk.as_ref().map(|d| d.lv_origin);
        // 按该围栏的有效格子步进、内容区偏移与溢出滚动状态计算局部格子
        let (fx, fy, fw, n_icons, content_top, cell_w, cell_h, cols, vis_rows, scroll) = match self.cfg.fences.iter().find(|f| f.id == id) {
            Some(f) => {
                let (cw, ch) = self.cell_for(f);
                let (cw, ch) = (cw.max(1), ch.max(1));
                let (cols, total_rows, vis_rows, _max_scroll) = scroll_metrics(f, cw, ch);
                let scroll = clamp_scroll_row(f.scroll_row, total_rows, vis_rows);
                (
                    f.x,
                    f.y,
                    f.w,
                    f.icons.len(),
                    f.content_top_offset(),
                    cw,
                    ch,
                    cols.max(1),
                    vis_rows,
                    scroll,
                )
            }
            None => return,
        };
        let visual_w = (((self.cell_w.max(1) as f32) * (60.0 / 76.0)).round() as i32).max(1);
        let gx = super::super::appearance::grid_left_offset(fw, cols, cell_w, visual_w);
        let top = content_top + CELL_PAD_TOP;
        // 格子局部坐标（相对围栏原点）：可见行按滚动行上移，隐藏行停在左上角停放点
        let locals: Vec<(i32, i32)> = (0..n_icons)
            .map(|k| {
                let k = k as i32;
                let row = k / cols;
                if row < scroll || row >= scroll + vis_rows {
                    ICON_PARK_OFFSET
                } else {
                    (gx + (k % cols) * cell_w, top + (row - scroll) * cell_h)
                }
            })
            .collect();
        if pinned {
            // 钩子可用：图标真实位置先不动，由 pins 决定画在哪。
            let layout_key = (cols, gx, top, scroll, vis_rows);
            let prev = self.local_layout.get(&id).copied();
            // 只有列 / 网格左偏移 / 顶部偏移变化（宽度、标题栏位置变化）才做换行补间；
            // 纯移动与滚轮滚动（只变 scroll）直接落到新格子，不需要滑行动画
            let geom_changed = prev.is_none_or(|(pc, pgx, ptop, _, _)| (pc, pgx, ptop) != (cols, gx, top));
            let need_reflow = lv_origin.is_some() && (self.reflows.contains_key(&id) || geom_changed);
            let drawn: std::borrow::Cow<'_, [(i32, i32)]> = if need_reflow {
                // 宽度变化 / 贴顶切换导致布局变化时才克隆图标名跑换行规划；
                // 拖动热路径（纯移动围栏）局部坐标完全没变，直接沿用（借用，不克隆）
                let new_locals: Vec<(String, (i32, i32))> = {
                    let Some(f) = self.cfg.fences.iter().find(|f| f.id == id) else { return };
                    f.icons.iter().cloned().zip(locals.iter().copied()).collect()
                };
                std::borrow::Cow::Owned(self.plan_reflow(id, &new_locals, Instant::now()))
            } else {
                if prev != Some(layout_key) {
                    // 滚动行变化 / 首次发布：绘制锚点直接对齐新目标格子，免去下一次补间从旧位置起步
                    let names: Vec<String> = match self.cfg.fences.iter().find(|f| f.id == id) {
                        Some(f) => f.icons.clone(),
                        None => return,
                    };
                    for (name, local) in names.into_iter().zip(locals.iter().copied()) {
                        self.drawn_local.insert(name, local);
                    }
                }
                std::borrow::Cow::Borrowed(&locals)
            };
            self.local_layout.insert(id, layout_key);
            let f_icons = match self.cfg.fences.iter().find(|f| f.id == id) {
                Some(f) => &f.icons,
                None => return,
            };
            let mut pins = std::mem::take(&mut self.pin_scratch);
            pins.clear();
            pins.reserve(n_icons);
            for (k, name) in f_icons.iter().enumerate() {
                let local = drawn.get(k).copied().unwrap_or_else(|| locals[k]);
                // 命中缓存 / 期望位置始终用最终格子（松手后真实图标落在这里）
                let sx = fx + local.0;
                let sy = fy + local.1;
                match self.expected.get_mut(name) {
                    Some(v) => *v = (sx, sy),
                    None => {
                        self.expected.insert(name.clone(), (sx, sy));
                    }
                }
                match self.icon_screen_idx.get(name).copied() {
                    Some(pos) => {
                        let e = &mut self.icon_screen[pos];
                        e.1 = sx;
                        e.2 = sy;
                    }
                    None => {
                        let pos = self.icon_screen.len();
                        self.icon_screen.push((name.clone(), sx, sy));
                        self.icon_screen_idx.insert(name.clone(), pos);
                    }
                }
                if let (Some(&idx), Some(o)) = (self.icon_indices.get(name), lv_origin) {
                    pins.push((idx, fx + local.0 - o.0, fy + local.1 - o.1));
                }
            }
            // 拖动 / 缩放围栏时，自由图标按补间平滑让位（只动避让 pins 分组，不跨进程搬真实图标）
            if lv_origin.is_some() {
                self.plan_free_avoidance(Instant::now());
            }
            // 只更新本分组（围栏拖动）的钉子，保留换行 / 滑动 / 避让等其他分组的钉子
            self.set_pin_group(PIN_GROUP_FENCE_MOVE, &pins);
            pins.clear();
            self.pin_scratch = pins;
            if lv_origin.is_some() && (!self.reflows.is_empty() || !self.avoid.is_empty()) {
                self.request_anim_timer();
            }
            return;
        }
        // 钩子不可用降级：直接搬真实图标，不做 pins 避让
        self.cancel_free_avoidance();
        let mut moves: Vec<(i32, i32, i32)> = Vec::new();
        let f_icons = match self.cfg.fences.iter().find(|f| f.id == id) {
            Some(f) => &f.icons,
            None => return,
        };
        for (k, name) in f_icons.iter().enumerate() {
            let local = locals[k];
            let (hx, hy) = (fx + local.0, fy + local.1);
            self.drawn_local.insert(name.clone(), local);
            if let Some(&idx) = self.icon_indices.get(name) {
                moves.push((idx, hx, hy));
                match self.expected.get_mut(name) {
                    Some(v) => *v = (hx, hy),
                    None => {
                        self.expected.insert(name.clone(), (hx, hy));
                    }
                }
                match self.icon_screen_idx.get(name).copied() {
                    Some(pos) => {
                        let e = &mut self.icon_screen[pos];
                        e.1 = hx;
                        e.2 = hy;
                    }
                    None => {
                        let pos = self.icon_screen.len();
                        self.icon_screen.push((name.clone(), hx, hy));
                        self.icon_screen_idx.insert(name.clone(), pos);
                    }
                }
            }
        }
        self.local_layout.insert(id, (cols, gx, top, scroll, vis_rows));
        if moves.is_empty() {
            return;
        }
        self.submit_moves(&moves);
    }

    /// 滚轮滚动后按新 `scroll_row` 重新规整该围栏内的图标（纯内存 + 提交真实图标位置）：
    /// 可见行图标落到滚动后的格子，被卷出可见区的行停放到围栏左上角停放点，并更新
    /// `expected` / `drawn_local` / `icon_screen` 与移动宽限期。不重新读取桌面图标列表。
    pub fn resync_scrolled_fence(&mut self, id: u32) -> bool {
        let Some(fi) = self.cfg.fences.iter().position(|f| f.id == id) else {
            return false;
        };
        let f = self.cfg.fences[fi].clone();
        let (cw, ch) = self.cell_for(&f);
        let (_, total_rows, vis_rows, _max_scroll) = scroll_metrics(&f, cw, ch);
        let scroll = clamp_scroll_row(f.scroll_row, total_rows, vis_rows);
        if scroll != self.cfg.fences[fi].scroll_row {
            self.cfg.fences[fi].scroll_row = scroll;
        }
        let cells = self.icon_cell_positions(&f);
        let now = Instant::now();
        let mut moves: Vec<(i32, i32, i32)> = Vec::new();
        for (name, (hx, hy)) in f.icons.iter().zip(cells) {
            let prev = self.expected.insert(name.clone(), (hx, hy));
            self.drawn_local.insert(name.clone(), (hx - f.x, hy - f.y));
            match self.icon_screen_idx.get(name).copied() {
                Some(pos) => {
                    let e = &mut self.icon_screen[pos];
                    e.1 = hx;
                    e.2 = hy;
                }
                None => {
                    let pos = self.icon_screen.len();
                    self.icon_screen.push((name.clone(), hx, hy));
                    self.icon_screen_idx.insert(name.clone(), pos);
                }
            }
            if prev == Some((hx, hy)) {
                self.move_pending.remove(name);
                continue;
            }
            if let Some(&idx) = self.icon_indices.get(name) {
                moves.push((idx, hx, hy));
                // 宽限期：Explorer 移动补间期间轮询复核不重复提交同一目标
                self.move_pending.insert(name.clone(), ((hx, hy), now));
            }
        }
        if !moves.is_empty() {
            self.submit_moves(&moves);
        }
        self.save();
        true
    }
}
