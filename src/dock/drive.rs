use super::*;

pub(super) const DRIVE_CLEAR_WAIT: Duration = Duration::from_millis(2000);

/// 清空 pins 后驱动槽位的收尾动作
#[derive(Debug, PartialEq, Eq)]
pub(super) enum DriveClearStep {
    /// 最后一帧还没被 DLL 消费：保留槽位继续等（`drive_pending` 仍为真，再 kick 一次）
    Wait,
    /// 已消费 / 等待超时：停止下发（清掉下发记录、`drive_count` 置 0），不递增 seq
    Stop,
}

/// 决定 pins 清空时如何收尾驱动槽位（纯决策，便于单测）。
/// `last_sent` 是上一次下发、可能还没被消费的目标帧；`acked` 表示 DLL 已消费到该帧号。
pub(super) fn drive_clear_step(last_sent: &[(i32, i32, i32)], acked: bool, waited: Duration) -> DriveClearStep {
    if last_sent.is_empty() || acked || waited >= DRIVE_CLEAR_WAIT {
        DriveClearStep::Stop
    } else {
        DriveClearStep::Wait
    }
}

/// 把内存视图整体写进共享内存（seqlock：奇数 = 写入中，写完 +1 变偶数）
pub(crate) fn drive_settled() -> bool {
    let Ok(guard) = DOCK.lock() else { return true };
    let Some(d) = guard.as_ref() else { return true };
    if d.shared.is_null() || d.drive_disabled {
        return true;
    }
    unsafe {
        let s = d.shared;
        let mode = std::ptr::read_volatile(std::ptr::addr_of!((*s).drive_mode));
        let failed = std::ptr::read_volatile(std::ptr::addr_of!((*s).drive_failed));
        let seq = std::ptr::read_volatile(std::ptr::addr_of!((*s).drive_seq));
        let done = std::ptr::read_volatile(std::ptr::addr_of!((*s).drive_done_seq));
        // 必须真的消费掉最新帧号才算落定（清钉后槽位仍保留未消费的最后一帧，直到 DLL 落地才置 count=0）。
        mode == 0 || failed != 0 || seq == done
    }
}

/// 注意：不存在「驱动已到位就跳过真实提交」的捷径——`drive_done_seq == drive_seq` 只说明
/// DLL 调过 `SelectAndPositionItems`，不代表 Explorer 随后会保留这个位置（拖放收尾 / 视图刷新
/// 会把图标回滚回旧格）。动画收尾一律照样提交真实位置。
///
/// 驱动槽位里还有没被 DLL 消费的位置帧时，返回该帧涉及的图标项索引（去重）。
/// 这些真实图标马上会被 DLL 挪到目标格：主程序把归属图标摆回格子时据此跳过重复的真实移动提交，
/// 避免 explorer 正忙时移动超时、还把图标判成「在途」而撤掉错位隐藏保护（错位图标被露出）。
pub(crate) fn drive_pending_items() -> Vec<i32> {
    let Ok(guard) = DOCK.lock() else { return Vec::new() };
    let Some(d) = guard.as_ref() else { return Vec::new() };
    if d.shared.is_null() || d.drive_disabled {
        return Vec::new();
    }
    unsafe {
        let s = d.shared;
        for _ in 0..8 {
            let v0 = std::ptr::read_volatile(std::ptr::addr_of!((*s).version));
            if v0 & 1 != 0 {
                continue;
            }
            let mode = std::ptr::read_volatile(std::ptr::addr_of!((*s).drive_mode));
            let failed = std::ptr::read_volatile(std::ptr::addr_of!((*s).drive_failed));
            let seq = std::ptr::read_volatile(std::ptr::addr_of!((*s).drive_seq));
            let done = std::ptr::read_volatile(std::ptr::addr_of!((*s).drive_done_seq));
            let count = std::ptr::read_volatile(std::ptr::addr_of!((*s).drive_count)) as usize;
            let mut out = Vec::new();
            let n = count.min(MAX_PINS);
            for i in 0..n {
                let idx = std::ptr::read_volatile(std::ptr::addr_of!((*s).drive_items[i][0]));
                if idx >= 0 && !out.contains(&idx) {
                    out.push(idx);
                }
            }
            let v1 = std::ptr::read_volatile(std::ptr::addr_of!((*s).version));
            if v0 != v1 {
                continue;
            }
            if mode != 1 || failed != 0 || seq == done {
                return Vec::new();
            }
            return out;
        }
        Vec::new()
    }
}
