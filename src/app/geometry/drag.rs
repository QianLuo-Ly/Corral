//! 围栏拖动 / 缩放几何状态机：按光标更新位置尺寸（吸附 / 缩放磁吸 / 防重叠 / 锁定拦截 / Tab 组同步）。
//! 归属 `impl App`，由 `geometry.rs` 的 `mod drag;` 引入。

use super::*;

impl App {
    // ---------------------------------------------------------------- 拖动

    pub fn begin_drag(&mut self, id: u32, kind: DragKind, cursor: (i32, i32)) {
        if let Some(f) = self.fence(id).cloned() {
            // 锁定的围栏禁止拖动 / 缩放（右键菜单仍可打开以解锁）；非当前页 / Tab 非激活成员不可见也不可拖动
            if f.locked || self.fence_page_hidden(&f) || self.fence_tab_hidden(&f) {
                return;
            }
            self.drag_kind_last = Some(kind);
            self.drag_cursor = cursor;
            // 换行补间以当前格子局部坐标为起点；顺带清掉该围栏可能残留的旧补间
            let cells = self.icon_cell_positions(&f);
            for (name, (sx, sy)) in f.icons.iter().zip(cells) {
                self.drawn_local.insert(name.clone(), (sx - f.x, sy - f.y));
            }
            self.reflows.remove(&id);
            self.drag = Some(DragState {
                fence_id: id,
                kind,
                start_cursor: cursor,
                start_x: f.x,
                start_y: f.y,
                start_w: f.w,
                start_h: f.h,
                start_collapsed: f.collapsed,
                snap_w: None,
                snap_h: None,
                last_w: None,
                last_h: None,
            });
        }
    }

    /// 按当前光标位置更新几何，返回被修改的围栏 id。
    /// no_snap：按住 Alt/Shift 时临时关闭对齐吸附（Fences 的精确摆放手势）；
    /// 防重叠是硬约束，不受 no_snap 影响——任何情况下两块围栏都不会互相压住。
    pub fn apply_drag(&mut self, cursor: (i32, i32), no_snap: bool) -> Option<u32> {
        let mut d = self.drag?;
        // 双保险：锁定围栏即使已有拖动状态也不应用几何变化，并立即放弃这次拖动
        if self.fence(d.fence_id).map(|f| f.locked).unwrap_or(true) {
            self.drag = None;
            return None;
        }
        self.drag_cursor = cursor;
        let dx = cursor.0 - d.start_cursor.0;
        let dy = cursor.1 - d.start_cursor.1;
        // 缩放磁吸按被拖围栏自身的有效步进（含 spacing_scale；scale=1 时与基础步进一致）
        let (cell_w, cell_h) = self
            .cfg
            .fences
            .iter()
            .find(|f| f.id == d.fence_id)
            .map(|f| self.cell_for(f))
            .unwrap_or((self.fence_cell_w.max(1), self.fence_cell_h.max(1)));
        let snap_on = self.cfg.settings.snap_enabled && !no_snap;
        let rollup_on = self.cfg.settings.rollup_enabled;
        // Tab 组内成员共享同一矩形：拖动激活成员时不能把同组其他成员当成防重叠障碍，
        // 否则会被自己组员的旧矩形挡住 / 挤开
        let drag_group = self
            .cfg
            .fences
            .iter()
            .find(|f| f.id == d.fence_id)
            .map(|f| f.tab_group)
            .unwrap_or(0);
        let others: Vec<layout::Rect> = self
            .cfg
            .fences
            .iter()
            .filter(|f| f.id != d.fence_id && !(drag_group != 0 && f.tab_group == drag_group))
            .map(|f| (f.x, f.y, f.w, f.h))
            .collect();
        // 围栏始终钳制在自身所在显示器的工作区：
        // - 移动：跟随光标所在屏（允许跨屏拖动；光标落在显示器缝隙时 monitor_at 取最近一块），
        //   光标不在任何屏上时退回起始围栏矩形所在屏；
        // - 缩放：按起始围栏矩形所在屏，尺寸变化不会把面板甩到另一块屏。
        let work = match d.kind {
            DragKind::Move => crate::monitors::monitor_at(&self.monitors, cursor)
                .and_then(|i| self.monitors.get(i))
                .map(|m| m.work)
                .unwrap_or_else(|| self.work_for_rect_xywh(d.start_x, d.start_y, d.start_w, d.start_h)),
            DragKind::Resize(_) => self.work_for_rect_xywh(d.start_x, d.start_y, d.start_w, d.start_h),
        };
        let (wl, wt, wr, wb) = work;
        // 借用拆分：`monitors` 只读借用字段，下面 `f` 需要可变借用 `self.cfg.fences`
        let monitors: &[MonitorInfo] = &self.monitors;
        let fallback_top = self.work_area.1;
        let fence_id = d.fence_id;
        let f = self.cfg.fences.iter_mut().find(|f| f.id == fence_id)?;
        let before = (f.x, f.y, f.w, f.h, f.collapsed);
        match d.kind {
            DragKind::Move => {
                let mut r: Rect = (d.start_x + dx, d.start_y + dy, f.w, f.h);
                // 贴顶吸附：落到光标所在屏（或任意屏）顶边 EDGE_SNAP 像素内就精确对齐该屏 top
                if let Some(top) = crate::monitors::snap_top_edge(monitors, r.1, fallback_top) {
                    r.1 = top;
                }
                // Fences 移动吸附：与其他围栏同边对齐 / 紧贴摆放 / 工作区边界
                if snap_on {
                    r = layout::snap_move(r, &others, work, SNAP_GAP, SNAP_THRESH);
                    if let Some(top) = crate::monitors::snap_top_edge(monitors, r.1, fallback_top) {
                        r.1 = top;
                    }
                }
                r = layout::clamp_to_work(r, work);
                // 磁贴防重叠：撞到别的围栏被挡住并沿边滑动，不能穿过去叠在一起
                r = layout::resolve_move_overlap(r, (d.start_x, d.start_y), &others, work);
                f.x = r.0;
                f.y = r.1;
                // Fences 只把贴顶围栏卷起（设置里可关闭卷折），拖到别处必须恢复全展开。
                // 贴顶判定走 is_top_edge：副屏顶边（含负坐标）同样成立。
                // 拖动过程中不把「已展开」的围栏重新收起：悬停展开后横向拖动挪位置时，
                // 面板不能刚一动就收缩成标题条（松手若仍在顶边再由 finish_fence_drag 收起）。
                f.collapsed = rollup_on && crate::monitors::is_top_edge(monitors, f.y) && d.start_collapsed;
            }
            DragKind::Resize(edges) => {
                // 拖哪条边/角就改哪条边，对边保持不动；最小尺寸约束阻止越过对边
                let n_icons = f.icons.len() as i32;
                let pad_h = TITLE_H + CELL_PAD_TOP + CELL_PAD_BOTTOM;
                let min_w = MIN_W.max(cell_w + 2 * CELL_PAD_X);
                let r0 = d.start_x + d.start_w;
                let b0 = d.start_y + d.start_h;
                let (mut l, mut t, mut r, mut b) = (d.start_x, d.start_y, r0, b0);
                if edges & EDGE_L != 0 {
                    l = (d.start_x + dx).min(r0 - min_w);
                }
                if edges & EDGE_R != 0 {
                    r = (r0 + dx).max(d.start_x + min_w);
                }
                if edges & EDGE_T != 0 {
                    t = (d.start_y + dy).min(b0 - MIN_H);
                    if let Some(top) = crate::monitors::snap_top_edge(monitors, t, fallback_top) {
                        t = top;
                    }
                }
                if edges & EDGE_B != 0 {
                    b = (b0 + dy).max(d.start_y + MIN_H);
                }
                let horiz = edges & (EDGE_L | EDGE_R) != 0;
                let vert = edges & (EDGE_T | EDGE_B) != 0;
                // Fences 缩放磁吸：宽度跟手连续变化，只有靠近「整数列 × 图标格宽 + 两侧固定留白」
                // 的磁吸值（SNAP_THRESH 内）才吸过去，而不是每拖一点就整格跳变；
                // 且始终不少于最小宽度，绝不因为拖窄把图标切成半截。
                if horiz {
                    let w = r - l;
                    let w2 = if snap_on {
                        let (val, latch) = magnet_pull(
                            w,
                            cell_w,
                            2 * CELL_PAD_X,
                            min_w,
                            d.snap_w,
                            d.last_w,
                        );
                        d.snap_w = latch;
                        val
                    } else {
                        d.snap_w = None;
                        w.max(min_w)
                    };
                    d.last_w = Some(w);
                    if edges & EDGE_R != 0 {
                        r = l + w2;
                    } else {
                        l = r - w2;
                    }
                }
                // 高度磁吸：同样只在贴近「整数行 × 行高 + 上下留白」时吸过去，其余跟手；
                // 且高度永远不少于当前列数下容纳全部图标所需的行高——宽度变窄触发换行时
                // 自动长高，多出来的行不会被底边截掉。
                // 若长高方向被别的围栏或工作区底边挡住，则把宽度回退（磁吸停住）到能把全部图标
                // 放进现有高度的列数，宁可缩不动宽度也不截断图标。
                let mut eff_edges = edges;
                if edges & (EDGE_T | EDGE_B) == 0 {
                    eff_edges |= EDGE_B; // 只改宽度时自动长高是向下长，需要防重叠检查底边
                }
                let work_w = (wr - wl).max(min_w);
                let raw_h = b - t;
                // 高度磁吸：同宽度一样跟手 + 近值吸附，锁定状态跨帧保持
                let h_snap = if snap_on && vert {
                    let (val, latch) = magnet_pull(
                        raw_h,
                        cell_h,
                        pad_h,
                        MIN_H,
                        d.snap_h,
                        d.last_h,
                    );
                    d.snap_h = latch;
                    Some(val)
                } else {
                    if vert {
                        d.snap_h = None;
                    }
                    None
                };
                if vert {
                    d.last_h = Some(raw_h);
                }
                for _ in 0..6 {
                    let cols_now = ((r - l - 2 * CELL_PAD_X) / cell_w).max(1);
                    let rows_need = if n_icons == 0 { 0 } else { (n_icons + cols_now - 1) / cols_now };
                    let need_h = if n_icons == 0 { MIN_H } else { (pad_h + rows_need * cell_h).max(MIN_H) };
                    let mut h = match h_snap {
                        Some(v) => v,
                        None => b - t,
                    };
                    if h < need_h {
                        h = need_h;
                    }
                    let max_h = (wb - wt).max(MIN_H);
                    if h > max_h {
                        h = max_h;
                    }
                    if edges & EDGE_T != 0 && edges & EDGE_B == 0 {
                        t = b - h;
                    } else {
                        b = t + h;
                    }
                    // 工作区钳制：左右按被拖边收放；上下区分拖边与自动长高
                    if r - l > work_w {
                        if edges & EDGE_R != 0 {
                            r = l + work_w;
                        } else if edges & EDGE_L != 0 {
                            l = r - work_w;
                        }
                    }
                    if l < wl {
                        if edges & EDGE_L != 0 {
                            l = wl;
                        } else {
                            let d = (wl - l).min((r - l - min_w).max(0));
                            l += d;
                            r += d;
                        }
                    }
                    if r > wr {
                        if edges & EDGE_R != 0 {
                            r = wr;
                        } else {
                            let d = (r - wr).min((r - l - min_w).max(0));
                            r -= d;
                            l -= d;
                        }
                    }
                    if b > wb {
                        if edges & EDGE_B != 0 || (t - (b - wb)) < wt {
                            b = wb;
                        } else {
                            // 只改宽度导致自动长高越过底边：整体上移保住全部行
                            let shift = (b - wb).min((t - wt).max(0));
                            t -= shift;
                            b -= shift;
                        }
                    }
                    if t < wt {
                        if edges & EDGE_T != 0 {
                            t = wt;
                        } else if b + (wt - t) <= wb {
                            b += wt - t;
                            t = wt;
                        } else {
                            t = wt;
                        }
                    }
                    // 磁贴防重叠：被拖的边（以及自动长高方向）碰到别的围栏就停住
                    let (l2, t2, r2, b2) =
                        layout::resolve_resize_overlap(l, t, r, b, eff_edges, &others, work);
                    (l, t, r, b) = (l2, t2, r2, b2);
                    // 防重叠之后重新核对：现有高度还装得下全部图标行吗？
                    let cols_fit = ((r - l - 2 * CELL_PAD_X) / cell_w).max(1);
                    let rows_fit = if n_icons == 0 { 0 } else { (n_icons + cols_fit - 1) / cols_fit };
                    let need_fit = if n_icons == 0 { MIN_H } else { (pad_h + rows_fit * cell_h).max(MIN_H) };
                    if b - t >= need_fit || !horiz {
                        break;
                    }
                    let fit_rows = ((b - t - pad_h) / cell_h).max(1);
                    let cols_need = if n_icons == 0 { 1 } else { (n_icons + fit_rows - 1) / fit_rows };
                    let new_w = (cols_need * cell_w + 2 * CELL_PAD_X).max(min_w).min(work_w);
                    if new_w <= r - l {
                        break;
                    }
                    if edges & EDGE_R != 0 {
                        r = l + new_w;
                    } else {
                        l = r - new_w;
                    }
                }
                // 收尾再钳一次：防重叠后仍须保证最小尺寸与工作区
                let l = l.clamp(wl, (wr - min_w).max(wl));
                let t = t.clamp(wt, (wb - MIN_H).max(wt));
                let r = r.min(wr).max(l + min_w);
                let b = b.min(wb).max(t + MIN_H);
                let t = if edges & EDGE_T != 0 {
                    // 顶边吸附到所在屏顶边（或光标所在屏顶边），但不得越出该屏工作区
                    crate::monitors::snap_top_edge(monitors, t, fallback_top)
                        .map(|top| top.clamp(wt, (wb - MIN_H).max(wt)))
                        .unwrap_or(t)
                } else {
                    t
                };
                f.x = l;
                f.y = t;
                f.w = r - l;
                f.h = b - t;
            }
        }
        // 几何没变（例如拖到工作区边缘钳住、吸附锁定尺寸）：不触发图标钉子/整帧重绘
        let changed = (f.x, f.y, f.w, f.h, f.collapsed) != before;
        let group = f.tab_group;
        // 借用到此结束（NLL）：Tab 组几何联动——拖动 / 缩放组内激活成员时，把新几何
        // (x, y, w, h) 与折叠态同步给全组，保证切标签时立即处在最新位置 / 尺寸
        let group_synced = if group != 0 {
            self.sync_tab_group_geometry(d.fence_id)
        } else {
            false
        };
        // 磁吸锁定状态写回拖动状态，供下一次光标事件沿用
        if let Some(s) = self.drag.as_mut() {
            *s = d;
        }
        if changed || group_synced { Some(d.fence_id) } else { None }
    }
}

/// 缩放磁吸核心：返回 (最终尺寸, 新锁定目标)。
///
/// 尺寸跟手连续变化，不做每像素的整格取整；当原始尺寸进入磁吸目标附近的捕获半径
/// （约 0.3 个步进），或快速拖动时本次光标移动跨过了磁吸目标，就锁定到该目标。
/// 锁定后要离开更宽的保持半径（约 0.45 个步进）才松开，避免在吸附点边缘抖动；
/// 松开后又回到跟手，直到接近下一个磁吸值。
fn magnet_pull(
    raw: i32,
    step: i32,
    base: i32,
    min_val: i32,
    latched: Option<i32>,
    prev_raw: Option<i32>,
) -> (i32, Option<i32>) {
    let step = step.max(1);
    let n = (((raw - base) as f32) / step as f32).round().max(1.0) as i32;
    let target = (base + n * step).max(min_val);
    let cap = (step * 3) / 10;
    let hold = (step * 45) / 100;
    if let Some(t) = latched
        && (raw - t).abs() <= hold {
            return (t, Some(t));
        }
    // 快速拖动一帧跨过磁吸值：按「本次移动区间内包含 target」也吸住
    let crossed = prev_raw.is_some_and(|p| {
        p != raw && p.min(raw) <= target && target <= p.max(raw)
    });
    if (raw - target).abs() <= cap || crossed {
        (target, Some(target))
    } else {
        (raw, None)
    }
}
