//! app 纯逻辑层 ↔ 平台层的唯一接口。
//!
//! app 层不直接调用 `dock` / `platform` / Win32：所有跨层动作都经这里的函数指针注入，
//! 测试与无平台环境保持 `None`（对应动作退化为无操作 / 零值，与「平台尚未初始化」语义一致）。
//! 时钟 / 名称比较这类有系统语义的纯函数另由下层模块（`crate::desktop`）提供。

use crate::desktop::IconInfo;

/// 平台注入的批量图标移动回调：返回 true 表示已排队，false 退回同步写入
pub type ApplyMovesFn = fn(&[(i32, i32, i32)]) -> bool;
/// 同步写入一批图标移动
pub type ApplyMovesSyncFn = fn(&[(i32, i32, i32)]);
/// 写某一来源分组的钉子
pub type SetPinGroupFn = fn(u32, &[(i32, i32, i32)]);
/// 查询单个图标的屏幕坐标
pub type IconPositionFn = fn(i32) -> Option<(i32, i32)>;

/// 钉子来源分组标识（与共享内存协议里的 group 取值一致；app 层不依赖 dock 模块）
pub const PIN_GROUP_FENCE_MOVE: u32 = u32::MAX;
pub const PIN_GROUP_SLIDE: u32 = u32::MAX - 1;
pub const PIN_GROUP_AVOID: u32 = u32::MAX - 2;

/// 桌面连接派生出的纯数据快照：app 层只持坐标与句柄数值，不持有平台桌面对象。
#[derive(Clone, Copy, Debug, Default)]
pub struct DeskSnapshot {
    /// 桌面宿主窗口（Progman / WorkerW）句柄数值
    pub host: isize,
    /// 图标视图容器（SHELLDLL_DefView）句柄数值
    pub defview: isize,
    /// 桌面图标列表（SysListView32）句柄数值
    pub lv: isize,
    pub host_origin: (i32, i32),
    /// ListView 客户区原点对应的屏幕坐标
    pub lv_origin: (i32, i32),
    /// 桌面图标格步进
    pub spacing: (i32, i32),
}

/// 平台注入回调集合（`Copy`，全部为 `None` 时等同于无平台环境）
#[derive(Clone, Copy, Default)]
pub struct Bridge {
    /// 需要逐帧推进补间时起动画定时器
    pub need_anim_timer: Option<fn()>,
    /// 异步提交一批真实图标移动（返回 true = 已排队）
    pub apply_moves: Option<ApplyMovesFn>,
    /// 同步写入一批真实图标移动（平台未启用后台 I/O 时的兜底 / 退出还原）
    pub apply_moves_sync: Option<ApplyMovesSyncFn>,
    /// 刚提交过真实移动：延长归属错位校验宽限
    pub note_moves_submitted: Option<fn()>,
    /// 写某一来源分组的钉子
    pub set_pin_group: Option<SetPinGroupFn>,
    /// 撤掉某一来源分组的钉子（平台在后台移动未落地时延后撤除）
    pub clear_pin_group: Option<fn(u32)>,
    /// 把累积的脏区 / 钉子发给 explorer 内的钩子
    pub flush: Option<fn()>,
    pub current_version: Option<fn() -> u32>,
    pub painted_version: Option<fn() -> u32>,
    /// 进程内位置驱动是否已消费到最新一帧
    pub drive_settled: Option<fn() -> bool>,
    /// 驱动槽位里尚未被消费的图标项索引
    pub drive_pending_items: Option<fn() -> Vec<i32>>,
    /// explorer 内的绘制钩子是否可用
    pub dock_active: Option<fn() -> bool>,
    /// 关掉桌面「自动排列 / 对齐网格」并返回 (原始标志, 是否成功)
    pub ensure_free_positioning: Option<fn(u32) -> (u32, bool)>,
    /// 全量读回桌面图标（跨进程超时返回 None）
    pub read_icons: Option<fn() -> Option<Vec<IconInfo>>>,
    /// 桌面图标数量
    pub icon_count: Option<fn() -> Option<usize>>,
    /// 单个图标屏幕坐标（落位复核用）
    pub icon_position: Option<IconPositionFn>,
}
