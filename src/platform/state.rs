//! 平台层共享状态：消息 / 定时器 id、输入快照结构、跨子模块的原子与互斥状态。
//!
//! 这里只放**数据**；行为（窗口过程、钩子分发、定时器逻辑）留在 `platform/mod.rs`
//! 与各职能子模块。子模块统一通过 `use super::*` 访问本文件导出的名字。

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use windows::Win32::Graphics::Gdi::HDC;
use windows::Win32::UI::WindowsAndMessaging::WM_APP;

pub(crate) const CLASS_NAME: &str = "CorralFenceWindow";
pub(crate) const TRAY_CLASS: &str = "CorralTrayWindow";
pub(crate) const SELECT_CLASS: &str = "CorralSelectWindow";
pub(crate) const RENAME_HOST_CLASS: &str = "CorralRenameHost";
pub(crate) const SETTINGS_CLASS: &str = "CorralSettingsWindow";
/// 首次快速隐藏提示窗（「我的图标哪里去了？」）
pub(crate) const QUICK_HIDE_HINT_CLASS: &str = "CorralQuickHideHint";

// ---- 菜单命令 id ----
pub(crate) const CMD_NEW: usize = 1;
pub(crate) const CMD_TOGGLE: usize = 2;
pub(crate) const CMD_OPACITY_UP: usize = 3;
pub(crate) const CMD_OPACITY_DOWN: usize = 4;
pub(crate) const CMD_DELETE: usize = 5;
pub(crate) const CMD_EXIT: usize = 6;
pub(crate) const CMD_ARRANGE: usize = 7;
pub(crate) const CMD_RESTORE: usize = 8;
pub(crate) const CMD_RENAME: usize = 9;
pub(crate) const CMD_TOGGLE_ICONS: usize = 10;
pub(crate) const CMD_RULE: usize = 11;
pub(crate) const CMD_AUTOSTART: usize = 12;
pub(crate) const CMD_LOCK: usize = 15;
pub(crate) const CMD_SETTINGS: usize = 16;
pub(crate) const CMD_CREATE_HERE: usize = 20;
pub(crate) const CMD_CANCEL_CREATE: usize = 21;
/// 围栏右键菜单新增命令
pub(crate) const CMD_VIEW_ROLLUP: usize = 22;
pub(crate) const CMD_EXCLUDE_QUICK_HIDE: usize = 23;
pub(crate) const CMD_COPY_COLOR: usize = 24;
pub(crate) const CMD_PASTE_COLOR: usize = 25;
pub(crate) const CMD_EDIT_COLOR: usize = 26;
pub(crate) const CMD_TOGGLE_FENCE_LOCK: usize = 27;
pub(crate) const CMD_LOCK_ALL: usize = 28;
pub(crate) const CMD_UNLOCK_ALL: usize = 29;
pub(crate) const CMD_CONFIG_CORRAL: usize = 30;
/// Folder Portal：绑定文件夹 / 门户菜单 / 解除绑定
pub(crate) const CMD_PORTAL_BIND: usize = 31;
pub(crate) const CMD_PORTAL_MENU: usize = 32;
pub(crate) const CMD_PORTAL_UNBIND: usize = 33;
/// Tab 组：取消标签组（拆组，成员 tab_group 归 0）
pub(crate) const CMD_UNGROUP_TABS: usize = 34;
/// 不透明度档位 100/90/75/50/25（5 个）
pub(crate) const CMD_OPACITY_BASE: usize = 110;
/// 标题栏位置 自动/顶部/底部（3 个）
pub(crate) const CMD_TITLE_POS_BASE: usize = 120;
/// 调整间距 0.8x/0.9x/1.0x/1.1x/1.2x/1.4x（6 个）
pub(crate) const CMD_SPACING_BASE: usize = 130;
/// 排序方式 9 种（按 `SortMode::ALL` 下标）
pub(crate) const CMD_SORT_BASE: usize = 150;
/// 桌面页切换（托盘 / 桌面菜单「桌面页」子菜单，按 `App::page_list()` 下标，最多 16 页）
pub(crate) const CMD_PAGE_BASE: usize = 160;
/// 围栏右键「移动到页面」子菜单（按 `App::page_list()` 下标，最多 16 页）
pub(crate) const CMD_MOVE_PAGE_BASE: usize = 180;
pub(crate) const CMD_COLOR_BASE: usize = 100;

// ---- 自定义窗口消息 ----
pub(crate) const WM_APP_REFRESH: u32 = WM_APP + 1;
pub(crate) const WM_APP_FINISH_DRAG: u32 = WM_APP + 2;
pub(crate) const WM_APP_MENU: u32 = WM_APP + 3;
pub(crate) const WM_APP_TOGGLE: u32 = WM_APP + 4;
pub(crate) const WM_APP_DESKTOP_MENU: u32 = WM_APP + 5;
pub(crate) const WM_APP_TOGGLE_ICONS: u32 = WM_APP + 6;
pub(crate) const WM_APP_TRAY: u32 = WM_APP + 7;
pub(crate) const WM_APP_CREATE_FENCE: u32 = WM_APP + 8;
pub(crate) const WM_APP_CREATE_MENU: u32 = WM_APP + 9;
pub(crate) const WM_APP_DELETE_FENCE: u32 = WM_APP + 10;
/// 真实桌面图标拖放结束：在主线程按「按下时锁定的图标名 + 松手点」判定归属
pub(crate) const WM_APP_DESKTOP_DROP: u32 = WM_APP + 13;
/// 外部（`corral.exe --settings`）请求打开设置窗口
pub(crate) const WM_APP_OPEN_SETTINGS: u32 = WM_APP + 14;
/// 左键按下通知主线程抓一次按下快照（权威图标名 + 选中集合）
pub(crate) const WM_APP_PRESS_SNAPSHOT: u32 = WM_APP + 15;
/// 调试：`corral.exe --hover <id|0>` 模拟悬停贴顶围栏（录屏验证卷帘动画，不产生真实输入）
pub(crate) const WM_APP_DEBUG_HOVER: u32 = WM_APP + 16;
/// 调试：模拟「鼠标悬停在围栏标题栏上」（wparam = 围栏 id，0 = 移开），用于验证悬停控件
pub(crate) const WM_APP_DEBUG_HOVER_TITLE: u32 = WM_APP + 26;
/// 调试：`corral.exe --nudge <id> <dx> <dy> <ms>` 模拟一次围栏拖动（录屏验证图标跟随）
pub(crate) const WM_APP_DEBUG_NUDGE: u32 = WM_APP + 17;
/// 请围栏窗口弹出标题重命名框（从低层鼠标/键盘钩子投递，避免在钩子回调里直接建窗口）
pub(crate) const WM_APP_RENAME_FENCE: u32 = WM_APP + 18;
/// 滚轮溢出滚动已改好 `scroll_row`（从低层鼠标钩子投递）：主线程据此重排图标、刷新裁剪与面板
pub(crate) const WM_APP_SCROLL_FENCE: u32 = WM_APP + 19;
/// 点击标签页签：请围栏窗口主线程切换标签组激活成员（wparam=group, lparam=member id）
pub(crate) const WM_APP_SWITCH_TAB: u32 = WM_APP + 20;
/// Peek 浮空预览：低层鼠标钩子判定预览状态需要变化，投递给主线程按当前光标同步显隐
pub(crate) const WM_APP_PEEK_SYNC: u32 = WM_APP + 21;
/// 右键拖框选区预览：低层钩子只投递最新矩形，由主线程渲染分层窗口（钩子内同步渲染会卡住全局输入）
pub(crate) const WM_APP_SELECTION_PREVIEW: u32 = WM_APP + 22;
/// 后台桌面 I/O 线程完成读取 / 移动 / 快照后投递：主线程只取结果改内存状态，绝不阻塞等 explorer
pub(crate) const WM_APP_DESK_IO: u32 = WM_APP + 23;
/// 落点高亮贴图（钩子只入队，主线程收到本消息才渲染 / UpdateLayeredWindow）
pub(crate) const WM_APP_DROP_HL: u32 = WM_APP + 24;
/// 展示面板：桌面空白双击等入口只恢复显示（速隐中则退出速隐），绝不触发隐藏
pub(crate) const WM_APP_SHOW_PANELS: u32 = WM_APP + 25;
/// 后台壁纸解码完成：主线程取走结果装进 App 并重刷全部围栏面板
pub(crate) const WM_APP_WALLPAPER_READY: u32 = WM_APP + 27;

// ---- 定时器 id（线程级 / 托盘窗口级） ----
pub(crate) const TIMER_SYNC: usize = 1;
/// 200ms 看门狗：检测低层鼠标钩子被系统静默摘掉、清理残留按下态（线程定时器）
pub(crate) const TIMER_WATCHDOG: usize = 2;
/// 松手后的落位复核定时器（托盘窗口级）
pub(crate) const TIMER_SETTLE: usize = 4;
/// 悬停缩放边时的 15ms 光标维持（托盘窗口级，按需启停，空闲不唤醒）
pub(crate) const TIMER_CURSOR: usize = 8;
/// 贴顶围栏卷起/展开动画帧驱动（托盘窗口级，仅动画期间运行）
pub(crate) const TIMER_ROLLUP: usize = 9;
/// 缩放换行图标补间帧驱动（托盘窗口级，仅补间期间运行）
pub(crate) const TIMER_REFLOW: usize = 10;
/// 后台桌面 I/O 回执因 App 正被借用而暂存时的短延时重试（20ms 一次性）
pub(crate) const TIMER_DESK_IO_RETRY: usize = 12;
/// 启动时桌面图标层尚未就绪（开机自启早于 explorer / 登出重登）时的延迟接入重试（线程级，1s 一拍，接入后停掉）
pub(crate) const TIMER_ATTACH: usize = 12;

/// 拖动时合并刷新消息：已有未处理的刷新消息就不再投递
pub(crate) static DRAG_DIRTY: AtomicBool = AtomicBool::new(false);
/// 右键按下后等待抬起时弹出菜单的围栏 id（0 = 无）
pub(crate) static PENDING_MENU: AtomicU32 = AtomicU32::new(0);
/// 右键按下在桌面空白处，抬起时弹桌面菜单
pub(crate) static PENDING_DESKTOP: AtomicBool = AtomicBool::new(false);
/// 本次物理右键按下是否被本程序吞掉（抬起必须一并吞掉，未接管的右键不能误伤）
pub(crate) static RBTN_OWNED: AtomicBool = AtomicBool::new(false);
/// 当前鼠标悬停在哪个围栏的标题栏上（0 = 无）；用于悬停控件与 F2 重命名
pub(crate) static HOVER_TITLE: AtomicU32 = AtomicU32::new(0);
/// 锁定围栏：锁定时禁止创建/移动/缩放/重命名，仍可解锁
pub(crate) static LOCKED: AtomicBool = AtomicBool::new(false);
/// 标题重命名 / 规则编辑输入框的子类化状态
pub(crate) static RENAME_OLD_PROC: AtomicIsize = AtomicIsize::new(0);
pub(crate) static RENAME_FENCE: AtomicU32 = AtomicU32::new(0);
/// 输入框种类：0 = 标题重命名，1 = 自动归类规则
pub(crate) static RENAME_KIND: AtomicU32 = AtomicU32::new(0);
/// 深色命名弹窗容器与其中的 EDIT 子控件
pub(crate) static RENAME_HOST: AtomicIsize = AtomicIsize::new(0);
pub(crate) static RENAME_EDIT: AtomicIsize = AtomicIsize::new(0);
/// 命名输入框当前使用的 HFONT（结束时释放）
pub(crate) static RENAME_FONT: AtomicIsize = AtomicIsize::new(0);
/// 右键菜单「复制颜色 / 粘贴颜色」的进程内剪贴板（仅本次运行有效，不落盘）
#[derive(Clone, Copy)]
pub(crate) struct ClipColor {
    pub(crate) color: usize,
    pub(crate) custom_color: Option<[u8; 3]>,
    pub(crate) hue_shift: f32,
    pub(crate) saturation: f32,
    pub(crate) brightness: f32,
    pub(crate) opacity: f32,
}
pub(crate) static COLOR_CLIP: Mutex<Option<ClipColor>> = Mutex::new(None);
/// 托盘隐藏窗口句柄
pub(crate) static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
/// 当前悬停/拖拽缩放边角时应保持的系统缩放光标（0 = 无）
pub(crate) static HOVER_CURSOR: AtomicIsize = AtomicIsize::new(0);

pub(crate) struct ClickState {
    pub(crate) t: u64,
    pub(crate) x: i32,
    pub(crate) y: i32,
}
pub(crate) static LAST_CLICK: Mutex<ClickState> = Mutex::new(ClickState { t: 0, x: 0, y: 0 });

// ---- 真实桌面图标拖放归属（HitTestedItem → ptDrop） ----

/// 左键按下时记下按下点与当时命中的图标名（取自内存快照）。
/// 图标本身的选中 / 双击打开 / 拖出 / 跨栏转移全部是 Explorer 原生行为，本程序不接管。
/// 钩子里绝不做跨进程 SendMessage —— 耗时超过系统阈值会被静默摘钩，这是拖放不稳定的元凶之一。
#[derive(Clone)]
pub(crate) struct PressIcon {
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) name: Option<String>,
    /// 按下时刻（GetTickCount64），用于把松手事件和同一轮按下快照配对
    pub(crate) tick: u64,
}
pub(crate) static DRAG_ICON: Mutex<Option<PressIcon>> = Mutex::new(None);
/// 主线程在按下瞬间抓到的权威信息：LVM_HITTEST 命中的图标名 + Explorer 当前选中集合。
/// 钩子里的 `icon_screen` 是 1.5s 轮询缓存，图标刚动过就可能过期，不能作为第一依据。
#[derive(Clone)]
pub(crate) struct PressSnapshot {
    pub(crate) tick: u64,
    pub(crate) name: Option<String>,
    pub(crate) selected: Vec<String>,
}
pub(crate) static PRESS_SNAPSHOT: Mutex<Option<PressSnapshot>> = Mutex::new(None);
/// 待主线程处理的真实桌面图标拖放信息（按下点 / 松手点 / 按下时缓存的图标名）
#[derive(Clone)]
pub(crate) struct DropInfo {
    pub(crate) press: (i32, i32),
    pub(crate) release: (i32, i32),
    pub(crate) hint: Option<String>,
    pub(crate) tick: u64,
    /// 松手时光标是否仍在桌面上下文（false = 丢给别的程序窗口，不能按坐标改归属）
    pub(crate) over_desktop: bool,
    /// 松手点是否压在回收站图标上（拖入回收站，图标马上被删除，不参与落位 / 归属改判）
    pub(crate) recycle: bool,
    /// 松手瞬间按当时显示几何解析出的目标围栏 id（`None` = 未落在任何围栏上）。
    /// 之后围栏卷起/移开不影响本次归属判定。
    pub(crate) target: Option<u32>,
}
pub(crate) static PENDING_DESKTOP_DROP: Mutex<Option<DropInfo>> = Mutex::new(None);
/// 最近一次鼠标钩子回调时刻（GetTickCount64）。钩子被系统静默摘掉后靠它 + 光标移动检测重装
pub(crate) static HOOK_LAST_EVENT: AtomicU64 = AtomicU64::new(0);

/// 左/右键的按下事件是否被我们的低层钩子吞掉（围栏拖动、右键菜单/框选）。
/// 被吞掉的按键事件不会更新系统异步键状态，`GetAsyncKeyState` 在按住期间会一直报「未按下」；
/// 看门狗必须据此识别「按键其实还按着」，否则拖动约 200ms 就会被误判松手直接腰斩。
pub(crate) static LBTN_SWALLOWED: AtomicBool = AtomicBool::new(false);
pub(crate) static RBTN_SWALLOWED: AtomicBool = AtomicBool::new(false);
/// 左键按下命中了标签页签：吞掉对应的左键抬起，避免 Explorer 当成桌面单击选中 / 取消选中图标
pub(crate) static TAB_SWALLOW: AtomicBool = AtomicBool::new(false);
/// 松手后的复核次数：等 Explorer 的 OLE 拖放收尾后再改归属 / 摆位，随后连续几拍复核，
/// 防止 Explorer 用自己算出的落点覆盖我们刚摆好的坐标
pub(crate) static SETTLE_LEFT: AtomicU32 = AtomicU32::new(0);
/// 上次提交给桌面 ListView 的隐藏矩形集合，用于跳过重复的 SetWindowRgn
pub(crate) static ICON_CLIP: Mutex<Vec<(i32, i32, i32, i32)>> = Mutex::new(Vec::new());

/// 单击标题进入改名：记录按下时的围栏 id 与“是否已判定为拖动”。
/// 单击命名框 = 按下后未移动就松开 → 弹命名框；移动过 = 正常拖动围栏。
pub(crate) struct TitleClick {
    pub(crate) id: u32,
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) moved: bool,
}
pub(crate) static TITLE_CLICK: Mutex<TitleClick> = Mutex::new(TitleClick { id: 0, x: 0, y: 0, moved: false });

/// `--nudge` 模拟拖动进行中：此时忽略真实鼠标事件，避免真人/远程桌面移动鼠标把模拟拖动带偏
pub(crate) static DEBUG_NUDGE_ACTIVE: AtomicBool = AtomicBool::new(false);
/// 贴顶围栏“鼠标悬停展开、离开折叠”的当前展开 id（0 = 无）
pub(crate) static ROLLUP_OPEN: AtomicU32 = AtomicU32::new(0);

/// 桌面空白处右键按住拖动：拖出选择框创建分区
#[derive(Clone, Copy, Default)]
pub(crate) struct RightDragState {
    pub(crate) down: bool,
    pub(crate) creating: bool,
    pub(crate) start: (i32, i32),
    /// 吸附 + 最小尺寸 + 屏幕约束后的预览/待创建矩形 (x, y, w, h)
    pub(crate) rect: (i32, i32, i32, i32),
}
pub(crate) static RIGHT_DRAG: Mutex<RightDragState> = Mutex::new(RightDragState {
    down: false,
    creating: false,
    start: (0, 0),
    rect: (0, 0, 0, 0),
});
/// 拖框结束待确认创建的围栏矩形 (x, y, w, h)
pub(crate) static PENDING_RECT: Mutex<Option<(i32, i32, i32, i32)>> = Mutex::new(None);
/// 开始拖框时的桌面快照：未归属图标中心 + 可吸附的网格/围栏/屏幕边线
pub(crate) struct DraftSnap {
    pub(crate) free_centers: Vec<(i32, i32)>,
    pub(crate) xs: Vec<i32>,
    pub(crate) ys: Vec<i32>,
}
pub(crate) static DRAFT_SNAP: Mutex<Option<DraftSnap>> = Mutex::new(None);
/// 选区预览窗口句柄与最近一次渲染的 (x, y, w, h, 图标数)，用于跳过重复渲染
pub(crate) static SELECT_HWND: AtomicIsize = AtomicIsize::new(0);
/// 选区预览上次渲染状态：(x, y, w, h, 图标数)
pub(crate) type SelectLast = (i32, i32, i32, i32, usize);
pub(crate) static SELECT_LAST: Mutex<Option<SelectLast>> = Mutex::new(None);
/// 待主线程渲染的选区预览：(矩形, 图标数)；钩子只写不渲染
pub(crate) type SelectionPending = ((i32, i32, i32, i32), usize);
pub(crate) static SELECTION_PENDING: Mutex<Option<SelectionPending>> = Mutex::new(None);
/// 整屏大小的选区预览画布（复用 DIB，避免每次鼠标移动都重建 32MB 位图）
pub(crate) struct SelectSurface {
    pub(crate) dc: HDC,
    pub(crate) bmp: isize,
    pub(crate) old: isize,
    pub(crate) bits: *mut c_void,
    pub(crate) w: usize,
    pub(crate) h: usize,
}
// SAFETY: 仅在主线程消息循环中访问 GDI 句柄与像素指针
unsafe impl Send for SelectSurface {}
pub(crate) static SELECT_SURF: Mutex<Option<SelectSurface>> = Mutex::new(None);

/// 同步全局锁标志 `LOCKED`：语义为「所有围栏均已锁定且至少有一个围栏」。
/// 单栏锁定 / 解锁、批量锁定、应用布局、新建或删除围栏、启动加载后都要调用，
/// 保证它与 `cfg.fences[*].locked` 一致。菜单勾选与桌面菜单用它做批量切换的初值，
/// 钩子里只拿它做「全部锁定时禁止拖框新建围栏」的快速判断；单栏能否拖动始终看 `f.locked`。
pub(crate) fn refresh_locked_flag(fences: &[crate::config::FenceConfig]) {
    let all = !fences.is_empty() && fences.iter().all(|f| f.locked);
    LOCKED.store(all, Ordering::Relaxed);
    if all {
        HOVER_TITLE.store(0, Ordering::Relaxed);
    }
}

// ---- 定时器 / 钩子句柄 / 观察窗状态 ----

/// 15ms 光标维持定时器是否在跑（仅在鼠标悬停缩放边时需要；空闲不唤醒）
pub(crate) static CURSOR_TIMER_ON: AtomicBool = AtomicBool::new(false);
/// 卷帘动画帧定时器是否在跑（仅动画期间运行；空闲不唤醒）
pub(crate) static ROLLUP_TIMER_ON: AtomicBool = AtomicBool::new(false);
/// 当前安装的低层鼠标钩子句柄（看门狗重装与管理）
pub(crate) static MOUSE_HOOK: AtomicIsize = AtomicIsize::new(0);
/// 低层键盘钩子句柄（右键拖框期间截获 ESC；退出时摘掉）
pub(crate) static KB_HOOK: AtomicIsize = AtomicIsize::new(0);
/// 线程级定时器 id（SetTimer(NULL, …) 的返回值，消息循环按它分派）：桌面同步 / 看门狗 / 延迟接入
pub(crate) static SYNC_TIMER_ID: AtomicUsize = AtomicUsize::new(0);
pub(crate) static WATCHDOG_TIMER_ID: AtomicUsize = AtomicUsize::new(0);
pub(crate) static ATTACH_TIMER_ID: AtomicUsize = AtomicUsize::new(0);
/// 右键桌面菜单出现后的排序警戒窗口：右键「排序方式」后短时高频预检，
/// 把 Explorer 原生排序造成的中间乱排从最长 1.5s 压到约 120ms，平时仍保持低频不耗 CPU。
pub(crate) const SORT_WATCH_MS: u64 = 8000;
pub(crate) const SORT_FAST_INTERVAL_MS: u32 = 120;
pub(crate) const SORT_IDLE_INTERVAL_MS: u32 = 1500;
pub(crate) static SORT_WATCH_AT: AtomicU64 = AtomicU64::new(0);
pub(crate) static SYNC_INTERVAL_MS: AtomicU32 = AtomicU32::new(SORT_IDLE_INTERVAL_MS);

/// 桌面图标增删后的短高频同步窗口：覆盖「删除/新建后两拍确认 + 重排」，
/// 过期自动回落 1500ms 低频，不增加常驻 CPU 开销。
pub(crate) const DESK_CHANGE_WATCH_MS: u64 = 900;
/// 图标拖放松手后的快速观察窗（毫秒）：拖入回收站的删除由 Explorer 异步完成（可能 1s 以上），
/// 松手即切到 60ms 预检节拍并持续数秒，即使 DLL 的桌面增删通知漏发 / 被落位复核窗口挡住，
/// 定时预检也能按图标数变化立刻触发同步重排，不必掉回 1500ms 兜底轮询。
/// 必须比 `app::sync` 的 `RECYCLE_HOLD_MS`（4000ms）长：删除被取消 / 失败时，等待名单到期
/// 要在观察窗内被预检发现并完成收尾，否则会掉回 1500ms 节拍白等一两秒才归位。
pub(crate) const DROP_WATCH_MS: u64 = 4500;
/// 增删事件窗口内的同步节拍：两拍确认 + 补位起身要快，过期回落 120ms
pub(crate) const DESK_CHANGE_FAST_INTERVAL_MS: u32 = 60;
pub(crate) static DESK_CHANGE_WATCH_AT: AtomicU64 = AtomicU64::new(0);
pub(crate) static DROP_WATCH_UNTIL: AtomicU64 = AtomicU64::new(0);
/// 下一次轻量预检无条件升级为全量读取：桌面事件不改变图标数量时（如重命名结束）用，
/// 数量没变但名字变了，只有读回图标列表才能按新名字重排
pub(crate) static DESK_FULL_ONCE: AtomicBool = AtomicBool::new(false);

/// 看门狗定时器周期：钩子丢失检测 / 残留按下态清理 / 重连兜底。空闲时也常驻，
/// 500ms 一拍（原来 200ms）足以在 1.2s 内发现被系统摘掉的钩子，同时空闲唤醒少一半
pub(crate) const WATCHDOG_INTERVAL_MS: u32 = 500;

/// 启动时桌面图标层未就绪：等待桌面视图的纯窗口兜底截止时刻（GetTickCount64；0 = 未排程）。
/// 0.7.9 起不在主线程死等 explorer 建 SysListView32（开机时 explorer 可能晚一两秒才启动），
/// 而是先触发 DLL 注入、进入消息循环，由接入定时器每 250ms 查一次：
/// - 启动先宽限 STANDALONE_INITIAL_WAIT_MS（覆盖 explorer 比 Corral 晚启动的常见开机竞争）；
/// - 到期若 explorer.exe 已在运行则继续等到启动后 STANDALONE_MAX_WAIT_WITH_EXPLORER_MS
///   （登录时 explorer 桌面视图通常 4~5 秒才建好，提前建独立窗口只会撞上 DWM/外壳启动期白慢好几秒，
///   等桌面就绪直接挂载建窗）；
/// - explorer 进程不存在（被结束 / 异常）时才建独立窗口兜底。
pub(crate) static STANDALONE_DUE_MS: AtomicU64 = AtomicU64::new(0);
pub(crate) static STANDALONE_WAIT_START_MS: AtomicU64 = AtomicU64::new(0);
pub(crate) const STANDALONE_INITIAL_WAIT_MS: u64 = 1500;
pub(crate) const STANDALONE_MAX_WAIT_WITH_EXPLORER_MS: u64 = 8000;
pub(crate) const STANDALONE_RECHECK_MS: u64 = 500;

/// 看门狗上一次看到的光标位置与变化时刻
pub(crate) static WATCHDOG_STATE: Mutex<(i32, i32, u64)> = Mutex::new((i32::MIN, i32::MIN, 0));

