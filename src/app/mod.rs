use crate::config::{Config, FenceConfig, IconPos, MIN_H, MIN_W, SHADOW_PAD, TITLE_CTRL_W, TITLE_H};
use crate::monitors::{MonitorInfo, ScreenEnv};
use crate::wallpaper::Wallpaper;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Instant;

// ---- 职能子模块（inherent impl 分散其中，方法均为 pub fn） ----
mod bridge;   // 平台注入回调（app 不直接依赖 dock / platform / Win32）
pub use bridge::*;
pub mod appearance; // 外观增强纯逻辑：有效底色 / 图标着色格 / Chameleon / Mica
mod avoid;    // 自由图标避让围栏的平滑让位补间
mod create;   // 新建围栏 / 拖框创建
mod drop;     // 图标拖放归属判定与桌面网格吸附
pub(crate) use drop::free_icon_cmp;
pub(crate) use drop::is_recycle_bin_name;
mod geometry; // 命中测试与拖动/缩放几何
mod layout;   // 纯几何：吸附、防重叠、找空位（可单测）
pub use geometry::{clamp_scroll_row, icon_park_pos, scroll_for_wheel, scroll_metrics};
pub mod pages; // 多桌面页：页管理纯数据 + 当前页可见性判定
pub use pages::page_visible;
pub mod profiles; // 布局管理纯数据：快照 / 应用 / 备份 / 导入导出
mod reflow;   // 缩放换行时的图标平滑重排动画
mod rollup;   // 贴顶卷绕动画与图标隐藏矩区
pub use rollup::pick_rollup_target;
pub mod tabs; // Tab 组（标签组）：合并判定 / 激活成员 / 标签条布局 / 屏幕外停放
mod sync;     // 与桌面 Explorer 图标归属同步
pub mod visibility; // 可见性纯判定：速隐 / 桌面页 / Tab 组
pub mod rules;  // 自动归类规则引擎（扩展语法）
pub mod sort;   // 排序 9 种与图标元数据解析


/// 围栏内容区左右留白
pub const CELL_PAD_X: i32 = 12;
/// 图标网格距标题栏下沿
pub const CELL_PAD_TOP: i32 = 10;
/// 网格距围栏底边留白
pub const CELL_PAD_BOTTOM: i32 = 12;
/// 溢出滚动时不可见行图标的停放点（相对围栏左上角的局部坐标）：统一停在面板左上角，
/// 由 keep 集合排除 + 面板覆盖隐藏，不参与可见行的绘制与命中。
pub const ICON_PARK_OFFSET: (i32, i32) = (2, 2);
/// 移动围栏时与其他围栏对齐的间距 / 吸附阈值
pub const SNAP_GAP: i32 = 8;
pub const SNAP_THRESH: i32 = 10;
/// 三次缓出（ease-out-cubic）：起步快、收尾柔（0..=1 输入，越界自动夹紧）
pub fn ease_out_cubic(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// 三次缓入缓出（ease-in-out-cubic）：起止速度为 0，先缓起、中段滑行、柔和落定；
/// 用于桌面自由图标的自动补位（多颗错峰起步时整列像波浪一样顺滑滑过去，不会「甩出去再蹭」）
pub fn ease_in_out_cubic(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 { 4.0 * t * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(3) / 2.0 }
}

/// 补间缓动曲线选择
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ease {
    /// 起步快、收尾柔，拖动跟手用
    Cubic,
    /// 起止都柔和（先缓起、中段滑行、柔和落定），自动补位用
    InOutCubic,
}

/// 二维点按缓动系数 `e` 从 `from` 线性插值到 `to`（四舍五入到整数像素）
fn lerp_pt(from: (i32, i32), to: (i32, i32), e: f64) -> (i32, i32) {
    let x = from.0 as f64 + (to.0 - from.0) as f64 * e;
    let y = from.1 as f64 + (to.1 - from.1) as f64 * e;
    (x.round() as i32, y.round() as i32)
}

/// 通用二维补间：起点 / 终点 / 起始时刻 / 时长 / 缓动曲线。
/// 拖放滑动、自由图标避让、换行重排共用同一套 current / done 计算，避免各结构体各抄一遍。
#[derive(Clone, Copy, Debug)]
pub struct Tween {
    pub from: (i32, i32),
    pub to: (i32, i32),
    /// 补间起始时刻（错峰压缩时可能晚于当前时刻，之前保持起点位置不动）
    pub start: Instant,
    pub ms: u64,
    pub ease: Ease,
}
impl Tween {
    pub fn current(&self, now: Instant) -> (i32, i32) {
        if now < self.start {
            return self.from;
        }
        let t = now.saturating_duration_since(self.start).as_millis() as f64 / self.ms.max(1) as f64;
        let e = match self.ease {
            Ease::Cubic => ease_out_cubic(t),
            Ease::InOutCubic => ease_in_out_cubic(t),
        };
        lerp_pt(self.from, self.to, e)
    }
    pub fn done(&self, now: Instant) -> bool {
        now >= self.start
            && now.saturating_duration_since(self.start).as_millis() >= self.ms as u128
    }
}

/// 自动补位（桌面自由图标 / 围栏内图标压缩）共用补间参数：
/// - 基础时长 + 按位移线性加时（上限）：单格补位约 250ms，长距离稍慢，整列滑行速度观感一致；
/// - 错峰步长必须大于 16ms 动画定时器节拍，否则相邻两颗落进同一帧一起起步，「逐颗跟上」变两两成堆；
/// - 普通补位最多错峰 10 步（200ms），跨列长跳最多 2 步（40ms），避免长跳排到队尾姗姗来迟。
pub const AUTO_SORT_BASE_MS: u64 = 235;
pub const AUTO_SORT_DIST_MS_PER_PX: f64 = 0.17;
pub const AUTO_SORT_MAX_MS: u64 = 520;
pub const AUTO_SORT_STAGGER_MS: u64 = 20;
pub const AUTO_SORT_STAGGER_MAX_STEPS: usize = 10;
pub const AUTO_SORT_LONG_JUMP_STEPS: usize = 2;

/// 自动补位补间时长（毫秒）：按位移距离线性加时并封顶
pub fn auto_sort_ms(dist: f64) -> u64 {
    (AUTO_SORT_BASE_MS + (dist.max(0.0) * AUTO_SORT_DIST_MS_PER_PX) as u64).min(AUTO_SORT_MAX_MS)
}

/// 自动补位错峰步数：`wave` 为队列里排第几颗移动项；长跳过 `long_jump_px` 只错峰很少几步
pub fn auto_sort_steps(wave: usize, dist: f64, long_jump_px: f64) -> usize {
    if dist > long_jump_px {
        wave.min(AUTO_SORT_LONG_JUMP_STEPS)
    } else {
        wave.min(AUTO_SORT_STAGGER_MAX_STEPS)
    }
}

/// 拖放结束后图标从旧位置平滑滑到目标格子的补间（屏幕坐标）。
/// 拖动/缩放围栏的换行补间只覆盖围栏内部局部坐标；拖入/拖出/跨围栏移动涉及
/// 桌面任意位置的自由图标与围栏归属变化，用屏幕坐标统一补间，由 pins 逐帧画出来。
/// 拖放落位用 180ms ease-out-cubic 即时起步；桌面增删事件引起的围栏内压缩则复用自动补位
/// 的错峰 + ease-in-out + 按位移加时，和自由图标补位保持同一套观感。
#[derive(Clone, Debug)]
pub struct SlideItem {
    pub idx: i32,
    pub from: (i32, i32),
    pub to: (i32, i32),
    /// 补间起始时刻（错峰压缩时可能略晚于当前时刻，之前保持起点位置不动）
    pub start: Instant,
    pub ms: u64,
    pub ease: Ease,
}
/// 拖放落位滑动默认时长（毫秒，ease-out-cubic）
pub const SLIDE_MS: u64 = 180;
impl SlideItem {
    pub fn tween(&self) -> Tween {
        Tween { from: self.from, to: self.to, start: self.start, ms: self.ms, ease: self.ease }
    }
    pub fn current(&self, now: Instant) -> (i32, i32) {
        self.tween().current(now)
    }
    pub fn done(&self, now: Instant) -> bool {
        self.tween().done(now)
    }
}

/// 自由图标避让围栏的平滑补间（屏幕坐标）：
/// 拖动/缩放围栏时目标格随围栏位置变化，目标没变就继续原补间，目标变了从当前插值位置重新补间，
/// 避免「从旧位置重新计时」造成的走走停停。拖动跟随用 180ms ease-out-cubic 求跟手；
/// 桌面图标增删后的自动重排用 ease-in-out-cubic、按位移微调时长并错峰起步，整列滑行更顺。
#[derive(Clone, Debug)]
pub struct AvoidItem {
    pub name: String,
    pub idx: i32,
    pub from: (i32, i32),
    pub to: (i32, i32),
    /// 补间起始时刻（自动补位错峰时可能略晚于当前时刻，之前保持起点位置不动）
    pub start: Instant,
    pub ms: u64,
    pub ease: Ease,
}
impl AvoidItem {
    pub fn tween(&self) -> Tween {
        Tween { from: self.from, to: self.to, start: self.start, ms: self.ms, ease: self.ease }
    }
    pub fn current(&self, now: Instant) -> (i32, i32) {
        self.tween().current(now)
    }
    pub fn done(&self, now: Instant) -> bool {
        self.tween().done(now)
    }
}

/// 单线程 GUI 全局状态：RefCell + 初始化它的主线程 ID。
/// 后台线程（更新检查 / 下载 / DLL 注入）绝不能触碰 App：`try_app` / `app` 会校验线程，
/// 非主线程直接返回 None / panic，让下面 `unsafe impl Sync` 的承诺真正成立。
struct AppCell {
    owner: std::thread::ThreadId,
    inner: RefCell<App>,
}
// SAFETY: 所有访问必须经 `try_app` / `app`，它们只在调用线程 == owner 时才交出 RefCell 引用
unsafe impl Sync for AppCell {}
unsafe impl Send for AppCell {}

static APP: OnceLock<AppCell> = OnceLock::new();

pub fn init(app: App) -> bool {
    APP.set(AppCell { owner: std::thread::current().id(), inner: RefCell::new(app) }).is_ok()
}

/// 仅在主线程可用时返回全局 App 单元；后台线程拿到 None
fn cell_on_owner_thread() -> Option<&'static RefCell<App>> {
    let cell = APP.get()?;
    (std::thread::current().id() == cell.owner).then_some(&cell.inner)
}

pub fn app() -> &'static RefCell<App> {
    cell_on_owner_thread().expect("App 只能在创建它的主线程访问（当前是后台线程）")
}

/// App 可能尚未初始化（诊断进程）或在后台线程调用时使用
pub fn try_app() -> Option<&'static RefCell<App>> {
    cell_on_owner_thread()
}

/// 边缘缩放方向位掩码：左/右/上/下，可组合（四个角）
pub const EDGE_L: u8 = 1;
pub const EDGE_R: u8 = 2;
pub const EDGE_T: u8 = 4;
pub const EDGE_B: u8 = 8;
/// 贴边多少像素内算缩放热区
pub const RESIZE_BORDER: i32 = 8;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DragKind {
    Move,
    /// 边/角缩放，位掩码见 EDGE_*
    Resize(u8),
}

/// 鼠标命中类型：标题条空白区（拖动移动）/ 标题文字区（单击改名）/ 四边或四角缩放 / 围栏空白区
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HitKind {
    Title,
    /// 标题栏上居中的标题文字矩形：只响应单击改名，按下后不启动围栏拖动
    TitleText,
    /// Tab 组标题带上的标签页签：`Tab(成员围栏 id)`，点击切换该成员为激活标签（不拖动、不改名）
    Tab(u32),
    Resize(u8),
    Body,
}

#[derive(Clone, Copy, Debug)]
pub struct DragState {
    pub fence_id: u32,
    pub kind: DragKind,
    pub start_cursor: (i32, i32),
    pub start_x: i32,
    pub start_y: i32,
    pub start_w: i32,
    pub start_h: i32,
    /// 拖动开始时是否处于折叠态（贴顶围栏悬停展开时为 false）。
    /// 拖动过程中沿用这个状态，避免悬停展开的围栏一开始拖动就被瞬间收起。
    pub start_collapsed: bool,
    /// 缩放磁吸当前锁定的目标尺寸（宽 / 高），None 表示未锁定
    pub snap_w: Option<i32>,
    pub snap_h: Option<i32>,
    /// 上一次光标对应的原始宽 / 高，用于快速拖动时检测「跨过磁吸值」
    pub last_w: Option<i32>,
    pub last_h: Option<i32>,
}

/// 一次真实桌面图标拖放的结果：被拖的图标名（含多选整组）、松手屏幕坐标、
/// 以及松手时光标是否落在桌面上下文（false = 丢给了别的程序窗口，不能按坐标改归属）。
#[derive(Clone, Debug)]
pub struct IconDrop {
    pub names: Vec<String>,
    pub point: (i32, i32),
    pub over_desktop: bool,
    /// 松手点压在回收站图标上：图标正在被删除，不参与落位吸附 / 归属改判 / 补位目标，
    /// 等桌面项真正消失后由同步收走归属并重排其余图标
    pub to_recycle_bin: bool,
    /// 目标围栏的解析方式：钩子松手瞬间用 `Snapshot` 锁定，避免松手后卷帘收起 /
    /// 指针移开使实时可见高度变化而漏判；内部调用与单测用 `Live` 按 `point` 实时解析。
    pub target: DropTarget,
}

/// 拖放目标的解析方式（见 [`IconDrop::target`]）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DropTarget {
    /// 按松手点与当前围栏几何实时解析
    #[default]
    Live,
    /// 松手瞬间按当时显示几何锁定的目标围栏 id（`None` = 未落在任何围栏上）
    Snapshot(Option<u32>),
}

/// 贴顶围栏卷起/展开动画（纯运行时，不写盘）
#[derive(Clone, Copy, Debug)]
pub struct RollAnim {
    pub from: i32,
    pub to: i32,
    pub start: Instant,
    pub dur_ms: u64,
}
impl RollAnim {
    /// 当前动画高度（ease-in-out-cubic：起步柔和、中段加速、收尾减速）
    pub fn current_h(&self) -> i32 {
        let t = (self.start.elapsed().as_millis() as f64 / self.dur_ms.max(1) as f64).clamp(0.0, 1.0);
        let e = ease_in_out_cubic(t);
        (self.from as f64 + (self.to - self.from) as f64 * e).round() as i32
    }
    pub fn done(&self) -> bool {
        self.start.elapsed().as_millis() >= self.dur_ms as u128
    }
}

/// 宽度变化导致图标换行 / 归位时的单颗图标补间（围栏局部坐标，随面板拖动自动平移）
#[derive(Clone, Debug)]
pub struct ReflowItem {
    pub name: String,
    pub from: (i32, i32),
    pub to: (i32, i32),
    pub start: Instant,
}
/// 图标换行重排动画时长（毫秒）
pub const REFLOW_MS: u64 = 180;
impl ReflowItem {
    pub fn tween(&self) -> Tween {
        Tween { from: self.from, to: self.to, start: self.start, ms: REFLOW_MS, ease: Ease::Cubic }
    }
    /// 当前补间位置（围栏局部坐标，ease-out-cubic）
    pub fn current_local(&self, now: Instant) -> (i32, i32) {
        self.tween().current(now)
    }
    pub fn done(&self, now: Instant) -> bool {
        self.tween().done(now)
    }
}

pub struct App {
    pub cfg: Config,
    pub path: PathBuf,
    pub hwnds: HashMap<u32, isize>,
    pub drag: Option<DragState>,
    pub next_id: u32,
    /// 桌面连接纯数据快照（坐标为屏幕/客户区数值，句柄仅作不透明数值）
    pub desk: Option<DeskSnapshot>,
    /// 平台注入回调（测试 / 无平台环境为全 None）
    pub bridge: Bridge,
    /// host 客户区原点对应的屏幕坐标（无桌面时为 (0,0)）
    pub host_origin: (i32, i32),
    /// 桌面图标格步进（自由桌面图标的天然网格 / 拖动吸附用）
    pub cell_w: i32,
    pub cell_h: i32,
    /// 围栏内图标格步进（91×91，桌面网格常见为 76×100）
    pub fence_cell_w: i32,
    pub fence_cell_h: i32,
    /// 上次同步后每个图标期望所在的位置（屏幕坐标），用于识别用户是否拖动过图标
    pub expected: HashMap<String, (i32, i32)>,
    /// 右键菜单弹出期间，钩子放行所有鼠标事件
    pub menu_open: bool,
    /// 屏幕壁纸（挂载模式下用于合成假透明背景）
    pub wallpaper: Option<Wallpaper>,
    /// 正在弹出标题重命名编辑框：钩子放行所有鼠标事件
    pub renaming: bool,
    /// 首次快速隐藏提示窗（「我的图标哪里去了？」）正在显示：钩子放行所有鼠标事件
    pub hint_open: bool,
    /// 上次同步时桌面上的全部图标名（用来区分「新出现的图标」和「一直没归属的自由图标」）
    pub known: HashSet<String>,
    /// 上拍同步时桌面自由图标（不属于任何围栏）的名称集合：新增 / 删除 / 改名都会变化，
    /// 据此自动把新放到桌面的图标排进自由图标队列
    pub free_seen: HashSet<String>,
    /// 刚出现新自由图标后还允许做几次全量复核（捕捉新建后的改名；按时间节流，
    /// 不会在右键菜单后的 120ms 快速警戒窗口里每拍都跨进程读整桌图标）
    pub free_watch_ticks: u8,
    /// 新出现的自由图标等待归位的截止时刻：桌面「新建文件夹」插入项后会紧接着进入
    /// 内联重命名，命名框按 Explorer 原始位置放置，先观察一小段时间确认不在编辑再归位
    pub free_sort_pending: Option<Instant>,
    /// 桌面图标当前是否处于内联重命名编辑（由预检结果更新）：编辑期间不执行延迟归位
    pub desk_editing: bool,
    /// 下一拍同步不延迟新自由图标归位（编辑刚结束那拍用：图标已从重命名里出来，直接排）
    pub free_settle_skip_once: bool,
    /// 桌面图标是否被快速隐藏（速隐）
    pub icons_hidden: bool,
    /// Peek 浮空预览是否正在显示（速隐期间把光标移到屏幕顶边感应条临时浮出；
    /// 仅 `icons_hidden == true` 时有效，纯运行时状态、不写盘）
    pub peek_showing: bool,
    /// 桌面图标当前所在位置（图标名, 屏幕左上 x, 屏幕左上 y），随每次同步更新，
    /// 供拖框吸附与预览计数直接用，避免在鼠标钩子里跨进程读 Explorer
    pub icon_screen: Vec<(String, i32, i32)>,
    /// 图标名 → `icon_screen` 下标：拖动围栏刷新位置时 O(1) 定位，避免每次移动 O(N²) 线性找名
    pub icon_screen_idx: HashMap<String, usize>,
    /// 上次同步给 pins 的每围栏格子布局签名 (列数, 网格左偏移, 顶部偏移, 滚动行, 可见行数)：
    /// 纯移动围栏时布局不变可直接复用局部坐标，不需要克隆图标名跑换行规划
    pub local_layout: HashMap<u32, (i32, i32, i32, i32, i32)>,
    /// 图标名 → ListView 项索引缓存：拖动围栏时实时搬图标用，避免每次鼠标移动都跨进程读 Explorer
    pub icon_indices: HashMap<String, i32>,
    /// 贴顶围栏卷起/展开动画（运行时，不写盘）
    pub rollup_anims: HashMap<u32, RollAnim>,
    /// 主屏尺寸（像素），拖出围栏后给图标找网格落点时做边界检查
    pub screen: (i32, i32),
    /// 主屏工作区 (left, top, right, bottom)：兜底工作区 / 兼容旧逻辑与测试
    pub work_area: (i32, i32, i32, i32),
    /// 各显示器快照（含副屏真实坐标与各自工作区）；围栏按所在屏钳制/吸附/找空位
    pub monitors: Vec<MonitorInfo>,
    /// 缩放换行时的图标平滑重排补间（按围栏 id）
    pub reflows: HashMap<u32, Vec<ReflowItem>>,
    /// 每颗归属图标在围栏局部坐标里的目标位置（上一次同步的格子），用于判断是否换行重排
    pub drawn_local: HashMap<String, (i32, i32)>,
    /// 最近一次已提交给 Explorer 的图标目标位置及时间（归属图标与自由图标共用）：
    /// 目标未变且在这段宽限期内不重复提交，避免 Explorer 移动补间还没结束时又被下一拍同步
    /// 重新触发（反复摆位闪烁）；自由图标提交后还据此核验真实位置有没有被 Explorer 回滚
    pub move_pending: HashMap<String, ((i32, i32), Instant)>,
    /// 自由图标目标核验失败后的重试次数：连续多次重试仍落不了地就认领真实位置，别无限拉扯
    pub free_move_tries: HashMap<String, u8>,
    /// 拖放结束后的图标滑动补间（进行中时 pins 由它接管，结束时一次性提交真实位置）
    pub slides: Vec<SlideItem>,
    /// 滑动补间已到终点、等待 explorer 按最终钉子位置画完一帧的版本与起始时间：
    /// 钩子截下的定格像素必须是最终排布画面，否则会把中途位置叠在真实图标上形成重影
    pub slides_hold: Option<(u32, Instant)>,
    /// 最近一次成功应用全量同步的时刻：周期兜底复核 / 新图标观察窗口都按它做时间节流
    /// （不能用「拍数」——右键后的 120ms 快速警戒拍会把 4 拍压成 0.48s 一次全量读）
    pub last_full_sync: Option<Instant>,
    /// Tab 组运行时激活成员（group id → 成员围栏 id），不写盘；缺省取组内配置顺序首个成员
    pub tab_active: HashMap<u32, u32>,
    /// 最近一次拖动光标位置（松手合并 / 落点判定用，运行时）
    pub drag_cursor: (i32, i32),
    /// 最近一次开始的拖动类型（松手时仅移动拖动参与 Tab 合并；运行时）
    pub drag_kind_last: Option<DragKind>,
    /// 上一拍同步里没读到、但还没确认消失的归属图标名：连续两拍都缺失才移除归属，
    /// 避免 Explorer 刷新 / 重建桌面视图瞬间读到空或残缺图标列表时一次性清空所有围栏归属
    pub ownership_missing: HashSet<String>,
    /// 平台注入的「起动画定时器」回调：需要逐帧推进换行 / 拖放 / 避让补间时由 App 主动通知平台起表。
    /// 用回调注入而不是直接调 platform，保持 app 纯逻辑层不依赖 Win32 平台层（测试里为 None）
    pub animate_rearrange: bool,
    /// 仅由轮询同步置位：允许用户桌面原生排序触发「归属图标归位 + 自由图标补空位」。
    /// 拖动围栏松手 / 拖放落位等主动同步不置位，避免把正常的围栏位移误判成外部排序。
    pub detect_external_sort: bool,
    /// 最近一次同步确认处理了 Explorer 原生排序：平台据此提前结束右键后的高频警戒
    pub external_sort_handled: bool,
    /// 桌面自由图标网格锚点（同步时算一次，拖动围栏期间复用，避免每帧重算与锚点漂移）
    pub free_anchor: Option<(i32, i32)>,
    /// 拖动围栏松手后下一拍同步需要把自由图标按列优先重排落位
    pub reflow_free_on_sync: bool,
    /// 自由图标避让补间集合（同时充当「正在用避让 pins 绘制」的名单：不在集合里的自由图标不发 pin）
    pub avoid: Vec<AvoidItem>,
    /// 避让补间已到终点、等待 explorer 画完最终帧后提交真实位置的回执状态
    pub avoid_hold: Option<(u32, Instant)>,
    /// 上一拍同步的图标位置（图标名, 屏幕 x, y）：归属状态变化时用来同时标脏旧位置与新位置，
    /// 避免旧格残留一条纯色竖条 / 图标残影。
    pub last_icon_screen: Vec<(String, i32, i32)>,
    /// 拖动热路径复用缓冲（不写盘）：围栏移动 pins / 自由图标避让 pins
    pub pin_scratch: Vec<(i32, i32, i32)>,
    pub avoid_pins_scratch: Vec<(i32, i32, i32)>,
    /// 松手瞬间已乐观写入归属、但还没被完整同步确认的图标名：
    /// 期间钩子按真实位置把它们留在面板之上，write_shared 也不拿旧格子校验位置
    pub preclaimed: HashSet<String>,
    /// 已拖到回收站、正在等待 Explorer 删除的图标名 → 等待截止时刻。
    /// 等待期间不把它们吸附 / 搬回围栏 / 纳入补位，删除完成后随缺失清理一起消失；
    /// 超过截止时刻仍存在的视为删除被取消，恢复成普通图标处理。
    pub recycling: HashMap<String, Instant>,
    /// 本拍同步确认「回收站等待已全部收尾」（等待名单清空且缺失归属的两拍确认已完成），
    /// 平台层据此结束拖放快速观察窗；只在成功应用的同步里置位，读回失败 / 早退保持 false
    pub drop_watch_settled: bool,
    /// 回收站等待收尾流程尚未结束：从拖入回收站那拍开始置位，直到等待名单清空且缺失归属
    /// 两拍确认完成才清零。跨同步保持，避免「第一拍缺失只登记 pending、第二拍回收站名单已空」
    /// 把收尾误判成没事可做
    pub recycle_watch_pending: bool,
    /// 拖动吸附 / 防重叠计算用的「其他围栏矩形」复用缓冲
    pub others_scratch: Vec<(i32, i32, i32, i32)>,
}


impl App {
    /// 构造 App：显示环境（屏幕 / 工作区 / 显示器列表）由调用方经 `env` 传入，
    /// 平台层负责采集，测试可直接注入假环境——`app` 模块不直接查询 Win32。
    pub fn new(
        cfg: Config,
        path: PathBuf,
        desk: Option<DeskSnapshot>,
        wallpaper: Option<Wallpaper>,
        env: ScreenEnv,
    ) -> Self {
        let next_id = cfg.next_id();
        // 贴顶自动卷起：贴顶围栏初始按折叠态启动（只剩标题条），
        // 鼠标移到上面再由平台层展开。非贴顶围栏一律全展开。
        let mut cfg = cfg;
        let rollup_on = cfg.settings.rollup_enabled;
        // 启动校正：按每个围栏自己所在显示器的工作区钳制（副屏负坐标 / 不同分辨率不会被拽回主屏），
        // 顶边吸附到所在屏顶边；旧配置里拖到顶边外导致的负坐标一并拉回
        normalize_fences(&mut cfg.fences, &env.monitors, env.work_area, rollup_on);
        let screen = env.screen;
        let work = env.work_area;
        let monitors = env.monitors.clone();
        let mut app = Self {
            cfg,
            path,
            hwnds: HashMap::new(),
            drag: None,
            next_id,
            desk: None,
            bridge: Bridge::default(),
            host_origin: (0, 0),
            cell_w: 75,
            cell_h: 103,
            fence_cell_w: 91,
            fence_cell_h: 91,
            expected: HashMap::new(),
            menu_open: false,
            wallpaper,
            renaming: false,
            hint_open: false,
            known: HashSet::new(),
            free_seen: HashSet::new(),
            free_watch_ticks: 0,
            free_sort_pending: None,
            desk_editing: false,
            free_settle_skip_once: false,
            icons_hidden: false,
            peek_showing: false,
            icon_screen: Vec::new(),
            icon_screen_idx: HashMap::new(),
            local_layout: HashMap::new(),
            icon_indices: HashMap::new(),
            rollup_anims: HashMap::new(),
            screen,
            work_area: work,
            monitors,
            reflows: HashMap::new(),
            drawn_local: HashMap::new(),
            move_pending: HashMap::new(),
            free_move_tries: HashMap::new(),
            slides: Vec::new(),
            slides_hold: None,
            last_full_sync: None,
            tab_active: HashMap::new(),
            drag_cursor: (0, 0),
            drag_kind_last: None,
            ownership_missing: HashSet::new(),
            animate_rearrange: false,
            detect_external_sort: false,
            external_sort_handled: false,
            free_anchor: None,
            reflow_free_on_sync: false,
            avoid: Vec::new(),
            avoid_hold: None,
            last_icon_screen: Vec::new(),
            pin_scratch: Vec::new(),
            avoid_pins_scratch: Vec::new(),
            others_scratch: Vec::new(),
            preclaimed: HashSet::new(),
            recycling: HashMap::new(),
            drop_watch_settled: false,
            recycle_watch_pending: false,
        };
        app.apply_desktop(desk, env);
        app
    }

    /// 绑定（或更换）桌面图标层并同步由桌面派生的几何参数：
    /// 首次启动与 Explorer 重启后的重连共用，保证步进 / 原点 / 工作区跟着新桌面刷新。
    /// `desk` 为平台采集的纯数据快照，`env` 由平台层在重连时重新采集传入。
    pub fn apply_desktop(&mut self, desk: Option<DeskSnapshot>, env: ScreenEnv) {
        let (host_origin, cell_w, cell_h, fence_cell_w, fence_cell_h) = match desk.as_ref() {
            Some(d) => {
                // 围栏图标间距默认独立于桌面网格：
                // 按桌面横向步进的 1.2 倍取整（随 DPI 等比缩放），横纵相等。
                let fw = ((d.spacing.0 as f32) * 1.2).round() as i32;
                (d.host_origin, d.spacing.0, d.spacing.1, fw.max(40), fw.max(40))
            }
            None => ((0, 0), 75, 103, 91, 91),
        };
        self.desk = desk;
        self.host_origin = host_origin;
        self.cell_w = cell_w;
        self.cell_h = cell_h;
        self.fence_cell_w = fence_cell_w;
        self.fence_cell_h = fence_cell_h;
        self.screen = env.screen;
        self.work_area = env.work_area;
        // 重连桌面时顺带刷新显示器快照：分辨率 / 拓扑 / 任务栏工作区可能已变
        self.monitors = env.monitors;
    }

    /// 显示器拓扑 / 分辨率 / 工作区变化：刷新快照并把所有围栏重新校正到所在屏工作区。
    /// 返回几何（位置/尺寸/折叠态）发生变化的围栏 id，调用方据此重绘。
    pub fn on_monitors_changed(&mut self, env: ScreenEnv) -> Vec<u32> {
        self.monitors = env.monitors;
        self.screen = env.screen;
        self.work_area = env.work_area;
        let monitors = self.monitors.clone();
        let rollup_on = self.cfg.settings.rollup_enabled;
        normalize_fences(&mut self.cfg.fences, &monitors, self.work_area, rollup_on)
    }

    pub fn fence(&self, id: u32) -> Option<&FenceConfig> {
        self.cfg.fences.iter().find(|f| f.id == id)
    }

    /// 桌面图标与未排除围栏当前是否真的处于「速隐遮盖」状态：速隐激活且未在 Peek 浮空预览。
    /// 托盘 / 菜单文案仍看 `icons_hidden`（预览期间仍属速隐），实际显隐与面板发布看这里。
    pub fn quick_hide_covering(&self) -> bool {
        self.icons_hidden && !self.peek_showing
    }

    /// 该围栏当前是否被「快速隐藏（速隐）」隐藏：速隐遮盖时除排除项外全部隐藏；
    /// Peek 浮空预览期间（`peek_showing`）临时按正常展开态显示全部围栏（`icons_hidden` 保持 true）。
    pub fn fence_quick_hidden(&self, f: &FenceConfig) -> bool {
        visibility::fence_hidden_by_quick_hide(f, self.quick_hide_covering())
    }

    /// 重建 `icon_screen` 的名称 → 下标索引
    pub(crate) fn rebuild_icon_screen_index(&mut self) {
        self.icon_screen_idx.clear();
        for (i, (n, _, _)) in self.icon_screen.iter().enumerate() {
            self.icon_screen_idx.insert(n.clone(), i);
        }
    }

    pub fn fence_mut(&mut self, id: u32) -> Option<&mut FenceConfig> {
        self.cfg.fences.iter_mut().find(|f| f.id == id)
    }

    /// 传入 HWND 的裸值（isize），避免 app 层依赖 windows 类型
    pub fn id_by_hwnd(&self, hwnd: isize) -> Option<u32> {
        self.hwnds.iter().find(|(_, h)| **h == hwnd).map(|(id, _)| *id)
    }

    pub fn save(&self) {
        if let Err(e) = self.cfg.save(&self.path) {
            log_error!("保存配置失败: {e:#}");
        }
    }

    /// 配置里的围栏列表被整体替换（例如应用布局快照）后，重新对齐新建围栏 id 计数器：
    /// 布局里可能带着比当前 `next_id` 更大的 id，不同步的话随后新建围栏会生成重复 id
    pub fn resync_next_id(&mut self) {
        self.next_id = self.next_id.max(self.cfg.next_id());
    }
}


/// 把围栏配置校正到各自所在显示器的工作区：
/// 1. 尺寸 / 坐标按 `work_for_rect` 选出的所在屏 work 钳制，顶边贴近任一显示器顶边时吸附到该屏 top；
/// 2. 重叠围栏按显示器分组，用各自所在屏 work 就近挪到空位（不同屏的围栏互不干扰）。
///
/// 返回几何或折叠态发生变化的围栏 id（去重、升序）。
fn normalize_fences(
    fences: &mut [FenceConfig],
    monitors: &[MonitorInfo],
    fallback_work: (i32, i32, i32, i32),
    rollup_on: bool,
) -> Vec<u32> {
    let mut changed = Vec::new();
    for f in fences.iter_mut() {
        let before = (f.x, f.y, f.w, f.h, f.collapsed);
        let (wl, wt, wr, wb) =
            crate::monitors::work_for_rect(monitors, (f.x, f.y, f.x + f.w, f.y + f.h), fallback_work);
        let max_w = (wr - wl).max(MIN_W);
        let max_h = (wb - wt).max(MIN_H);
        f.w = f.w.clamp(MIN_W, max_w);
        f.h = f.h.clamp(MIN_H, max_h);
        // 贴近任一屏顶边 → 精确落到该屏顶边（y=0 / 副屏负顶边 / 上方副屏正顶边都适用）
        if let Some(top) = crate::monitors::snap_top_edge(monitors, f.y, fallback_work.1) {
            f.y = top;
        }
        f.x = f.x.clamp(wl, (wr - f.w).max(wl));
        f.y = f.y.clamp(wt, (wb - f.h).max(wt));
        // 启动校正只重置贴顶围栏的折叠态（贴顶在卷折开启时自动卷起、关闭时展开）；
        // 非贴顶围栏保留配置里手动卷起（视图 > 卷起）的状态，不能被启动覆盖
        if crate::monitors::is_top_edge(monitors, f.y) {
            f.collapsed = rollup_on;
        }
        if (f.x, f.y, f.w, f.h, f.collapsed) != before {
            changed.push(f.id);
        }
    }
    // 磁贴防重叠：按显示器分组，用各自所在屏工作区把后来者挪到最近空位
    let mut groups: HashMap<Option<usize>, Vec<usize>> = HashMap::new();
    for (i, f) in fences.iter().enumerate() {
        let key = crate::monitors::monitor_for_rect(monitors, (f.x, f.y, f.x + f.w, f.y + f.h));
        groups.entry(key).or_default().push(i);
    }
    for (key, idxs) in groups {
        let mwork = key
            .and_then(|k| monitors.get(k))
            .map(|m| m.work)
            .unwrap_or(fallback_work);
        let mut subset: Vec<FenceConfig> = idxs.iter().map(|&i| fences[i].clone()).collect();
        let moved = layout::resolve_startup_overlaps(&mut subset, mwork);
        if moved.is_empty() {
            continue;
        }
        for (k, &i) in idxs.iter().enumerate() {
            if (fences[i].x, fences[i].y) != (subset[k].x, subset[k].y) {
                fences[i].x = subset[k].x;
                fences[i].y = subset[k].y;
                if crate::monitors::is_top_edge(monitors, fences[i].y) {
                    fences[i].collapsed = rollup_on;
                }
                changed.push(fences[i].id);
            }
        }
    }
    changed.sort_unstable();
    changed.dedup();
    changed
}

/// 后台轮询预检所需的输入：需要复核真实位置的图标（图标索引, 期望屏幕 x, y）——
/// 归属图标 + 提交过目标位置、正在等待落位核验的自由图标（见 `move_pending`）
pub struct PollSpec {
    pub known_len: usize,
    /// 有归属图标在 icon_indices 里查不到（索引缓存过期 / 图标刚换位）→ 需要全量同步
    pub immediate: bool,
    /// 每 4 拍一次的周期兜底全量复核
    pub force_full: bool,
    /// 本次全量来自桌面事件的一次性标记（不是周期兜底 / 观察窗口）：
    /// 读回后若名单没变，预检层据此保留一拍复核，兜住 Explorer 晚提交改名
    pub event_full: bool,
    pub owned: Vec<(i32, i32, i32)>,
}

impl App {
    /// 通知平台起动画定时器（未注入回调时无操作，测试环境）
    pub fn request_anim_timer(&self) {
        if let Some(hook) = self.bridge.need_anim_timer {
            hook();
        }
    }

    /// 提交一批真实图标位置：平台注入了后台异步写入钩子时排队到 I/O 线程（不阻塞 UI / 钩子线程）；
    /// 测试或后台未启用时退回同步写入。返回是否已异步排队。
    pub fn submit_moves(&self, moves: &[(i32, i32, i32)]) -> bool {
        if moves.is_empty() {
            return true;
        }
        if let Some(hook) = self.bridge.apply_moves
            && hook(moves)
        {
            return true;
        }
        if let Some(sync) = self.bridge.apply_moves_sync {
            sync(moves);
            if let Some(note) = self.bridge.note_moves_submitted {
                note();
            }
        }
        false
    }

    /// 同步写入一批真实图标位置（不排队、不延长宽限）：退出还原等必须当场落地的路径用
    pub fn apply_moves_sync(&self, moves: &[(i32, i32, i32)]) {
        if let Some(sync) = self.bridge.apply_moves_sync {
            sync(moves);
        }
    }

    /// 写某一来源分组的钉子（未注入回调时无操作）
    pub(crate) fn set_pin_group(&self, group: u32, pins: &[(i32, i32, i32)]) {
        if let Some(hook) = self.bridge.set_pin_group {
            hook(group, pins);
        }
    }

    /// 撤掉一组钉子（围栏换行补间分组 / 拖动分组 / 滑动 / 避让）。平台钩子会在后台移动
    /// 尚未落地时延后撤除，避免真实位置还没写进 explorer 就撤钉造成图标闪回旧位置。
    pub fn clear_pin_group(&self, group: u32) {
        if let Some(hook) = self.bridge.clear_pin_group {
            hook(group);
        }
    }

    /// 把累积的脏区 / 钉子发给 explorer 内的钩子
    pub(crate) fn dock_flush(&self) {
        if let Some(hook) = self.bridge.flush {
            hook();
        }
    }

    pub(crate) fn dock_current_version(&self) -> u32 {
        self.bridge.current_version.map_or(0, |f| f())
    }

    pub(crate) fn dock_painted_version(&self) -> u32 {
        self.bridge.painted_version.map_or(0, |f| f())
    }

    /// 进程内驱动是否已消费到最新一帧（无平台 / 驱动未启用时为 true）
    pub(crate) fn dock_drive_settled(&self) -> bool {
        self.bridge.drive_settled.is_none_or(|f| f())
    }

    pub(crate) fn dock_drive_pending_items(&self) -> Vec<i32> {
        self.bridge.drive_pending_items.map_or_else(Vec::new, |f| f())
    }

    pub(crate) fn dock_active(&self) -> bool {
        self.bridge.dock_active.is_some_and(|f| f())
    }

    pub(crate) fn desk_ensure_free_positioning(&self, saved: u32) -> (u32, bool) {
        self.bridge.ensure_free_positioning.map_or((saved, false), |f| f(saved))
    }

    pub(crate) fn desk_read_icons(&self) -> Option<Vec<crate::desktop::IconInfo>> {
        self.bridge.read_icons.and_then(|f| f())
    }

    pub(crate) fn desk_icon_count(&self) -> Option<usize> {
        self.bridge.icon_count.and_then(|f| f())
    }

    pub(crate) fn desk_icon_position(&self, index: i32) -> Option<(i32, i32)> {
        self.bridge.icon_position.and_then(|f| f(index))
    }
}

/// 供 platform 层使用：窗口位置（屏幕坐标）= 围栏内容位置 - 阴影留白
pub fn window_origin(f: &FenceConfig) -> (i32, i32) {
    (f.x - SHADOW_PAD, f.y - SHADOW_PAD)
}

/// 测试共用夹具：注入固定单屏环境，避免依赖真机分辨率 / 多屏拓扑 / 桌面。
#[cfg(test)]
pub(crate) mod test_util {
    use super::*;
    use crate::monitors::ScreenEnv;
    use std::path::PathBuf;

    /// 测试用单屏 1920x1080（工作区同尺寸，无任务栏）
    pub(crate) fn mono_monitor() -> MonitorInfo {
        MonitorInfo { rect: (0, 0, 1920, 1080), work: (0, 0, 1920, 1080), primary: true, dpi: 96 }
    }

    /// 测试用单屏显示环境快照（1920x1080，工作区同尺寸）
    pub(crate) fn test_env() -> ScreenEnv {
        ScreenEnv { screen: (1920, 1080), work_area: (0, 0, 1920, 1080), monitors: vec![mono_monitor()] }
    }

    /// 每个测试 App 用独立的临时配置路径：save 能成功落盘，不会触发 log_error 去初始化全局日志目录
    pub(crate) fn tmp_cfg_path(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("corral-{tag}-test-{}-{n}.json", std::process::id()))
    }

    /// 标准测试 App：固定单屏 / 格子步进 / 贴顶边数据。
    /// `skip_startup_normalize` 为 true 时先以空列表构造 App，再直接装入 `fences`（跳过启动防重叠校正）。
    pub(crate) fn app_with_env(fences: Vec<FenceConfig>, skip_startup_normalize: bool) -> App {
        let mut cfg = Config::default();
        if !skip_startup_normalize {
            cfg.fences = fences.clone();
        }
        let mut app = App::new(cfg, tmp_cfg_path("app"), None, None, test_env());
        if skip_startup_normalize {
            app.cfg.fences = fences;
        }
        app.monitors = vec![mono_monitor()];
        app.screen = (1920, 1080);
        app.work_area = (0, 0, 1920, 1080);
        app.cell_w = 75;
        app.cell_h = 103;
        app.fence_cell_w = 91;
        app.fence_cell_h = 91;
        crate::config::set_edge_tops(vec![0]);
        app
    }
}
