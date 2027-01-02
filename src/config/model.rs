use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;

/// 标题栏高度（围栏内容区坐标，不含阴影留白）
pub const TITLE_H: i32 = 36;
/// 阴影留白：分层窗口四边比围栏本体大出来的像素数
/// 窗口相对配置矩形的留白。默认样式无投影/描边，留白必须为 0，
/// 否则挂载窗口会把 20px 的「模糊壁纸」画在面板外，形成一圈灰框。
pub const SHADOW_PAD: i32 = 0;
pub const MIN_W: i32 = 200;
pub const MIN_H: i32 = 140;
/// 围栏上边缘距屏幕顶端不超过这个值，视为贴顶（贴边自动卷起）
pub const EDGE_SNAP: i32 = 8;

/// 各显示器顶边 y 坐标集合（主屏通常为 0，副屏可能为负或正）。
/// 由 platform 层刷新显示器拓扑时通过 `set_edge_tops` 写入——config 不反向依赖 platform；
/// 尚未写入时按单屏顶边 0 处理，保持旧行为。
static EDGE_TOPS: Mutex<Vec<i32>> = Mutex::new(Vec::new());

/// 更新显示器顶边集合（platform::monitors 刷新时调用）
pub fn set_edge_tops(tops: Vec<i32>) {
    if let Ok(mut g) = EDGE_TOPS.lock() {
        let mut v = tops;
        v.sort_unstable();
        v.dedup();
        *g = v;
    }
}

/// 纯判定：y 是否距 `tops` 中任一顶边不超过 EDGE_SNAP（tops 为空时按单屏顶边 0）
pub fn near_edge_top(y: i32, tops: &[i32]) -> bool {
    if tops.is_empty() {
        return y.abs() <= EDGE_SNAP;
    }
    tops.iter().any(|&t| (y - t).abs() <= EDGE_SNAP)
}

/// y 是否贴在任一显示器顶边（使用 platform 层刷新好的顶边集合）
pub fn is_edge_top_y(y: i32) -> bool {
    match EDGE_TOPS.lock() {
        Ok(g) => near_edge_top(y, &g),
        Err(_) => near_edge_top(y, &[]),
    }
}
/// 围栏圆角半径。默认样式是轻微圆角（约 4px），不做大圆角胶囊。
pub const RADIUS: f32 = 4.0;
/// 标题栏悬停时左右控件（菜单 / 关闭）的点击宽度
pub const TITLE_CTRL_W: i32 = 28;

/// 默认的更新来源：本项目 GitHub 仓库（检查最新 Release 并下载安装包）
pub const DEFAULT_UPDATE_URL: &str = "https://github.com/QianLuo-Ly/Corral";

/// 背景色预设：名称 + RGB。数值偏深、偏灰，叠在模糊壁纸上呈现低饱和深色面板
pub const PALETTE: &[(&str, [u8; 3])] = &[
    ("石墨", [16, 29, 40]),
    ("靛蓝", [20, 38, 74]),
    ("青碧", [13, 52, 48]),
    ("暖橙", [70, 38, 21]),
    ("绯红", [72, 24, 33]),
    ("紫罗兰", [44, 29, 72]),
];

pub const DEFAULT_OPACITY: f32 = 0.88;
/// 贴顶卷折默认悬停感应范围（像素）
pub const DEFAULT_ROLLUP_PAD: i32 = 10;

/// 设置窗口界面主题：浅色 / 深色 / 跟随系统
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(into = "String", from = "String")]
pub enum ThemeMode {
    Light,
    #[default]
    Dark,
    System,
}

impl ThemeMode {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "light" => ThemeMode::Light,
            "system" => ThemeMode::System,
            _ => ThemeMode::Dark,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ThemeMode::Light => "light",
            ThemeMode::Dark => "dark",
            ThemeMode::System => "system",
        }
    }

    pub const ALL: [ThemeMode; 3] = [ThemeMode::Light, ThemeMode::Dark, ThemeMode::System];

    pub fn label(self) -> &'static str {
        match self {
            ThemeMode::Light => "浅色",
            ThemeMode::Dark => "深色",
            ThemeMode::System => "跟随系统",
        }
    }
}

impl From<String> for ThemeMode {
    fn from(s: String) -> Self {
        ThemeMode::from_str_lossy(&s)
    }
}

impl From<ThemeMode> for String {
    fn from(m: ThemeMode) -> Self {
        m.as_str().to_string()
    }
}

/// 标题栏停靠位置（Auto = 跟随停靠：贴顶在底、其余在顶）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TitlebarPos {
    #[default]
    Auto,
    Top,
    Bottom,
}

impl TitlebarPos {
    pub fn label(self) -> &'static str {
        match self {
            TitlebarPos::Auto => "自动（贴顶在底部）",
            TitlebarPos::Top => "始终在顶部",
            TitlebarPos::Bottom => "始终在底部",
        }
    }
}

/// 围栏排序方式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SortMode {
    #[default]
    None,
    Name,
    Size,
    ItemType,
    DateModified,
    DateCreated,
    DateAdded,
    OpenedCount,
    Category,
}

impl SortMode {
    pub const ALL: [SortMode; 9] = [
        SortMode::None,
        SortMode::Name,
        SortMode::Size,
        SortMode::ItemType,
        SortMode::DateModified,
        SortMode::DateCreated,
        SortMode::DateAdded,
        SortMode::OpenedCount,
        SortMode::Category,
    ];
    pub fn label(self) -> &'static str {
        match self {
            SortMode::None => "无（手动顺序）",
            SortMode::Name => "名称",
            SortMode::Size => "大小",
            SortMode::ItemType => "项目类型",
            SortMode::DateModified => "已修改日期",
            SortMode::DateCreated => "已创建日期",
            SortMode::DateAdded => "已添加日期",
            SortMode::OpenedCount => "打开次数",
            SortMode::Category => "分类",
        }
    }
}

/// 多桌面页定义（页 id 0 为默认页，隐式存在，可不在 pages 里）
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PageConfig {
    pub id: u32,
    pub name: String,
}

/// 布局备份快照（布局管理：保存 / 切换 / 恢复围栏几何与归属）
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct LayoutProfile {
    pub name: String,
    /// 保存时间（unix 秒）
    pub saved_at: u64,
    pub fences: Vec<FenceConfig>,
}

/// 全局行为设置（设置窗口里的各项开关，修改后即时生效并落盘）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// 贴顶围栏自动卷折（悬停展开、离开收起）
    pub rollup_enabled: bool,
    /// 贴顶卷折悬停感应范围（像素，0..=40）
    pub rollup_hover_pad: i32,
    /// 移动/缩放围栏时吸附到其他围栏与图标网格
    pub snap_enabled: bool,
    /// 双击桌面空白处展示面板（仅在速隐中恢复显示，不触发隐藏；字段名保留兼容旧配置）
    pub dblclick_hide_icons: bool,
    /// 新建围栏的默认背景色（PALETTE 下标）
    pub default_color: usize,
    /// 新建围栏的默认不透明度
    pub default_opacity: f32,
    /// 检查更新的来源：GitHub 仓库地址（也兼容自定义更新清单 JSON：{"version","url","notes"}）
    pub update_url: String,
    /// GitHub 访问令牌（私有仓库读 Release / 下载资产用；留空时回退环境变量 GITHUB_TOKEN / GH_TOKEN）
    pub github_token: String,
    /// 设置窗口主题（light / dark / system）
    pub theme: ThemeMode,
    /// 「我的图标哪里去了？」首次快速隐藏提示是否已确认（不再提示）
    pub quick_hide_hint_done: bool,
    /// 图标着色（给归属图标叠一层围栏色）
    pub icon_tinting: bool,
    /// Chameleon：图标按壁纸/围栏色融色
    pub chameleon: bool,
    /// Mica 云母材质背景（Windows 11 云母质感）
    pub mica: bool,
    /// Peek 浮空：图标隐藏后靠近/悬停浮出预览
    pub peek_enabled: bool,
    /// 隐藏桌面快捷方式左下角的箭头（Corral 运行期间生效，退出 / 关闭即还原）
    pub hide_shortcut_arrows: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            rollup_enabled: true,
            rollup_hover_pad: DEFAULT_ROLLUP_PAD,
            snap_enabled: true,
            dblclick_hide_icons: true,
            default_color: 0,
            default_opacity: DEFAULT_OPACITY,
            update_url: DEFAULT_UPDATE_URL.to_string(),
            github_token: String::new(),
            theme: ThemeMode::default(),
            quick_hide_hint_done: false,
            icon_tinting: false,
            chameleon: false,
            mica: false,
            peek_enabled: false,
            hide_shortcut_arrows: true,
        }
    }
}

/// 桌面图标原始位置快照（屏幕坐标），用于「还原桌面图标位置」
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IconPos {
    pub name: String,
    pub x: i32,
    pub y: i32,
}

/// 自动归类规则：新图标（或整理时未归属的图标）名字命中 pattern 就归入 fence_id 指定的围栏。
/// pattern 支持逗号 / 分号分隔多个子句，全部忽略大小写：`*.lnk`（后缀）、`前缀*`、`*包含*`、
/// 普通关键词（包含）、`type:<类别>`、`ext:a,b`、`size:>10MB`、`modified:<7d`、`created:>30d`；
/// `!` 或 `-` 前缀为排除子句（任一命中则整条不命中）。详见 `app::rules`。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Rule {
    pub fence_id: u32,
    pub pattern: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct FenceConfig {
    pub id: u32,
    pub title: String,
    /// 围栏本体左上角（屏幕物理像素，不含阴影留白）
    pub x: i32,
    pub y: i32,
    /// 展开态尺寸
    pub w: i32,
    pub h: i32,
    pub collapsed: bool,
    /// PALETTE 下标
    pub color: usize,
    /// 0.0..=1.0
    pub opacity: f32,
    /// 归属这个围栏的桌面图标显示名（按此顺序排网格）
    pub icons: Vec<String>,
    /// 每围栏锁定（持久化）：锁住后不可拖动 / 缩放 / 删除 / 改名
    pub locked: bool,
    /// 从「快速隐藏」排除：双击桌面隐藏图标时保留该围栏
    pub exclude_quick_hide: bool,
    /// 标题栏位置（自动 / 强制顶部 / 强制底部）
    pub title_pos: TitlebarPos,
    /// 图标间距缩放系数（调整间距，0.6..=1.8）
    pub spacing_scale: f32,
    /// 外观：色相偏移（-180..=180 度）
    pub hue_shift: f32,
    /// 外观：饱和度系数（0..=2）
    pub saturation: f32,
    /// 外观：亮度系数（0..=2）
    pub brightness: f32,
    /// 编辑颜色：自定义背景色（None 用 PALETTE 预设）
    pub custom_color: Option<[u8; 3]>,
    /// 所属桌面页（0 = 默认页）
    pub page: u32,
    /// Tab 组 id（0 = 独立围栏；>0 同组围栏合并为标签组）
    pub tab_group: u32,
    /// Folder Portal：绑定磁盘文件夹时，围栏内容显示该文件夹
    pub portal_path: Option<String>,
    /// 溢出滚动：当前滚动到的行偏移
    pub scroll_row: i32,
    /// 排序方式（None = 手动顺序，即 icons 顺序）
    pub sort_mode: SortMode,
}

impl Default for FenceConfig {
    fn default() -> Self {
        Self {
            id: 0,
            title: String::new(),
            x: 80,
            y: 80,
            w: 340,
            h: 260,
            collapsed: false,
            color: 0,
            opacity: DEFAULT_OPACITY,
            icons: Vec::new(),
            locked: false,
            exclude_quick_hide: false,
            title_pos: TitlebarPos::Auto,
            spacing_scale: 1.0,
            hue_shift: 0.0,
            saturation: 1.0,
            brightness: 1.0,
            custom_color: None,
            page: 0,
            tab_group: 0,
            portal_path: None,
            scroll_row: 0,
            sort_mode: SortMode::None,
        }
    }
}

impl FenceConfig {
    /// 当前显示高度（折叠时只剩标题栏）
    pub fn display_h(&self) -> i32 {
        if self.collapsed { TITLE_H } else { self.h }
    }

    /// 是否吸附在任一显示器顶部（贴顶后标题栏自动移到面板底部）
    pub fn is_edge_top(&self) -> bool {
        is_edge_top_y(self.y)
    }

    /// 图标内容区相对围栏左上角的 y 偏移：标题栏在底部时图标从顶部开始，标题栏在顶部时让出标题带
    pub fn content_top_offset(&self) -> i32 {
        if self.titlebar_at_bottom() { 0 } else { TITLE_H }
    }

    pub fn palette(&self) -> (&'static str, [u8; 3]) {
        let i = self.color.min(PALETTE.len() - 1);
        PALETTE[i]
    }

    /// 标题栏是否在面板底部：title_pos 强制优先，Auto 时贴顶围栏在底部
    pub fn titlebar_at_bottom(&self) -> bool {
        match self.title_pos {
            TitlebarPos::Top => false,
            TitlebarPos::Bottom => true,
            TitlebarPos::Auto => self.is_edge_top(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub version: u32,
    pub fences: Vec<FenceConfig>,
    /// 首次接管桌面图标前的原始布局快照
    pub desktop_backup: Option<Vec<IconPos>>,
    /// 接管期间被临时关掉的桌面视图标志（自动排列 / 对齐网格）的原始值。
    /// 持久化保存是为了防止 Corral 崩溃/被强杀后丢失原值、下次启动无法还原（启动时再覆盖会把它当成新原值）
    pub desktop_folder_flags: Option<u32>,
    /// 新图标/未归属图标的自动归类规则
    pub rules: Vec<Rule>,
    /// 退出 Corral 时是否把桌面图标还原到接管前的位置。
    /// 默认 false：退出时按「当前排序方式」自动整理桌面图标（见 `arrange_on_exit`），
    /// 不让图标死板留在围栏消失的位置上；需要精确还原接管前坐标时用菜单里的
    /// 「还原桌面图标位置」手动操作。
    pub restore_on_exit: bool,
    /// 退出（含被强杀 / IDE 停止运行）时按当前排序方式自动整理桌面图标：把所有图标
    /// 重新从左列起排满桌面网格，围栏里原来那些图标也一起回到整齐的桌面排列里。
    /// 默认开启；开启 `restore_on_exit` 时以精确还原接管前坐标为准，不再重复整理。
    pub arrange_on_exit: bool,
    /// 全局行为设置
    pub settings: Settings,
    /// 多桌面页定义（id 0 默认页隐式存在）
    pub pages: Vec<PageConfig>,
    /// 默认页（id 0）的自定义显示名称；空 = 使用内置「默认页面」
    pub default_page_name: String,
    /// 当前桌面页 id
    pub active_page: u32,
    /// 布局备份（布局管理）
    pub layouts: Vec<LayoutProfile>,
    /// 图标打开次数统计（按显示名；打开次数排序用）
    pub open_counts: HashMap<String, u32>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: 5,
            fences: Vec::new(),
            desktop_backup: None,
            desktop_folder_flags: None,
            rules: Vec::new(),
            restore_on_exit: false,
            arrange_on_exit: true,
            settings: Settings::default(),
            pages: Vec::new(),
            default_page_name: String::new(),
            active_page: 0,
            layouts: Vec::new(),
            open_counts: HashMap::new(),
        }
    }
}
