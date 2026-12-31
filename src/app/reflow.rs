//! 缩放换行时的图标平滑重排。
//!
//! 宽度变化会改变 `cols_for`，部分图标要从旧列/旧行挪到新格子（例如变窄后溢出到第二排、
//! 拉宽后回到第一排补位）。拖动/缩放围栏期间图标由 DLL 按 `pins` 绘制，这里给每颗需要移动的
//! 图标记一条 180ms 的补间（围栏局部坐标），由托盘窗口的 16ms 定时器逐帧写回新的 pins，
//! 画面就呈现为图标平滑滑到新格子，而不是瞬移。纯移动 / 只改高度不会触发补间（局部坐标没变）。

use super::*;

/// 补间到终点后等待 explorer 画完最终帧的最长时间（毫秒）；超时直接收尾，避免卡住
const SLIDE_HOLD_MAX_MS: u64 = 140;

impl App {
    /// 根据新格子（围栏局部坐标）规划补间，返回每颗图标当前应绘制的局部坐标。
    /// 更新 `drawn_local` 目标与 `reflows`：目标没变的进行中补间保留，目标变了就从当前位置重新补间。
    pub(super) fn plan_reflow(
        &mut self,
        id: u32,
        new_locals: &[(String, (i32, i32))],
        now: Instant,
    ) -> Vec<(i32, i32)> {
        let mut list = self.reflows.remove(&id).unwrap_or_default();
        let mut out = Vec::with_capacity(new_locals.len());
        for (name, to) in new_locals {
            let cur = list.iter().find(|r| &r.name == name);
            let cur_pos = cur.map(|r| r.current_local(now));
            let cur_to = cur.map(|r| r.to);
            let keep_running = cur_pos.is_some() && cur_to == Some(*to);
            if !keep_running {
                list.retain(|r| &r.name != name);
                // 起点：进行中补间的当前位置 > 上次目标位置 > 无（新图标不补间）
                let from = cur_pos.or_else(|| self.drawn_local.get(name).copied());
                if let Some(from) = from
                    && from != *to {
                        list.push(ReflowItem { name: name.clone(), from, to: *to, start: now });
                    }
            }
            self.drawn_local.insert(name.clone(), *to);
            let pos = if keep_running {
                cur_pos.unwrap_or(*to)
            } else {
                list.iter()
                    .find(|r| &r.name == name)
                    .map(|r| r.current_local(now))
                    .unwrap_or(*to)
            };
            out.push(pos);
        }
        list.retain(|r| new_locals.iter().any(|(n, _)| n == &r.name));
        if !list.is_empty() {
            self.reflows.insert(id, list);
        }
        out
    }

    /// 清空所有换行补间（围栏拖动结束提交真实位置时调用）；若拖放滑动补间还在跑，
    /// 一并把它的真实位置提交掉，避免留下带 pins 的半截动画。
    /// 只清理围栏拖动与换行补间自己的 pins 分组，绝不动自由图标避让分组的 pins。
    pub fn stop_reflows(&mut self) {
        let ids: Vec<u32> = self.reflows.keys().copied().collect();
        self.reflows.clear();
        for id in ids {
            self.clear_pin_group(id);
        }
        self.clear_pin_group(crate::dock::PIN_GROUP_FENCE_MOVE);
        self.finish_slides();
    }

    /// 立即结束拖放滑动补间：提交真实位置并撤掉本来源的 pins。
    /// 后台异步写入时钉子延后到移动落地再撤（`clear_pin_group`），避免真实位置未就位先撤钉闪回。
    pub fn finish_slides(&mut self) {
        self.slides_hold = None;
        if self.slides.is_empty() {
            return;
        }
        let slides = std::mem::take(&mut self.slides);
        // 无论驱动是否已「到位」都提交一次真实位置：`drive_at_target()` 只表示 DLL 消费了
        // 最后一帧，不代表 Explorer 随后不会把它回滚（拖放收尾 / 视图刷新都会把图标写回旧位，
        // 实测拖入图标先滑进格子又在 ~300ms 后被弹回原位）。异步写入幂等，多写一次的代价
        // 远小于图标停在半截位置一直不落位。
        let moves: Vec<(i32, i32, i32)> = slides.iter().map(|s| (s.idx, s.to.0, s.to.1)).collect();
        self.submit_moves(&moves);
        // 核验宽限从真正提交这一刻算起：补间滑行、错峰等待、等回执可能已经花掉几百毫秒，
        // 若仍按同步/记账时刻算，会在 Explorer 还没完成移动补间时就误判偏离而重复提交
        let now = Instant::now();
        for (name, v) in self.move_pending.iter_mut() {
            if let Some(&idx) = self.icon_indices.get(name)
                && slides.iter().any(|s| s.idx == idx && s.to == v.0)
            {
                v.1 = now;
            }
        }
        self.clear_pin_group(crate::dock::PIN_GROUP_SLIDE);
    }

    /// 拖放滑动补间进行中？（期间全量同步与落位复核都要让路，别打断动画）
    pub fn sliding(&self) -> bool {
        !self.slides.is_empty()
    }

    /// 正在滑动的图标 ListView 索引（绘制裁剪要把它们当归属图标保留在面板之上，
    /// 否则拖出围栏的图标滑过面板时会被面板盖住）
    pub fn sliding_indices(&self) -> Vec<u32> {
        self.slides.iter().map(|s| s.idx as u32).collect()
    }

    /// 按当前插值位置写 pins（屏幕坐标转 ListView 客户区坐标），只写拖放滑动分组
    pub(super) fn publish_slide_pins(&mut self, now: Instant) {
        let Some(lv_o) = self.desk.as_ref().map(|d| d.lv_origin) else { return };
        let mut pins = std::mem::take(&mut self.pin_scratch);
        pins.clear();
        pins.reserve(self.slides.len());
        for s in &self.slides {
            // 错峰还没起步的图标保持真实位置不动，不必每帧重复下发同一个坐标
            if now < s.start {
                continue;
            }
            let p = s.current(now);
            pins.push((s.idx, p.0 - lv_o.0, p.1 - lv_o.1));
        }
        crate::dock::set_pin_group(crate::dock::PIN_GROUP_SLIDE, &pins);
        pins.clear();
        self.pin_scratch = pins;
    }

    /// 推进所有进行中的补间：到期清掉，并把当前插值位置重新写进 pins。
    /// 返回是否还有补间在跑（false 时调用方停表）。
    pub fn tick_reflows(&mut self) -> bool {
        let now = Instant::now();
        let mut more = false;
        if !self.slides.is_empty() {
            if self.slides.iter().all(|s| s.done(now)) {
                // 补间到终点：先把钉子落到最终格子并等 explorer 真正按这一版画完一帧，
                // 钩子在这一帧截下的定格像素才是最终排布画面（直接撤钉子的话截到的是
                // 补间中途的位置，会叠在真实图标上形成重影）
                self.publish_slide_pins(now);
                crate::dock::flush();
                let cur = crate::dock::current_version();
                let (ver, started) = match self.slides_hold {
                    Some((v, t)) if v == cur => (v, t),
                    _ => {
                        self.slides_hold = Some((cur, now));
                        (cur, now)
                    }
                };
                let painted = crate::dock::painted_version();
                let reached = painted.wrapping_sub(ver) as i32 >= 0;
                // 驱动模式下 painted 只代表面板/裁剪画完；真实图标位置还要等 DLL 消费到最新一帧
                let settled = reached && crate::dock::drive_settled();
                if !settled && started.elapsed().as_millis() < SLIDE_HOLD_MAX_MS as u128 {
                    more = true;
                } else {
                    // 动画收尾：提交真实位置再撤 pins，由钩子的定格像素覆盖 Explorer 的移动补间
                    self.finish_slides();
                }
            } else {
                self.publish_slide_pins(now);
                more = true;
            }
        }
        let ids: Vec<u32> = self.reflows.keys().copied().collect();
        let mut finished: Vec<u32> = Vec::new();
        for id in &ids {
            let done = self.reflows.get(id).map(|l| l.iter().all(|r| r.done(now))).unwrap_or(true);
            if done {
                self.reflows.remove(id);
                finished.push(*id);
            }
        }
        for id in finished {
            // 换行补间在拖动期间结束时不能立刻撤 pins：图标真实位置还没提交到格子（提交在松手时），
            // 撤了会让图标掉回上一拍的旧位置闪一下。保留 pins 在最终格；松手时由 stop_reflows 统一清。
            if self.drag.is_none() {
                self.publish_reflow_pins(id, now);
                self.clear_pin_group(id);
            } else {
                self.publish_reflow_pins(id, now);
            }
        }
        if !self.reflows.is_empty() {
            // 剩下的补间逐围栏发布当前帧位置
            for &id in &ids {
                if self.reflows.contains_key(&id) {
                    self.publish_reflow_pins(id, now);
                }
            }
            more = true;
        }
        // 自由图标避让补间与上面互不干扰，各自维护 pins 分组与真实位置提交
        if self.tick_free_avoidance(now) {
            more = true;
        }
        more
    }

    /// 按「进行中补间当前位置（没有补间就用目标格子）」重写某围栏的 pins
    fn publish_reflow_pins(&mut self, id: u32, now: Instant) {
        // 只读借用配置，不克隆整份 FenceConfig（含标题与全部图标名）：16ms 动画每拍都会调用
        let Some(lv_o) = self.desk.as_ref().map(|d| d.lv_origin) else { return };
        let mut pins = std::mem::take(&mut self.pin_scratch);
        pins.clear();
        if let Some(f) = self.fence(id) {
            let list = self.reflows.get(&id);
            for name in &f.icons {
                let Some(&idx) = self.icon_indices.get(name) else { continue };
                let local = list
                    .and_then(|l| l.iter().find(|r| &r.name == name))
                    .map(|r| r.current_local(now))
                    .or_else(|| self.drawn_local.get(name).copied())
                    .unwrap_or((0, 0));
                let sx = f.x + local.0;
                let sy = f.y + local.1;
                pins.push((idx, sx - lv_o.0, sy - lv_o.1));
            }
        }
        crate::dock::set_pin_group(id, &pins);
        pins.clear();
        self.pin_scratch = pins;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn app_with_icons() -> App {
        let cfg = Config {
            fences: vec![FenceConfig {
                id: 1,
                title: "f1".into(),
                x: 100,
                y: 100,
                w: 324,
                h: 161,
                icons: (0..4).map(|i| format!("i{i}")).collect(),
                ..Default::default()
            }],
            ..Default::default()
        };
        App::new(cfg, PathBuf::new(), None, None, crate::app::test_util::test_env())
    }

    #[test]
    fn plan_reflow_starts_from_old_cells_and_slides_wrapped_icons() {
        let mut app = app_with_icons();
        let old = [(12, 46), (87, 46), (162, 46), (237, 46)];
        for (i, p) in old.iter().enumerate() {
            app.drawn_local.insert(format!("i{i}"), *p);
        }
        // 宽度变窄成 2 列：i0/i1 留在原位，i2/i3 换到第二行
        let new_locals = vec![
            ("i0".to_string(), (12, 46)),
            ("i1".to_string(), (87, 46)),
            ("i2".to_string(), (12, 149)),
            ("i3".to_string(), (87, 149)),
        ];
        let now = Instant::now();
        let out = app.plan_reflow(1, &new_locals, now);
        // 第一帧：换行的图标仍从旧位置起步（补间起点），未动的图标原地
        assert_eq!(out[0], (12, 46));
        assert_eq!(out[1], (87, 46));
        assert_eq!(out[2], (162, 46));
        assert_eq!(out[3], (237, 46));
        assert_eq!(app.reflows.get(&1).map(|v| v.len()), Some(2));

        // 中途应处于旧格与新格之间
        if let Some(list) = app.reflows.get_mut(&1) {
            for r in list.iter_mut() {
                r.start = Instant::now() - std::time::Duration::from_millis(90);
            }
        }
        assert!(app.tick_reflows());
        if let Some(list) = app.reflows.get(&1) {
            let p = list[0].current_local(Instant::now());
            assert!(p.0 > 12 && p.0 < 162 && p.1 > 46 && p.1 < 149);
        }
        // 到期收尾：补间清空，绘制锚点落在新格子
        if let Some(list) = app.reflows.get_mut(&1) {
            for r in list.iter_mut() {
                r.start = Instant::now() - std::time::Duration::from_millis(300);
            }
        }
        assert!(!app.tick_reflows());
        assert!(app.reflows.is_empty());
        assert_eq!(app.drawn_local.get("i2"), Some(&(12, 149)));
        assert_eq!(app.drawn_local.get("i3"), Some(&(87, 149)));
    }

    #[test]
    fn plan_reflow_without_local_change_starts_no_animation() {
        let mut app = app_with_icons();
        let locals: Vec<(String, (i32, i32))> = (0..4)
            .map(|i| (format!("i{i}"), (12 + (i % 4) * 75, 46)))
            .collect();
        for (n, p) in &locals {
            app.drawn_local.insert(n.clone(), *p);
        }
        let out = app.plan_reflow(1, &locals, Instant::now());
        assert_eq!(out, locals.iter().map(|(_, p)| *p).collect::<Vec<_>>());
        assert!(!app.reflows.contains_key(&1));
    }

    #[test]
    fn finish_slides_refreshes_pending_grace_from_submit_time() {
        let mut app = app_with_icons();
        let old = Instant::now() - std::time::Duration::from_millis(2_000);
        app.icon_indices.insert("i0".to_string(), 0);
        app.icon_indices.insert("i1".to_string(), 1);
        app.icon_indices.insert("other".to_string(), 9);
        app.move_pending.insert("i0".to_string(), ((12, 46), old));
        app.move_pending.insert("i1".to_string(), ((12, 46), old)); // 目标对不上
        app.move_pending.insert("other".to_string(), ((12, 46), old)); // 索引对不上
        app.slides = vec![SlideItem {
            idx: 0,
            from: (0, 0),
            to: (12, 46),
            start: Instant::now(),
            ms: SLIDE_MS,
            ease: Ease::Cubic,
        }];
        app.finish_slides();
        assert!(app.slides.is_empty());
        assert!(app.move_pending.get("i0").unwrap().1 > old, "滑行提交后核验宽限应从提交时刻重算");
        assert_eq!(app.move_pending.get("i1").unwrap().1, old, "目标不一致的记录不能刷新");
        assert_eq!(app.move_pending.get("other").unwrap().1, old, "索引对不上的记录不能刷新");
    }
}
