//! 桌面图标同步：把归属图标摆到围栏格子、拖动围栏时钉子跟随、还原桌面位置。
//!
//! - `apply`   同步主流程（快照应用、归属落位、自由图标排布与提交、还原桌面位置）
//! - `fence`   拖动 / 缩放围栏与滚轮滚动后的图标同步
//! - `probe`   轮询与落位复核的轻量预检
//! - `recycle` 拖向回收站等待删除 / 缺失图标清理 / 拖放收尾判定
//! - `rename`  围栏内图标原地改名识别与归属接管
//! - `slide`   滑行补间与直接落位拆分
//! - `tests`   单测

use super::*;

mod apply;
mod fence;
mod probe;
mod recycle;
mod rename;
mod slide;

/// 同目标图标移动提交后的宽限期（毫秒）：Explorer 的移动补间还没走完时不要重复提交
const MOVE_GRACE_MS: u64 = 900;
/// 自由图标提交目标位置后，真实位置被回滚时的最大重新提交次数；超过后认领真实位置
const FREE_MOVE_MAX_RETRIES: u8 = 3;
/// 新自由图标观察窗口内两次全量复核的最小间隔（毫秒）：新建文件夹会立刻进入
/// 重命名编辑，用户敲完名字几乎不会再收到桌面事件；改名结束现由预检的编辑态翻转 /
/// 改名通知立即触发全量同步，这里作为事件全丢时的兜底，保留 0.3s 节流避免连续多次
/// 全量跨进程读取压住 explorer。
const FREE_WATCH_INTERVAL_MS: u64 = 300;
/// 新自由图标出现后最多再做几次全量复核（捕捉改名 / 再次变化）
const FREE_WATCH_TICKS: u8 = 2;

#[cfg(test)]
mod tests;
