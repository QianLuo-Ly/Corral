//! 回收站等待 / 缺失图标清理 / 拖放收尾判定。

use super::*;

/// 拖到回收站后等待 Explorer 完成删除的最长时间（毫秒）：期间该图标不吸附、不被拉回围栏、
/// 不参与补位；删除完成后随缺失清理消失，超时仍存在则视为删除被取消，恢复成普通图标处理
const RECYCLE_HOLD_MS: u64 = 4000;

/// 清理桌面已不存在的归属图标。
/// - `actual` 为空（Explorer 刷新 / 重建桌面视图瞬间偶发读到 0 项）直接跳过，绝不清归属；
/// - 某颗图标这一拍没读到先记入 `pending` 保留归属，连续两拍都缺失才真正移除；
/// - 重新读到则从 `pending` 移出。返回是否真的移除了图标。
pub(super) fn prune_missing_icons(
    fences: &mut [FenceConfig],
    actual: &[(i32, String, i32, i32)],
    pending: &mut HashSet<String>,
) -> bool {
    if actual.is_empty() {
        pending.clear();
        return false;
    }
    // 桌面图标名单建哈希集合：归属图标再多也只查一次，不再对每个图标线性扫一遍 actual
    let present: HashSet<&str> = actual.iter().map(|(_, name, _, _)| name.as_str()).collect();
    let mut still_pending = HashSet::new();
    let mut changed = false;
    for f in fences.iter_mut() {
        let before = f.icons.len();
        f.icons.retain(|n| {
            if present.contains(n.as_str()) {
                return true;
            }
            if pending.contains(n) {
                return false;
            }
            still_pending.insert(n.clone());
            true
        });
        if f.icons.len() != before {
            changed = true;
        }
    }
    *pending = still_pending;
    changed
}

/// 按最新桌面快照更新「拖向回收站等待删除」名单。返回是否应当触发自由图标补位
/// （等待超时但图标仍在桌面 = 删除被取消 / 失败，需要把它放回普通流程重排）。
/// - 名字已不在桌面：删除完成（或已改名），直接移除；
/// - 超时仍在桌面：移除并返回 true；
/// - `actual` 为空快照（Explorer 刷新 / 重建视图瞬间偶发读到 0 项）：不能据此认定删除完成或取消，
///   但已到期的等待项必须清掉，否则 `recycling_due` 永远为真、预检会每拍强制全量同步。
pub(super) fn update_recycling(
    recycling: &mut HashMap<String, Instant>,
    actual: &[(i32, String, i32, i32)],
    now: Instant,
) -> bool {
    if recycling.is_empty() {
        return false;
    }
    if actual.is_empty() {
        recycling.retain(|_, until| now < *until);
        return false;
    }
    let mut cancelled = false;
    recycling.retain(|name, until| {
        if !actual.iter().any(|(_, n, _, _)| n == name) {
            return false;
        }
        if now >= *until {
            cancelled = true;
            return false;
        }
        true
    });
    cancelled
}

impl App {
    /// 回收站等待收尾判定：等待名单清空且缺失归属的两拍确认完成 → 置位 `drop_watch_settled`
    pub(super) fn settle_recycle_watch(&mut self) {
        if self.recycle_watch_pending
            && self.recycling.is_empty()
            && self.ownership_missing.is_empty()
        {
            self.recycle_watch_pending = false;
            self.drop_watch_settled = true;
        }
    }

    /// 消费「回收站等待已全部收尾」标记（见 `drop_watch_settled`）。每拍同步开头清零，
    /// 平台层在应用完同步后调用；返回 true 时结束拖放快速观察窗
    pub fn take_drop_watch_settled(&mut self) -> bool {
        std::mem::take(&mut self.drop_watch_settled)
    }

    /// 拖到回收站等待删除的图标是否已超过等待期限（删除被取消 / 失败）：
    /// 预检要立刻触发一次全量同步把它放回普通流程重排，不能干等 6s 兜底轮询
    pub(super) fn recycling_due(&self, now: Instant) -> bool {
        self.recycling.values().any(|&until| now >= until)
    }

    /// 回收站等待登记：读取桌面结果之前先把「拖入回收站」的图标记进等待名单并置位收尾标记，
    /// 这样即使本拍读回失败 / 桌面暂时断开，下一次成功同步仍能按真实名单清理。
    /// 返回当前是否有回收站观察在处理（用于后续收尾判定）。
    pub(super) fn register_recycle_watch(&mut self, drop: Option<&IconDrop>) {
        // 观察窗只能由成功应用的同步收尾；围栏内被删图标第一拍缺失只是登记 pending，
        // 要等第二拍移除归属后才算收尾（见 settle_recycle_watch）
        let recycle_relevant = drop.is_some_and(|d| d.to_recycle_bin)
            || !self.recycling.is_empty()
            || self.recycle_watch_pending;
        if let Some(d) = drop.filter(|d| d.to_recycle_bin) {
            let until = Instant::now() + std::time::Duration::from_millis(RECYCLE_HOLD_MS);
            for n in &d.names {
                // 重复投递同一次拖放不延长等待期限
                self.recycling.entry(n.clone()).or_insert(until);
            }
        }
        if recycle_relevant {
            self.recycle_watch_pending = true;
        }
    }
}
