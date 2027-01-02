//! 轮询与落位复核的轻量预检输入收集。

use super::*;

/// `owned_probe_inputs` 的返回值：(立即全量, 待核验自由图标清单, 归属图标清单)
type OwnedProbeInputs = (bool, Vec<(i32, i32, i32)>, Vec<(i32, i32, i32)>);
/// 周期兜底全量复核的最小间隔（毫秒）：按时间节流而不是拍数。右键后的快速警戒窗口
/// 每 120ms 一拍，按拍数（每 4 拍）会变成每 0.48s 全量跨进程读一次整桌图标，
/// 把 explorer UI 线程打满导致桌面整体发卡；
/// 兜底复核只需要覆盖 Shell 复位 / 改名这类低频变化，6s 足够。
const FULL_POLL_INTERVAL_MS: u64 = 6000;

impl App {
    /// 轻量落位复核：只看归属图标 / 有目标待核验的自由图标的实时位置是否偏离期望
    /// （且不在 Explorer 补间宽限期内），不读图标名 / 文字。落位复核拍用它决定要不要再做一次全量同步。
    pub fn owned_sync_needed(&self) -> bool {
        if self.sliding() {
            return false;
        }
        if self.desk.is_none() {
            return false;
        }
        let now = Instant::now();
        for f in &self.cfg.fences {
            for name in &f.icons {
                // 拖向回收站等待删除中的图标：位置本来就不在格子上，不算异常
                if self.recycling.contains_key(name) {
                    continue;
                }
                let Some(&idx) = self.icon_indices.get(name) else { return true };
                let Some(&(ex, ey)) = self.expected.get(name) else { continue };
                let Some((px, py)) = self.desk_icon_position(idx) else { return true };
                if (px - ex).abs() > 2 || (py - ey).abs() > 2 {
                    let grace = self
                        .move_pending
                        .get(name)
                        .map(|&((tx, ty), t)| {
                            (tx, ty) == (ex, ey)
                                && now.saturating_duration_since(t).as_millis() < MOVE_GRACE_MS as u128
                        })
                        .unwrap_or(false);
                    if !grace {
                        return true;
                    }
                }
            }
        }
        // 提交过目标位置的自由图标同样要复核：被 Explorer 回滚后必须能被发现并重新落位
        let owned: HashSet<&str> = self
            .cfg
            .fences
            .iter()
            .flat_map(|f| f.icons.iter().map(String::as_str))
            .collect();
        for (name, &((tx, ty), t)) in &self.move_pending {
            if owned.contains(name.as_str())
                || self.recycling.contains_key(name.as_str())
                || self.expected.get(name) != Some(&(tx, ty))
            {
                continue;
            }
            // 宽限期内的偏离交给 Explorer 自己走完补间，不算异常
            if now.saturating_duration_since(t).as_millis() < MOVE_GRACE_MS as u128 {
                continue;
            }
            let Some(&idx) = self.icon_indices.get(name) else { continue };
            let Some((px, py)) = self.desk_icon_position(idx) else { return true };
            if (px - tx).abs() > 2 || (py - ty).abs() > 2 {
                return true;
            }
        }
        false
    }

    /// 距上次成功应用全量同步过去了多少毫秒（从未同步过时视为很久以前）
    fn full_poll_age_ms(&self, now: Instant) -> u64 {
        match self.last_full_sync {
            Some(t) => now.saturating_duration_since(t).as_millis().min(u64::MAX as u128) as u64,
            None => u64::MAX,
        }
    }

    /// 1500ms 轮询的轻量预检（后台线程不可用时的同步兜底）：桌面图标数量变了、归属图标偏离
    /// 期望位置，或距上次全量同步超过 6s（时间节流，不随轮询频率加速），才做全量跨进程读取。
    pub fn poll_sync_needed(&mut self) -> bool {
        if self.desk.is_none() {
            return false;
        }
        let Some(count) = self.desk_icon_count() else { return false };
        let now = Instant::now();
        count != self.known.len()
            || self.full_poll_age_ms(now) >= FULL_POLL_INTERVAL_MS
            || self.owned_sync_needed()
            || self.recycling_due(now)
    }

    /// 异步轮询预检的输入收集（纯内存）：节拍计数 + 需要复核位置的归属图标清单。
    /// 实际向 explorer 的查询由后台桌面 I/O 线程完成，主线程绝不阻塞。
    pub fn prepare_poll_spec(&mut self) -> Option<PollSpec> {
        self.desk.as_ref()?;
        let now = Instant::now();
        let age = self.full_poll_age_ms(now);
        // 全量复核一律按「距上次全量同步的毫秒数」节流：
        // 右键菜单后的 120ms 快速警戒窗口里只做轻量预检（数量 + 归属图标位置），
        // 绝不在每拍都去跨进程读整桌图标——那会把 explorer UI 线程打满，桌面整体发卡。
        // 新自由图标观察窗口（新建 / 改名）同样限制为最多每 200ms 一次全量。
        let watch = self.free_watch_ticks > 0 && age >= FREE_WATCH_INTERVAL_MS;
        let force_full = age >= FULL_POLL_INTERVAL_MS || watch;
        if watch {
            self.free_watch_ticks -= 1;
        }
        let (immediate, free_pending, mut owned) = self.owned_probe_inputs();
        // 周期兜底 / 右键警觉的轻量预检只用来发现「成批位移」（Explorer 原生排序、Shell 复位）：
        // 从归属图标里均匀抽 8 颗就够，不必每拍把几十颗归属图标逐个跨进程查位置。
        // 右键警觉窗口是 120ms/拍，全量查会把 explorer UI 线程的跨进程请求打满，桌面整体发卡；
        // 落位后的逐颗确认仍走 `prepare_owned_probe`（全量 owned 列表）。
        // 待核验的自由图标数量很少且是「刚提交过目标、必须确认有没有被回滚」的，不参与抽样。
        const POLL_OWNED_SAMPLE: usize = 8;
        if owned.len() > POLL_OWNED_SAMPLE {
            let n = owned.len();
            let sampled: Vec<(i32, i32, i32)> = (0..POLL_OWNED_SAMPLE)
                .map(|k| owned[k * n / POLL_OWNED_SAMPLE])
                .collect();
            owned = sampled;
        }
        let mut probe = free_pending;
        probe.extend(owned);
        Some(PollSpec { known_len: self.known.len(), immediate, force_full, event_full: false, owned: probe })
    }

    /// 拖放收尾复核拍的轻量预检输入：只查需要落位核验的图标是否偏离期望位置（不做每 4 拍全量复核）
    pub fn prepare_owned_probe(&self) -> Option<PollSpec> {
        // 滑动 / 自由图标补位动画进行中不做落位复核：与定时轮询的 busy 判定一致，
        // 避免复核拍请求的同步把动画半途打断或重排
        if self.desk.is_none() || self.sliding() || !self.avoid.is_empty() {
            return None;
        }
        let (immediate, owned) = self.owned_release_probe();
        Some(PollSpec {
            known_len: self.known.len(),
            immediate,
            force_full: false,
            event_full: false,
            owned,
        })
    }

    /// 收尾复核拍的探测清单：只含归属图标（+是否要立即全量）。
    /// 刚提交目标的自由图标此刻多半还在 Explorer 的移动补间里，不能放进复核拍的清单——
    /// 否则拖放尾段（~1s 复核拍）会误报偏离 → 再触发一次全量读取与同步，刚滑好队的
    /// 自由队列又被重排一次（放下后「卡一下」的来源）。自由图标的回滚核验留给
    /// 1500ms 轮询 / 周期兜底（同样带 900ms 宽限，见 owned_sync_needed）。
    pub(super) fn owned_release_probe(&self) -> (bool, Vec<(i32, i32, i32)>) {
        let (immediate, _free_pending, owned) = self.owned_probe_inputs();
        (immediate, owned)
    }

    /// 返回 (立即全量, 待核验自由图标清单, 归属图标清单)
    pub(super) fn owned_probe_inputs(&self) -> OwnedProbeInputs {
        let now = Instant::now();
        // 回收站等待到期（删除被取消 / 失败）：立即全量同步一次放回归位流程
        let mut immediate = self.recycling_due(now);
        let mut owned: Vec<(i32, i32, i32)> = Vec::new();
        let mut owned_names: HashSet<&str> = HashSet::new();
        for f in &self.cfg.fences {
            for name in &f.icons {
                owned_names.insert(name.as_str());
                if self.recycling.contains_key(name) {
                    continue;
                }
                let Some(&idx) = self.icon_indices.get(name) else {
                    immediate = true;
                    continue;
                };
                let Some(&(ex, ey)) = self.expected.get(name) else {
                    continue;
                };
                // 移动宽限期内的偏离不算异常（与 owned_sync_needed 同规则）
                let grace = self
                    .move_pending
                    .get(name)
                    .map(|&((tx, ty), t)| {
                        (tx, ty) == (ex, ey)
                            && now.saturating_duration_since(t).as_millis() < MOVE_GRACE_MS as u128
                    })
                    .unwrap_or(false);
                if grace {
                    continue;
                }
                owned.push((idx, ex, ey));
            }
        }
        // 提交过目标位置的自由图标：宽限期一过就必须核验真实位置（被 Explorer 回滚时靠它发现偏离）
        let mut free_pending: Vec<(i32, i32, i32)> = Vec::new();
        for (name, &((tx, ty), t)) in &self.move_pending {
            if owned_names.contains(name.as_str()) || self.recycling.contains_key(name.as_str()) {
                continue;
            }
            if self.expected.get(name) != Some(&(tx, ty)) {
                continue;
            }
            if now.saturating_duration_since(t).as_millis() < MOVE_GRACE_MS as u128 {
                continue;
            }
            if let Some(&idx) = self.icon_indices.get(name) {
                free_pending.push((idx, tx, ty));
            }
        }
        (immediate, free_pending, owned)
    }
}
