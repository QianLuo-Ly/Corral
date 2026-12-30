//! 桌面自由图标避让围栏的平滑让位补间。
//!
//! 目标格算法与松手后的列优先整理完全一致（`free_icon_slots`）：从上到下填满一列再换下一列，
//! 跳过围栏覆盖区与任务栏。拖动/缩放围栏期间真实图标位置不动，只按 180ms ease-out-cubic 补间
//! 把当前绘制位置写进避让 pins 分组，让图标「滑开」而不是「瞬移」；
//! 松手（或非拖动状态）且所有补间到终点、并等 explorer 画完最终帧后，才一次性提交真实位置并撤本组 pins。

use super::*;

/// 等待 explorer 按最终钉子位置画完一帧的最长时间（毫秒）
const AVOID_HOLD_MAX_MS: u64 = 140;
/// 桌面图标增删 / 自动重排引起的自由图标整理时长（毫秒）：比拖动跟随略长，整列滑动更像「滑过去」
const AUTO_SORT_MS: u64 = 240;

impl App {
    /// 计算自由图标目标格并更新避让补间：目标未变的进行中补间不打断，目标变了从当前插值位置重新补间。
    pub(super) fn plan_free_avoidance(&mut self, now: Instant) {
        let cw = self.cell_w.max(1);
        let ch = self.cell_h.max(1);
        let owned: HashSet<&str> = self
            .cfg
            .fences
            .iter()
            .flat_map(|f| f.icons.iter().map(String::as_str))
            .collect();
        let mut free: Vec<(String, i32, i32, i32)> = Vec::new();
        for (name, x, y) in &self.icon_screen {
            if owned.contains(name.as_str()) {
                continue;
            }
            if let Some(&idx) = self.icon_indices.get(name) {
                free.push((name.clone(), idx, *x, *y));
            }
        }
        if free.is_empty() {
            if !self.avoid.is_empty() {
                self.cancel_free_avoidance();
            }
            return;
        }
        // 与 reflow_free_icons 同一套全局名称序（系统图标最前），不能按 ListView 项索引排
        free.sort_by(|a, b| super::drop::free_icon_cmp(&a.0, &b.0));
        let anchor = self.free_anchor.unwrap_or_else(|| {
            let pseudo: Vec<(i32, String, i32, i32)> = self
                .icon_screen
                .iter()
                .enumerate()
                .map(|(i, (n, x, y))| (i as i32, n.clone(), *x, *y))
                .collect();
            self.grid_anchor(&pseudo, |n| owned.contains(n), cw, ch).unwrap_or((0, 0))
        });
        let names: Vec<&str> = free.iter().map(|(n, _, _, _)| n.as_str()).collect();
        let slots = self.free_icon_slots(&names, anchor, cw, ch);
        let target_names: HashSet<&str> = free
            .iter()
            .zip(slots.iter())
            .map(|((n, _, _, _), _)| n.as_str())
            .collect();

        // 已不属于避让范围（图标消失 / 改归属 / 空间不足未分到格）的项：
        // - 图标已从桌面删除（或改名换名）：没有可搬的目标，直接丢掉，绝不能用旧索引误搬别的图标
        // - 已归入围栏：真实位置交给围栏同步处理，这里只撤掉旧的避让钉子，不改 expected
        // - 仍是自由图标但没分到格：按当前绘制位置提交真实位置并撤 pin，画面不跳动
        let stale: Vec<(i32, String, (i32, i32))> = self
            .avoid
            .iter()
            .filter(|a| !target_names.contains(a.name.as_str()))
            .filter_map(|a| {
                // 用当前索引缓存按名字解析：删图标后 ListView 索引会整体前移，缓存的旧 idx 不可信
                let idx = *self.icon_indices.get(a.name.as_str())?;
                if owned.contains(a.name.as_str()) {
                    return None;
                }
                Some((idx, a.name.clone(), a.current(now)))
            })
            .collect();
        self.avoid.retain(|a| target_names.contains(a.name.as_str()));
        if !stale.is_empty() {
            let moves: Vec<(i32, i32, i32)> = stale.iter().map(|(i, _, p)| (*i, p.0, p.1)).collect();
            self.submit_moves(&moves);
            for (_, name, p) in stale {
                self.expected.insert(name.clone(), p);
                if let Some(pos) = self.icon_screen_idx.get(&name).copied() {
                    self.icon_screen[pos].1 = p.0;
                    self.icon_screen[pos].2 = p.1;
                }
            }
            self.avoid_hold = None;
        }

        // 拖动围栏时的让位要跟手（180ms）；非拖动状态的自动整理稍长一档（240ms）
        let ms = if self.drag.is_some() { REFLOW_MS } else { AUTO_SORT_MS };
        for ((name, idx, rx, ry), &(gx, gy)) in free.iter().zip(slots.iter()) {
            let at_target_real = (rx - gx).abs() <= 2 && (ry - gy).abs() <= 2;
            match self.avoid.iter_mut().find(|a| &a.name == name) {
                Some(item) => {
                    item.idx = *idx;
                    if (item.to.0 - gx).abs() > 2 || (item.to.1 - gy).abs() > 2 {
                        // 目标格变了：真实位置已到目标格就直接撤 pin（不跳），否则从当前插值位置重开补间
                        if at_target_real {
                            self.avoid.retain(|a| &a.name != name);
                        } else {
                            let cur = item.current(now);
                            item.from = cur;
                            item.to = (gx, gy);
                            item.start = now;
                            item.ms = ms;
                        }
                    }
                }
                None => {
                    if !at_target_real {
                        self.avoid.push(AvoidItem {
                            name: name.clone(),
                            idx: *idx,
                            from: (*rx, *ry),
                            to: (gx, gy),
                            start: now,
                            ms,
                        });
                    }
                }
            }
        }
        self.publish_avoid_pins(now);
    }

    /// 按当前插值位置发布避让 pins 到独立分组
    pub(super) fn publish_avoid_pins(&mut self, now: Instant) {
        let Some(lv_o) = self.desk.as_ref().map(|d| d.lv_origin) else {
            self.clear_pin_group(crate::dock::PIN_GROUP_AVOID);
            return;
        };
        let mut pins = std::mem::take(&mut self.avoid_pins_scratch);
        pins.clear();
        pins.reserve(self.avoid.len());
        for a in &self.avoid {
            // 按名字取最新 ListView 索引：动画期间桌面上别的图标被删除 / 新增会改变索引
            let Some(&idx) = self.icon_indices.get(a.name.as_str()) else { continue };
            let p = a.current(now);
            pins.push((idx, p.0 - lv_o.0, p.1 - lv_o.1));
        }
        crate::dock::set_pin_group(crate::dock::PIN_GROUP_AVOID, &pins);
        pins.clear();
        self.avoid_pins_scratch = pins;
    }

    /// 推进避让补间：返回是否还需要补间定时器继续跑
    pub(super) fn tick_free_avoidance(&mut self, now: Instant) -> bool {
        if self.avoid.is_empty() {
            if self.avoid_hold.is_some() {
                self.avoid_hold = None;
                self.clear_pin_group(crate::dock::PIN_GROUP_AVOID);
            }
            return false;
        }
        self.publish_avoid_pins(now);
        if self.avoid.iter().any(|a| !a.done(now)) {
            self.avoid_hold = None;
            if let Some(hook) = self.on_need_anim_timer {
                hook();
            }
            return true;
        }
        // 拖动期间补间到终点后继续保持 pin 在目标格（真实位置未提交，撤 pin 会弹回），松手时再统一提交
        if self.drag.is_some() {
            return false;
        }
        self.publish_avoid_pins(now);
        crate::dock::flush();
        let cur = crate::dock::current_version();
        let (ver, started) = match self.avoid_hold {
            Some((v, t)) if v == cur => (v, t),
            _ => {
                self.avoid_hold = Some((cur, now));
                (cur, now)
            }
        };
        let painted = crate::dock::painted_version();
        let reached = painted.wrapping_sub(ver) as i32 >= 0;
        // 驱动模式下 painted 只代表面板/裁剪画完；真实图标位置还要等 DLL 消费到最新一帧
        let settled = reached && crate::dock::drive_settled();
        if !settled && started.elapsed().as_millis() < AVOID_HOLD_MAX_MS as u128 {
            if let Some(hook) = self.on_need_anim_timer {
                hook();
            }
            return true;
        }
        self.commit_free_avoidance();
        false
    }

    /// 一次性提交所有避让目标的图标真实位置并撤避让 pins
    pub(super) fn commit_free_avoidance(&mut self) {
        let items = std::mem::take(&mut self.avoid);
        self.avoid_hold = None;
        let mut moves = Vec::with_capacity(items.len());
        for it in &items {
            // 只对仍在桌面上的图标提交位置；已删除 / 改名的名字不能再按旧索引去搬
            let Some(&idx) = self.icon_indices.get(it.name.as_str()) else {
                self.expected.remove(&it.name);
                continue;
            };
            // 记录里找不到真实位置时不能当成「已在目标格」（否则不提交移动却把 expected 写成
            // 目标格，撤钉后图标原地不动、下次同步才发现偏离）；按需要移动处理
            let need_move = match self
                .icon_screen
                .iter()
                .find(|(n, _, _)| n == &it.name)
                .map(|(_, x, y)| (*x, *y))
            {
                Some((x, y)) => (x - it.to.0).abs() > 2 || (y - it.to.1).abs() > 2,
                None => true,
            };
            if need_move {
                moves.push((idx, it.to.0, it.to.1));
            }
            self.expected.insert(it.name.clone(), it.to);
            if let Some(pos) = self.icon_screen_idx.get(&it.name).copied() {
                self.icon_screen[pos].1 = it.to.0;
                self.icon_screen[pos].2 = it.to.1;
            }
        }
        if !moves.is_empty() {
            if crate::dock::drive_at_target() {
                // 驱动模式且最新一帧位置已落地：真实图标就在 `to`，无需后台线程再写一遍
                crate::dock::note_moves_submitted();
            } else {
                self.submit_moves(&moves);
            }
        }
        // pin 撤除同样交给 on_clear_pin_group（后台移动未落地时会延后撤钉），
        // 避免图标先闪回旧位置再被后台写入拉走
        self.clear_pin_group(crate::dock::PIN_GROUP_AVOID);
        crate::dock::flush();
    }

    /// 取消所有避让补间并撤本组 pins（不提交真实位置：自由图标回到各自真实位置）
    pub fn cancel_free_avoidance(&mut self) {
        self.avoid.clear();
        self.avoid_hold = None;
        self.clear_pin_group(crate::dock::PIN_GROUP_AVOID);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// 2 颗自由图标：「此电脑」（系统项，全局名称序固定最前）在第 0 格 (0,0)，
    /// moved 在第 1 格 (0,100)；围栏正好压在 moved 的格子上。
    /// 围栏在场时列优先槽位是 (0,0) 与 (0,200)，所以只有 moved 需要让位。
    fn avoid_app() -> App {
        let mut a = App::new(Config::default(), PathBuf::new(), None, None, crate::app::test_util::test_env());
        a.cfg.fences = vec![FenceConfig {
            id: 1,
            title: "f1".into(),
            x: 0,
            y: 100,
            w: 76,
            h: 100,
            ..Default::default()
        }];
        a.monitors.clear();
        a.cell_w = 76;
        a.cell_h = 100;
        a.screen = (228, 500);
        a.work_area = (0, 0, 228, 500);
        a.icon_screen = vec![("此电脑".to_string(), 0, 0), ("moved".to_string(), 0, 100)];
        a.rebuild_icon_screen_index();
        a.icon_indices = [("此电脑".to_string(), 0), ("moved".to_string(), 1)].into_iter().collect();
        a.free_anchor = Some((0, 0));
        a
    }

    fn drag_state() -> DragState {
        DragState {
            fence_id: 1,
            kind: DragKind::Move,
            start_cursor: (0, 0),
            start_x: 0,
            start_y: 100,
            start_w: 76,
            start_h: 100,
            start_collapsed: false,
            snap_w: None,
            snap_h: None,
            last_w: None,
            last_h: None,
        }
    }

    #[test]
    fn avoidance_tween_starts_from_current_position_not_target() {
        let mut a = avoid_app();
        let now = Instant::now();
        a.plan_free_avoidance(now);
        assert_eq!(a.avoid.len(), 1, "只有被围栏压住格子的图标需要让位: {:?}", a.avoid);
        let item = &a.avoid[0];
        assert_eq!(item.name, "moved");
        assert_eq!(item.from, (0, 100), "补间起点必须是当前真实位置");
        assert_eq!(item.to, (0, 200), "目标格是围栏让开后的下一个空槽");
        assert_eq!(item.current(now), (0, 100), "第 0 帧绘制位置应仍在起点，不能瞬移");
    }

    #[test]
    fn avoidance_keeps_running_tween_when_target_unchanged() {
        let mut a = avoid_app();
        let t0 = Instant::now();
        a.plan_free_avoidance(t0);
        let start0 = a.avoid[0].start;
        let to0 = a.avoid[0].to;
        a.plan_free_avoidance(t0 + std::time::Duration::from_millis(40));
        assert_eq!(a.avoid[0].start, start0, "目标格未变不应重置补间计时");
        assert_eq!(a.avoid[0].to, to0);
    }

    #[test]
    fn avoidance_during_drag_stays_pinned_at_target_until_release_commits() {
        let mut a = avoid_app();
        a.drag = Some(drag_state());
        let t0 = Instant::now();
        a.plan_free_avoidance(t0);
        let to = a.avoid[0].to;
        // 补间期间：还有补间在跑 → 返回 true，位置在起点与终点之间
        assert!(a.tick_free_avoidance(t0 + std::time::Duration::from_millis(60)));
        let mid = a.avoid[0].current(t0 + std::time::Duration::from_millis(60));
        assert_ne!(mid, (0, 100));
        assert_ne!(mid, to);

        // 补间到期但仍在拖动：保持 pin 在目标格，不提交真实位置
        let done_t = t0 + std::time::Duration::from_millis(400);
        assert!(!a.tick_free_avoidance(done_t));
        assert_eq!(a.avoid.len(), 1, "拖动中不能提前清掉避让 pins");
        assert_eq!((a.icon_screen[1].1, a.icon_screen[1].2), (0, 100), "拖动中真实位置不应改变");

        // 松手：补间已结束，进入提交阶段 → 真实位置更新到目标格并清空避让名单
        a.drag = None;
        assert!(!a.tick_free_avoidance(done_t));
        assert!(a.avoid.is_empty(), "提交后避让名单应清空");
        assert_eq!((a.icon_screen[1].1, a.icon_screen[1].2), to, "提交后记录位置应为让位目标格");
    }

    #[test]
    fn avoidance_item_removed_when_it_no_longer_needs_to_move() {
        let mut a = avoid_app();
        let now = Instant::now();
        a.plan_free_avoidance(now);
        assert_eq!(a.avoid.len(), 1);
        // 围栏挪走，不再压住 moved 的格子
        a.cfg.fences[0].x = 1500;
        a.cfg.fences[0].y = 1500;
        a.plan_free_avoidance(now + std::time::Duration::from_millis(20));
        assert!(a.avoid.is_empty(), "目标格已回到真实位置时应撤掉避让");
        assert_eq!(a.avoid_hold, None);
    }
}
