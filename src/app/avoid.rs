//! 桌面自由图标避让围栏的平滑让位补间。
//!
//! 目标格算法与松手后的列优先整理完全一致（`free_icon_slots`）：从上到下填满一列再换下一列，
//! 跳过围栏覆盖区与任务栏。拖动/缩放围栏期间真实图标位置不动，只按 180ms ease-out-cubic 补间
//! 把当前绘制位置写进避让 pins 分组，让图标「滑开」而不是「瞬移」；
//! 桌面图标增删后的自动补位则错峰起步（紧跟空位的图标先动、后面的按帧依次跟上）、
//! 用 ease-in-out-cubic 缓动并按位移微调时长（跨列长跳不排到队尾），整列呈波浪式柔和滑到新格；
//! 松手（或非拖动状态）且所有补间到终点、并等 explorer 画完最终帧后，才一次性提交真实位置并撤本组 pins。

use super::*;

/// 等待 explorer 按最终钉子位置画完一帧的最长时间（毫秒）
const AVOID_HOLD_MAX_MS: u64 = 140;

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
            if owned.contains(name.as_str()) || self.recycling.contains_key(name.as_str()) {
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

        // 拖动围栏时的让位要跟手（180ms ease-out）；自动补位先缓起、中段滑行、柔和落定（ease-in-out），
        // 时长按位移微调并按帧错峰——多颗图标依次滑动，整列看起来是一道顺滑的波浪
        let drag_mode = self.drag.is_some();
        let ease = if drag_mode { Ease::Cubic } else { Ease::InOutCubic };
        let long_jump_px = (ch.max(1) * 2) as f64;
        let mut wave: usize = 0;
        for ((name, idx, rx, ry), &(gx, gy)) in free.iter().zip(slots.iter()) {
            let at_target_real = (rx - gx).abs() <= 2 && (ry - gy).abs() <= 2;
            let dist_now = (((gx - *rx) as f64).powi(2) + ((gy - *ry) as f64).powi(2)).sqrt();
            match self.avoid.iter().position(|a| &a.name == name) {
                Some(pos) => {
                    let target_changed = {
                        let item = &self.avoid[pos];
                        (item.to.0 - gx).abs() > 2 || (item.to.1 - gy).abs() > 2
                    };
                    if !target_changed {
                        let item = &mut self.avoid[pos];
                        item.idx = *idx;
                        // 拖动开始时把自动补位遗留的错峰等待 / 长时长 / 缓动切成拖动时序，
                        // 否则还没起步或中途的图标会按旧节奏走，前几帧拖不动
                        if drag_mode
                            && (item.ease != Ease::Cubic || item.ms != REFLOW_MS || item.start > now)
                        {
                            item.from = item.current(now);
                            item.start = now;
                            item.ms = REFLOW_MS;
                            item.ease = Ease::Cubic;
                        }
                    } else if at_target_real {
                        // 真实位置已到目标格就直接撤 pin（不跳）
                        self.avoid.remove(pos);
                    } else {
                        // 目标格变了：从当前插值位置立即重开补间（不再错峰，响应要快）
                        let cur = self.avoid[pos].current(now);
                        let dist = (((gx - cur.0) as f64).powi(2) + ((gy - cur.1) as f64).powi(2)).sqrt();
                        let item = &mut self.avoid[pos];
                        item.idx = *idx;
                        item.from = cur;
                        item.to = (gx, gy);
                        item.start = now;
                        item.ms = if drag_mode { REFLOW_MS } else { auto_sort_ms(dist) };
                        item.ease = ease;
                    }
                }
                None => {
                    if !at_target_real {
                        let dist = dist_now;
                        // 自动补位错峰：越靠队列前面的图标越早起步（步长大于帧节拍，保证逐帧依次起步）；
                        // 跨列长跳不排到队尾，避免整列都落定了它才姗姗来迟
                        let steps = if drag_mode { 0 } else { auto_sort_steps(wave, dist, long_jump_px) };
                        self.avoid.push(AvoidItem {
                            name: name.clone(),
                            idx: *idx,
                            from: (*rx, *ry),
                            to: (gx, gy),
                            start: now
                                + std::time::Duration::from_millis(steps as u64 * AUTO_SORT_STAGGER_MS),
                            ms: if drag_mode { REFLOW_MS } else { auto_sort_ms(dist) },
                            ease,
                        });
                    }
                }
            }
            if !at_target_real {
                wave += 1;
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
            // 错峰还没起步的图标保持真实位置不动，不必每帧重复下发
            if now < a.start {
                continue;
            }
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
        // 本拍开头已经按同一时刻发布过最终帧位置，这里直接等回执 / 提交，不必重复下发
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
        let now = Instant::now();
        let mut moves = Vec::with_capacity(items.len());
        for it in &items {
            // 只对仍在桌面上的图标提交位置；已删除 / 改名的名字不能再按旧索引去搬
            let Some(&idx) = self.icon_indices.get(it.name.as_str()) else {
                self.expected.remove(&it.name);
                self.move_pending.remove(&it.name);
                self.free_move_tries.remove(&it.name);
                continue;
            };
            // 记录里找不到真实位置时不能当成「已在目标格」（否则不提交移动却把 expected 写成
            // 目标格，撤钉后图标原地不动、下次同步才发现偏离）；按需要移动处理。
            // 优先走 icon_screen_idx 的 O(1) 查表，索引缺失时才退回线性查找
            let need_move = match self
                .icon_screen_idx
                .get(it.name.as_str())
                .and_then(|&pos| self.icon_screen.get(pos))
                .or_else(|| self.icon_screen.iter().find(|(n, _, _)| n == &it.name))
            {
                Some((_, x, y)) => (*x - it.to.0).abs() > 2 || (*y - it.to.1).abs() > 2,
                None => true,
            };
            if need_move {
                moves.push((idx, it.to.0, it.to.1));
                // 记下目标：后续同步 / 预检据此核验真实位置是否真的落在目标格
                // （被驱动或被 Explorer 回滚时重新提交，见 reconcile_free_position）；
                // 这是一次全新的落位目标，重置之前累计的重试次数
                self.move_pending.insert(it.name.clone(), (it.to, now));
                self.free_move_tries.remove(&it.name);
            } else {
                self.move_pending.remove(&it.name);
                self.free_move_tries.remove(&it.name);
            }
            self.expected.insert(it.name.clone(), it.to);
            if let Some(pos) = self.icon_screen_idx.get(&it.name).copied() {
                self.icon_screen[pos].1 = it.to.0;
                self.icon_screen[pos].2 = it.to.1;
            }
        }
        if !moves.is_empty() {
            // 绝不因 drive_at_target() 跳过提交：它只说明 DLL 调过 SelectAndPositionItems，
            // 不保证 Explorer 随后保留了最终位置（拖放收尾 / 视图刷新会把它回滚回旧格）。
            // 异步写入幂等，多写一次坐标的代价远小于图标停在旧格不回来。
            self.submit_moves(&moves);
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

    /// 4 颗自由图标（a 留在首格，b/c 各前移一格，d 跨列左上）：screen 高 400 → 每列 3 行。
    fn wave_app() -> App {
        let mut a = App::new(Config::default(), PathBuf::new(), None, None, crate::app::test_util::test_env());
        a.monitors.clear();
        a.cell_w = 76;
        a.cell_h = 100;
        a.screen = (228, 400);
        a.work_area = (0, 0, 228, 400);
        a.icon_screen = vec![
            ("a".to_string(), 14, 2),
            ("b".to_string(), 14, 202),
            ("c".to_string(), 14, 302),
            ("d".to_string(), 90, 202),
        ];
        a.rebuild_icon_screen_index();
        a.icon_indices = [("a".to_string(), 0), ("b".to_string(), 1), ("c".to_string(), 2), ("d".to_string(), 3)]
            .into_iter()
            .collect();
        a.free_anchor = Some((14, 2));
        a
    }

    #[test]
    fn auto_sort_staggers_icons_and_scales_duration_by_distance() {
        let mut a = wave_app();
        let t0 = Instant::now();
        a.plan_free_avoidance(t0);
        assert_eq!(a.avoid.len(), 3, "a 已在首格不动，b/c/d 需要补位");
        let item = |a: &App, n: &str| a.avoid.iter().find(|i| i.name == n).unwrap().clone();
        let (b, c, d) = (item(&a, "b"), item(&a, "c"), item(&a, "d"));
        assert_eq!(b.to, (14, 102));
        assert_eq!(c.to, (14, 202));
        assert_eq!(d.to, (90, 2), "d 从第二列底部补到第二列顶部");
        // 错峰：队列里越靠前越早起步（b=0 / c=20ms / d=40ms，步长大于 16ms 帧节拍，逐帧依次起步）
        assert_eq!(b.start, t0);
        assert_eq!(c.start, t0 + std::time::Duration::from_millis(20));
        assert_eq!(d.start, t0 + std::time::Duration::from_millis(40));
        // 缓动与时长：自动补位用 ease-in-out-cubic，位移越大时长越长
        assert_eq!((b.ease, c.ease, d.ease), (Ease::InOutCubic, Ease::InOutCubic, Ease::InOutCubic));
        assert!(d.ms > b.ms, "跨列长距离位移时长应长于单格补位: b={} d={}", b.ms, d.ms);
        // 缓入缓出：起步很轻（10ms 时位移不到 1px），中段才是主要滑行
        assert!(b.ms >= 245 && b.ms <= 265, "单格补位约 250ms: {}", b.ms);
        // 还没轮到起步的图标保持原位不动，先起步的已经在滑
        let t_early = t0 + std::time::Duration::from_millis(10);
        assert_eq!(c.current(t_early), c.from, "错峰延迟期间 c 不应提前移动");
        assert_eq!(d.current(t_early), d.from, "错峰延迟期间 d 不应提前移动");
        let t_b = t0 + std::time::Duration::from_millis(50);
        assert_ne!(b.current(t_b), b.from, "先起步的 b 应该已经在滑");
        let t_cd = t0 + std::time::Duration::from_millis(70);
        assert_ne!(c.current(t_cd), c.from, "c 在错峰起步后应已开始滑动");
        assert_ne!(d.current(t_cd), d.from, "d 在错峰起步后应已开始滑动");
    }

    #[test]
    fn drag_takeover_resets_pending_auto_sort_items_to_drag_timing() {
        let mut a = wave_app();
        let t0 = Instant::now();
        a.plan_free_avoidance(t0);
        assert!(a.avoid.iter().any(|i| i.start > t0), "自动补位应存在错峰待起步项");
        // 错峰还没走完就按下拖动围栏：遗留的未来起步 / 长时长 / 缓动必须立刻切成拖动时序
        let t1 = t0 + std::time::Duration::from_millis(10);
        a.drag = Some(DragState {
            fence_id: 1,
            kind: DragKind::Move,
            start_cursor: (0, 0),
            start_x: 0,
            start_y: 0,
            start_w: 76,
            start_h: 100,
            start_collapsed: false,
            snap_w: None,
            snap_h: None,
            last_w: None,
            last_h: None,
        });
        a.plan_free_avoidance(t1);
        for it in &a.avoid {
            assert_eq!(it.start, t1, "{} 应立刻起步", it.name);
            assert_eq!(it.ms, REFLOW_MS, "{} 应切回拖动时长", it.name);
            assert_eq!(it.ease, Ease::Cubic, "{} 应切回拖动缓动", it.name);
        }
    }

    #[test]
    fn drag_follow_avoidance_stays_immediate_without_stagger() {
        let mut a = wave_app();
        a.drag = Some(DragState {
            fence_id: 1,
            kind: DragKind::Move,
            start_cursor: (0, 0),
            start_x: 0,
            start_y: 0,
            start_w: 76,
            start_h: 100,
            start_collapsed: false,
            snap_w: None,
            snap_h: None,
            last_w: None,
            last_h: None,
        });
        let t0 = Instant::now();
        a.plan_free_avoidance(t0);
        assert_eq!(a.avoid.len(), 3);
        for it in &a.avoid {
            assert_eq!(it.start, t0, "拖动跟随不错的错峰：当拍立即起步跟手");
            assert_eq!(it.ms, REFLOW_MS);
            assert_eq!(it.ease, Ease::Cubic);
        }
    }

    #[test]
    fn commit_free_avoidance_records_pending_target_for_verification() {
        let mut a = avoid_app();
        let t0 = Instant::now();
        a.plan_free_avoidance(t0);
        let to = a.avoid[0].to;
        // 走完补间进入提交阶段（无桌面 / 无驱动 → 直接提交）
        let done = t0 + std::time::Duration::from_millis(400);
        assert!(!a.tick_free_avoidance(done));
        assert!(a.avoid.is_empty(), "提交后避让名单应清空");
        assert_eq!(a.expected.get("moved"), Some(&to), "提交后期望位置应写成目标格");
        let (target, _) = a
            .move_pending
            .get("moved")
            .copied()
            .expect("提交了真实移动的自由图标必须记录目标，后续同步才能核验是否被回滚");
        assert_eq!(target, to);
        assert!(!a.free_move_tries.contains_key("moved"), "首次提交不应计为重试");
    }
}
