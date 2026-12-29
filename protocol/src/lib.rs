//! Corral 主程序与注入 explorer 的 `corral_dock` 绘制钩子共用的协议定义：
//! 共享内存布局（`SharedState` / `PanelDraw`）、各类命名约定的后缀与推导函数、容量常量。
//!
//! 单独成 crate 的目的：主程序只需要这些纯数据结构，不应把整份 DLL 钩子代码编成 rlib 链进来；
//! 布局是 `#[repr(C)]` 的跨进程 ABI，两端共用同一份定义才能保证字节对齐一致。

// ---------------------------------------------------------------- 与 Corral 约定的共享协议

/// DLL 内部使用的各类名字（共享内存名 / 消息窗口类名 / 注册消息名）。
///
/// 正式版 DLL 文件名固定为 `corral_dock.dll`，名字就是下面这几个常量。
/// 开发时把新构建拷成 `corral_dock_devN.dll` 再注入：名字随文件名走，就能在不重启 explorer 的
/// 情况下让新代码生效，旧钩子（Corral 已退出、共享状态为空）保持中性，互不干扰。
#[derive(Clone, Debug)]
pub struct Names {
    pub shared: String,
    pub wnd: String,
    pub msg: String,
    /// 「已重绘」回执消息名
    pub ack: String,
    /// 桌面图标增删事件通知消息名（DLL → 主程序）
    pub changed: String,
}

pub const SHARED_SUFFIX: &str = "Local\\CorralDockShared";
pub const WND_SUFFIX: &str = "CorralDockWnd";
pub const MSG_SUFFIX: &str = "CorralDockClipChanged-3F2A";
/// 回执消息的注册名 = 裁剪通知消息名 + 这个后缀
pub const ACK_SUFFIX: &str = "-Ack";
/// 桌面图标增删事件通知消息名后缀
pub const DESK_CHANGED_SUFFIX: &str = "-DeskChanged";

/// 按 DLL 文件名（不含扩展名）推导各类名字
pub fn names_for(stem: &str) -> Names {
    let stem = stem.to_ascii_lowercase();
    if stem == "corral_dock" || stem == "libcorral_dock" {
        return Names {
            shared: "Local\\CorralDockShared6".to_string(),
            wnd: WND_SUFFIX.to_string(),
            msg: MSG_SUFFIX.to_string(),
            ack: format!("{MSG_SUFFIX}{ACK_SUFFIX}"),
            changed: format!("{MSG_SUFFIX}{DESK_CHANGED_SUFFIX}"),
        };
    }
    Names {
        shared: format!("Local\\CorralDockShared6_{stem}"),
        wnd: format!("{WND_SUFFIX}_{stem}"),
        msg: format!("{MSG_SUFFIX}_{stem}"),
        ack: format!("{MSG_SUFFIX}_{ACK_SUFFIX}_{stem}"),
        changed: format!("{MSG_SUFFIX}{DESK_CHANGED_SUFFIX}_{stem}"),
    }
}

/// 把名字转成以 0 结尾的 UTF-16
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 共享内存里最多同时隐藏多少块矩形
pub const MAX_RECTS: usize = 16;
/// 最多同时钉住多少个图标的绘制位置
pub const MAX_PINS: usize = 64;
/// 最多同时标记多少个归属图标（允许画在面板之上的项）
pub const MAX_KEEP: usize = 256;
/// 一次重绘请求最多带多少块脏矩形
pub const MAX_DIRTY: usize = 32;
/// `"CRL6"`（布局版本 6：裁剪 / 钉子 / 面板 / 归属图标 / 隐藏箭头，全部绘制描述）
pub const MAGIC: u32 = 0x4352_4C36;
/// `keep_flags` 标志位：该项属于非当前桌面页的围栏，整项隐藏（不绘制、不参与命中）
pub const KEEP_FLAG_HIDDEN: u8 = 1;
/// 最多同时绘制多少个围栏面板
pub const MAX_PANELS: usize = 12;
/// 共享内存里留给面板图像（壁纸背景 + 双缓冲面板帧）的字节数（虚拟保留，按需提交）
pub const IMG_REGION_BYTES: usize = 1024 * 1024 * 1024;

/// 共享内存里一个围栏面板的绘制描述：DLL 在桌面列表视图绘制开始时先把「壁纸背景 + 当前面板帧」画进同一个 DC，
/// 再让 Explorer 画图标（按同一份快照里的隐藏矩形裁剪被面板盖住的图标），同一遍绘制里原子完成。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct PanelDraw {
    pub id: u32,
    /// bit0 = 需要绘制
    pub flags: u32,
    /// 围栏整块屏幕坐标 (x, y, w, h)：背景图范围也是这块
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    /// 当前可见面板高度（<= h）
    pub vis_h: i32,
    /// 当前帧像素（w × vis_h，0xFFRRGGBB）在共享内存里的字节偏移
    pub img_off: u32,
    /// 壁纸背景像素（w × h，0xFFRRGGBB）的字节偏移
    pub bd_off: u32,
}

impl PanelDraw {
    pub const EMPTY: PanelDraw = PanelDraw {
        id: 0,
        flags: 0,
        x: 0,
        y: 0,
        w: 0,
        h: 0,
        vis_h: 0,
        img_off: 0,
        bd_off: 0,
    };

    /// 像素区 `[off, off + w*h*4)` 是否完整落在共享映射（`total` 字节）内。
    /// 面板描述符来自跨进程共享内存，DLL 绘制前必须校验，避免异常描述符导致越界读。
    pub fn pixels_fit(off: u32, w: i32, h: i32, total: usize) -> bool {
        if w <= 0 || h <= 0 {
            return false;
        }
        let Some(bytes) = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(4)) else {
            return false;
        };
        (off as usize).checked_add(bytes).is_some_and(|end| end <= total)
    }
}

/// Corral 与本 DLL 共享的裁剪状态（放在命名文件映射里，双方按同一布局读写）
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SharedState {
    /// 固定为 MAGIC，用于校验映射内容
    pub magic: u32,
    /// seqlock 版本：Corral 每次写入前 +1（奇数 = 写入中），写完再 +1（偶数 = 稳定）
    pub version: u32,
    /// 隐藏矩形数量（不超过 MAX_RECTS）
    pub hidden_count: u32,
    /// 钉住图标数量（不超过 MAX_PINS）
    pub pin_count: u32,
    /// 需要隐藏的**屏幕坐标**矩形 (x, y, w, h)：图标与它们相交的部分不绘制
    pub hidden: [[i32; 4]; MAX_RECTS],
    /// 「钉住绘制位置」的图标：(ListView 项索引, 目标客户区 x, 目标客户区 y)。
    /// 拖动/缩放围栏期间，Corral 不去搬真实图标（Explorer 会给图标做一段自己的补间动画，
    /// 图标会慢面板半拍），而是让这些图标**画在**目标位置上：面板拖到哪，图标就跟到哪，
    /// 松手后再一次性提交真实位置，提交触发的补间也被钉住抵消。
    pub pins: [[i32; 3]; MAX_PINS],
    /// 待重绘脏区数量（`dirty` 里有效条目数）
    pub dirty_count: u32,
    /// 非 0 = 整张列表都要重画（脏区太多或主动要求全量）
    pub dirty_full: u32,
    /// 待重绘脏区 (l, t, r, b)，**ListView 客户区坐标**
    pub dirty: [[i32; 4]; MAX_DIRTY],
    /// Corral 托盘窗口句柄：钩子重绘完成后向它回执「已按版本 N 画完」（0 = 不回执）
    pub ack_hwnd: isize,
    /// 写入方（Corral 主进程）PID：钩子用它快速发现 Corral 已被强杀/停止，自动清理残留
    pub owner_pid: u32,
    pub _pad_owner: u32,
    /// 钩子最近一次完整画完的共享版本（诊断）
    pub painted_version: u32,
    /// 钩子最近一次在绘制中应用的裁剪版本（诊断，同 painted_version）
    pub seen_version: u32,
    /// 本 DLL 最近一次收到通知的时刻（GetTickCount64），供超时自保与诊断
    pub last_msg_tick: u64,
    /// 本 DLL 最近一次完成重绘的时刻
    pub last_clip_tick: u64,
    /// 本 DLL 最近一次因命中隐藏区域而把点击/命中让给下层窗口的时刻
    pub last_passthrough_tick: u64,
    /// 需要 DLL 绘制到桌面列表视图里的面板数量
    pub panel_count: u32,
    pub _pad_panels: u32,
    pub panels: [PanelDraw; MAX_PANELS],
    /// 归属图标（允许画在面板之上的 ListView 项索引）
    pub keep_count: u32,
    pub _pad_keep: u32,
    pub keep: [u32; MAX_KEEP],
    /// Corral 主进程可执行文件路径（UTF-16，0 结尾）：Corral 被强杀/IDE 停止后，
    /// 钩子据此拉起 `corral --arrange` 帮桌面图标自动整理回左侧（优雅退出时置空，避免重复整理）
    pub owner_exe: [u16; 260],
    /// 每个归属图标所属围栏的有效格子宽高（像素，与 `keep` 下标一一对应；0 = 该项不裁剪标签）。
    /// `spacing_scale` 是逐围栏设置，单个全局格子尺寸表达不了，所以逐项携带。
    pub keep_cell_w: [i16; MAX_KEEP],
    pub keep_cell_h: [i16; MAX_KEEP],
    /// 每个归属图标的标志位（与 `keep` 下标一一对应，位定义见 `KEEP_FLAG_*`）。
    /// 非当前页围栏的归属图标用 `KEEP_FLAG_HIDDEN` 单独标记，不再依赖几何隐藏矩形
    /// （避免跨页围栏位置重叠时把当前页围栏的图标一并裁掉）
    pub keep_flags: [u8; MAX_KEEP],
    /// 非 0 = 隐藏桌面快捷方式箭头：DLL 把桌面 ListView 项状态里的 overlay 位（0xF00，
    /// 索引等于 SHGetIconOverlayIndexW(NULL, IDO_SHGIOI_LINK)）清零，关闭 / 退出时写回。
    pub hide_arrows: u32,

    // ---- 进程内位置驱动（布局版本 7）：图标位置权威从主进程搬进 explorer 内的 dock DLL ----
    // 追加在结构末尾，旧版 DLL 按旧布局读取时不会越界，天然向前兼容。
    /// 0 = 旧路径（pins 骗绘制 + ghost 定格），1 = DLL 进程内逐帧推进真实图标位置。
    /// DLL 在无法获取进程内 IFolderView 或位置读回持续偏离时自动置 drive_failed 并回退。
    pub drive_mode: u32,
    /// 主程序每发布一帧新位置 +1；DLL 只处理比 drive_done_seq 更新的帧。
    pub drive_seq: u32,
    /// 本帧要推进的图标数量（<= MAX_PINS）
    pub drive_count: u32,
    /// DLL 已应用的帧序号（诊断 / 回退判定）
    pub drive_done_seq: u32,
    /// 非 0 = DLL 判定进程内位置驱动不可用，主程序应切回旧路径
    pub drive_failed: u32,
    pub _pad_drive: u32,
    /// 逐帧真实位置 (ListView 项索引, 目标客户区 x, 目标客户区 y)
    pub drive_items: [[i32; 3]; MAX_PINS],

    // ---- 归属图标期望位置校验（布局版本 7）：挡住 Explorer 原生排序瞬间的全体暴露 ----
    /// 与 `keep` 下标一一对应的归属图标期望客户区坐标 (x, y)，即 `LVM_GETITEMPOSITION` 的值。
    /// `[i32::MIN, i32::MIN]` = 该项不校验（拖动 / 补间 / 驱动模式，位置由其它机制负责）。
    /// 静止态下 Explorer 原生「排序方式」会把归属图标一起挪到桌面网格，而 `keep` 仅按项索引放行，
    /// 导致所有归属图标在桌面网格上短暂暴露。DLL 比对实际位置与这里，错位时跳过绘制，
    /// 等主程序把它们归位后自然恢复，不新增任何事件源或原生消息拦截。
    pub keep_pos: [[i32; 2]; MAX_KEEP],
}

/// 共享内存头（SharedState）对齐后的字节数，图像区从这里开始
pub const IMG_BASE: usize = (std::mem::size_of::<SharedState>() + 15) & !15;
/// 整个共享内存映射的字节数 = 头 + 图像区
pub const SHARED_TOTAL: usize = IMG_BASE + IMG_REGION_BYTES;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_pixels_must_stay_inside_shared_mapping() {
        let total = SHARED_TOTAL;
        // 正常面板：偏移在图像区内且像素完整落在映射内
        assert!(PanelDraw::pixels_fit(IMG_BASE as u32, 64, 32, total));
        // 刚好贴到映射末尾仍合法，越过 1 字节即拒绝
        let exact = (total - 4 * 4) as u32;
        assert!(PanelDraw::pixels_fit(exact, 4, 1, total));
        assert!(!PanelDraw::pixels_fit(exact + 1, 4, 1, total));
        // 偏移本身越界
        assert!(!PanelDraw::pixels_fit(total as u32, 1, 1, total));
        assert!(!PanelDraw::pixels_fit(u32::MAX, 1, 1, total));
        // 非正尺寸
        assert!(!PanelDraw::pixels_fit(0, 0, 10, total));
        assert!(!PanelDraw::pixels_fit(0, -10, 10, total));
        assert!(!PanelDraw::pixels_fit(0, 10, -10, total));
        // 乘法 / 加法溢出不能回绕成「看起来合法」
        assert!(!PanelDraw::pixels_fit(8, i32::MAX, i32::MAX, total));
        assert!(!PanelDraw::pixels_fit(u32::MAX - 8, 4, 4, total));
    }
}
