use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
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

/// 配置损坏时尽量保留原文件：复制为 `config.json.corrupt-<unix秒>`，返回备份路径
fn backup_corrupt(path: &PathBuf) -> Option<PathBuf> {
    if !path.exists() {
        return None;
    }
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let backup = path.with_extension(format!("json.corrupt-{ts}"));
    std::fs::copy(path, &backup).ok().map(|_| backup)
}

impl Config {
    pub fn default_path() -> PathBuf {
        crate::paths::config_file()
    }

    pub fn load(path: &PathBuf) -> Config {
        let mut cfg = match std::fs::read_to_string(path) {
            Ok(text) => match serde_json::from_str::<Config>(&text) {
                Ok(c) => c,
                Err(e) => {
                    // 解析失败时先留一份损坏备份再退回默认配置，避免下次保存把用户原有布局彻底覆盖掉
                    let backup = backup_corrupt(path);
                    match backup {
                        Some(b) => log_warn!("配置解析失败 ({e})，已备份到 {} 并改用默认配置", b.display()),
                        None => log_warn!("配置解析失败 ({e})，改用默认配置"),
                    }
                    Config::default()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Config::default(),
            Err(e) => {
                log_warn!("读取配置失败 ({e})，改用默认配置");
                Config::default()
            }
        };
        // v3 → v4：退出时不再自动还原桌面图标位置，
        // 老配置里留下的 true 会在下次保存时永久改掉；用户仍可用菜单手动还原。
        if cfg.version < 4 {
            cfg.restore_on_exit = false;
        }
        cfg.sanitize();
        cfg
    }

    /// 把从磁盘读入（可能被手改/损坏/来自旧版本）的配置整理到安全范围：
    /// 尺寸/坐标/透明度钳制、ID 去重、归属图标去重，防止异常值导致超大分配或绘制异常
    pub fn sanitize(&mut self) {
        self.version = 5;
        self.settings.rollup_hover_pad = self.settings.rollup_hover_pad.clamp(0, 40);
        self.settings.default_color = self.settings.default_color.min(PALETTE.len() - 1);
        if !self.settings.default_opacity.is_finite() {
            self.settings.default_opacity = DEFAULT_OPACITY;
        }
        self.settings.default_opacity = self.settings.default_opacity.clamp(0.25, 1.0);
        self.settings.update_url = self.settings.update_url.trim().to_string();
        // 旧配置里 update_url 为空（老默认值）时自动指向项目仓库
        if self.settings.update_url.is_empty() {
            self.settings.update_url = DEFAULT_UPDATE_URL.to_string();
        }
        self.settings.github_token = self.settings.github_token.trim().chars().take(512).collect();
        if self.desktop_folder_flags == Some(0) {
            self.desktop_folder_flags = None;
        }
        // 夹到合理范围：单块围栏最大 4096 见方，最多 256 个围栏，防止损坏配置撑爆内存/CPU
        self.fences.truncate(256);
        let mut used_ids: HashSet<u32> = HashSet::new();
        let mut next_id = 1u32;
        let mut seen_icons: HashSet<String> = HashSet::new();
        for f in &mut self.fences {
            if f.id == 0 || f.id > 1_000_000 || !used_ids.insert(f.id) {
                while used_ids.contains(&next_id) || next_id == 0 {
                    next_id = next_id.saturating_add(1);
                }
                f.id = next_id;
                used_ids.insert(f.id);
                next_id = next_id.saturating_add(1);
            }
            f.w = f.w.clamp(MIN_W, 4096);
            f.h = f.h.clamp(MIN_H, 4096);
            f.x = f.x.clamp(-4096, 32768);
            f.y = f.y.clamp(-4096, 32768);
            if !f.opacity.is_finite() {
                f.opacity = DEFAULT_OPACITY;
            }
            f.opacity = f.opacity.clamp(0.25, 1.0);
            f.color = f.color.min(PALETTE.len() - 1);
            if f.title.chars().count() > 256 {
                f.title = f.title.chars().take(256).collect();
            }
            // 同一图标只能属于一个围栏，重复归属按先出现者为准
            f.icons.retain(|n| !n.is_empty() && seen_icons.insert(n.clone()));
        }
        self.rules.retain(|r| !r.pattern.trim().is_empty() && used_ids.contains(&r.fence_id));
        // ---- 新功能字段钳制 ----
        if self.default_page_name.chars().count() > 64 {
            self.default_page_name = self.default_page_name.chars().take(64).collect();
        }
        self.default_page_name = self.default_page_name.trim().to_string();
        self.pages.truncate(16);
        let mut used_pages: HashSet<u32> = HashSet::new();
        used_pages.insert(0);
        self.pages.retain_mut(|p| {
            if p.name.chars().count() > 64 {
                p.name = p.name.chars().take(64).collect();
            }
            !(p.id == 0 || p.id > 100_000 || !used_pages.insert(p.id))
        });
        let mut custom_pages = used_pages.clone();
        let mut missing_pages: Vec<u32> = Vec::new();
        for f in &self.fences {
            if f.page != 0 && f.page <= 100_000 && !custom_pages.contains(&f.page) {
                custom_pages.insert(f.page);
                missing_pages.push(f.page);
            }
        }
        missing_pages.sort_unstable();
        for id in missing_pages.into_iter().take(16usize.saturating_sub(self.pages.len())) {
            self.pages.push(PageConfig { id, name: format!("页面 {id}") });
        }
        let mut final_pages: HashSet<u32> = HashSet::new();
        final_pages.insert(0);
        for p in &self.pages {
            final_pages.insert(p.id);
        }
        if self.active_page != 0 && !final_pages.contains(&self.active_page) {
            self.active_page = 0;
        }
        for f in &mut self.fences {
            if f.spacing_scale == 0.0 || !f.spacing_scale.is_finite() {
                f.spacing_scale = 1.0;
            }
            f.spacing_scale = f.spacing_scale.clamp(0.6, 1.8);
            if !f.hue_shift.is_finite() {
                f.hue_shift = 0.0;
            }
            f.hue_shift = f.hue_shift.clamp(-180.0, 180.0);
            if !f.saturation.is_finite() || f.saturation <= 0.0 {
                f.saturation = 1.0;
            }
            f.saturation = f.saturation.clamp(0.0, 2.0);
            if f.brightness <= 0.0 || !f.brightness.is_finite() {
                f.brightness = 1.0;
            }
            f.brightness = f.brightness.clamp(0.0, 2.0);
            f.scroll_row = f.scroll_row.clamp(0, 10_000);
            f.portal_path = f.portal_path.take().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
            if f.page != 0 && !final_pages.contains(&f.page) {
                // 页 id 非法 / 超过页数上限 → 归回默认页
                f.page = 0;
            }
            // 非法标签组 id（过大 / 负数位模式）先归零；成员数 / 同页校验在循环后统一做
            if f.tab_group > 1_000_000 {
                f.tab_group = 0;
            }
        }
        // 标签组一致性：少于 2 个成员、或同组成员不在同一页的组，整组退回普通围栏（tab_group = 0）
        {
            let mut group_pages: HashMap<u32, (usize, u32)> = HashMap::new();
            let mut bad_groups: HashSet<u32> = HashSet::new();
            for f in &self.fences {
                if f.tab_group != 0 {
                    let e = group_pages.entry(f.tab_group).or_insert((0, f.page));
                    e.0 += 1;
                    if e.1 != f.page {
                        bad_groups.insert(f.tab_group);
                    }
                }
            }
            for (g, (cnt, _)) in &group_pages {
                if *cnt < 2 {
                    bad_groups.insert(*g);
                }
            }
            if !bad_groups.is_empty() {
                for f in &mut self.fences {
                    if bad_groups.contains(&f.tab_group) {
                        f.tab_group = 0;
                    }
                }
            }
        }
        self.layouts.truncate(32);
        for l in &mut self.layouts {
            if l.name.chars().count() > 64 {
                l.name = l.name.chars().take(64).collect();
            }
            // 布局里保存的围栏快照也要整理：手改配置 / 旧版本 / 异常导入可能把越界几何、
            // 超大数组留在 layouts 里；复用同一套 sanitize 规则（临时 Config 的 layouts 为空，不会递归）
            if !l.fences.is_empty() {
                l.fences = Self::sanitize_layout_fences(std::mem::take(&mut l.fences));
            }
        }
        if self.open_counts.len() > 2048 {
            let keep: HashSet<String> = self.fences.iter().flat_map(|f| f.icons.iter().cloned()).collect();
            self.open_counts.retain(|k, _| keep.contains(k));
            if self.open_counts.len() > 2048 {
                let mut keys: Vec<String> = self.open_counts.keys().cloned().collect();
                keys.sort_unstable();
                for k in keys.into_iter().take(self.open_counts.len() - 2048) {
                    self.open_counts.remove(&k);
                }
            }
        }
        if let Some(backup) = self.desktop_backup.as_mut() {
            backup.truncate(4096);
            for b in backup.iter_mut() {
                b.x = b.x.clamp(-32768, 32768);
                b.y = b.y.clamp(-32768, 32768);
                if b.name.len() > 1024 {
                    b.name = b.name.chars().take(1024).collect();
                }
            }
        }
    }

    /// 用同一套 `sanitize` 规则整理一段围栏列表（布局快照里的 fences、配置里的 layouts），
    /// 保证这些「暂存数据」在应用前也不会夹带越界几何 / 重复 id / 超量数组。
    pub fn sanitize_layout_fences(fences: Vec<FenceConfig>) -> Vec<FenceConfig> {
        let mut tmp = Config { fences, ..Config::default() };
        tmp.sanitize();
        tmp.fences
    }

    pub fn save(&self, path: &PathBuf) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("创建目录失败: {}", dir.display()))?;
        }
        // 复用线程局部序列化缓冲，避免每次保存都新分配一份 JSON 字符串（松手/归属变化时会频繁落盘）
        thread_local! {
            static SAVE_BUF: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        SAVE_BUF.with(|cell| -> Result<()> {
            let mut text = cell.borrow_mut();
            text.clear();
            serde_json::to_writer_pretty(&mut *text, self)?;
            // 先写临时文件再改名替换：直接覆盖写盘时中途崩溃/断电会把 config.json 截成半截 JSON，
            // 下次启动解析失败就退回默认配置，所有围栏布局一起丢失
            let tmp = path.with_extension("json.tmp");
            std::fs::write(&tmp, &*text)
                .with_context(|| format!("写入配置失败: {}", tmp.display()))?;
            if std::fs::rename(&tmp, path).is_err() {
                let _ = std::fs::remove_file(&tmp);
                std::fs::write(path, &*text)
                    .with_context(|| format!("写入配置失败: {}", path.display()))?;
            }
            Ok(())
        })
    }

    /// 首次运行：不预设示例围栏、不自动分组，桌面保持原样；
    /// 由用户自己用鼠标右键拖框创建分区
    pub fn first_run(_screen_w: i32, _screen_h: i32) -> Config {
        Config::default()
    }

    pub fn next_id(&self) -> u32 {
        self.fences.iter().map(|f| f.id).max().unwrap_or(0) + 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locked_flag_and_new_fields_persist_through_save_and_load() {
        let mut cfg = Config::default();
        let mut f = FenceConfig {
            id: 1,
            title: "锁".into(),
            locked: true,
            exclude_quick_hide: true,
            spacing_scale: 1.2,
            ..Default::default()
        };
        f.title_pos = TitlebarPos::Bottom;
        f.sort_mode = SortMode::Size;
        cfg.fences.push(f);
        let path = std::env::temp_dir().join(format!("corral-test-config-{}.json", std::process::id()));
        cfg.save(&path).unwrap();
        let loaded = Config::load(&path);
        let _ = std::fs::remove_file(&path);
        assert_eq!(loaded.fences.len(), 1);
        let f = &loaded.fences[0];
        assert!(f.locked);
        assert!(f.exclude_quick_hide);
        assert_eq!(f.title_pos, TitlebarPos::Bottom);
        assert_eq!(f.sort_mode, SortMode::Size);
        assert!((f.spacing_scale - 1.2).abs() < 1e-6);
        // 旧配置缺字段时：默认不锁定、手动顺序、自动标题栏位置
        let legacy = FenceConfig::default();
        assert!(!legacy.locked);
        assert_eq!(legacy.sort_mode, SortMode::None);
        assert_eq!(legacy.title_pos, TitlebarPos::Auto);
    }

    #[test]
    fn near_edge_top_matches_any_monitor_top_edge() {
        // 单屏：顶边 0 附近（含略高于顶边）都算贴顶
        assert!(near_edge_top(0, &[0]));
        assert!(near_edge_top(8, &[0]));
        assert!(near_edge_top(-5, &[0]));
        assert!(!near_edge_top(9, &[0]));
        // 多屏：主屏顶边 0 + 上方副屏顶边 -1080（或左侧副屏顶边 0）
        let tops = [-1080, 0];
        assert!(near_edge_top(-1080, &tops));
        assert!(near_edge_top(-1075, &tops));
        assert!(near_edge_top(-1086, &tops));
        assert!(near_edge_top(3, &tops));
        // 副屏中部的 y 绝不能被主屏顶边 0 的旧判定误判为贴顶
        assert!(!near_edge_top(-500, &tops));
        assert!(!near_edge_top(-1070, &tops));
        // 空集合按单屏顶边 0 兼容旧行为
        assert!(near_edge_top(0, &[]));
        assert!(near_edge_top(8, &[]));
        assert!(!near_edge_top(20, &[]));
    }

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn sanitize_clamps_dedups_and_is_idempotent() {
        let mut cfg = Config::default();
        cfg.fences = vec![
            FenceConfig {
                id: 0,
                w: -50,
                h: 0,
                x: -99999,
                y: 99999,
                opacity: f32::NAN,
                color: 999,
                spacing_scale: 0.0,
                hue_shift: f32::INFINITY,
                saturation: -1.0,
                brightness: 0.0,
                scroll_row: -9,
                icons: vec!["a".into(), "".into(), "a".into()],
                page: 99,
                ..Default::default()
            },
            FenceConfig {
                id: 7,
                w: 10,
                h: 10,
                x: 0,
                y: 0,
                opacity: 2.0,
                color: 0,
                title: "长".repeat(300),
                icons: vec!["a".into(), "b".into()],
                page: 5,
                ..Default::default()
            },
            FenceConfig { id: 7, icons: vec!["c".into()], ..Default::default() },
        ];
        cfg.rules = vec![
            Rule { fence_id: 7, pattern: "  ".into() },
            Rule { fence_id: 99, pattern: "*.txt".into() },
            Rule { fence_id: 7, pattern: "*.txt".into() },
        ];
        cfg.pages = (0..20).map(|i| PageConfig { id: i, name: "页".into() }).collect();
        cfg.active_page = 999;
        cfg.layouts = (0..40).map(|i| LayoutProfile { name: "名".repeat(80), saved_at: i, fences: vec![] }).collect();
        cfg.open_counts = (0..3000).map(|i| (format!("k{i}"), 1u32)).collect();
        // 超过 16 个标签组成员上限的越界组 id 先归零；单成员 / 跨页组也要拆
        cfg.fences[0].tab_group = 2_000_000;
        cfg.fences[1].tab_group = 33;
        cfg.fences[2].tab_group = 33;
        cfg.fences[1].page = 5;
        cfg.fences[2].page = 5;
        cfg.sanitize();
        let snapshot = serde_json::to_string(&cfg).unwrap();
        cfg.sanitize();
        assert_eq!(serde_json::to_string(&cfg).unwrap(), snapshot, "sanitize 必须幂等");

        assert_eq!(cfg.fences.len(), 3);
        // 尺寸 / 坐标 / 外观全部回到合法范围
        for f in &cfg.fences {
            assert!(f.w >= MIN_W && f.w <= 4096);
            assert!(f.h >= MIN_H && f.h <= 4096);
            assert!((-4096..=32768).contains(&f.x));
            assert!((-4096..=32768).contains(&f.y));
            assert!((0.25..=1.0).contains(&f.opacity));
            assert!(f.color < PALETTE.len());
            assert!((0.6..=1.8).contains(&f.spacing_scale));
            assert!((-180.0..=180.0).contains(&f.hue_shift));
            assert!((0.0..=2.0).contains(&f.saturation) && f.saturation > 0.0);
            assert!((0.0..=2.0).contains(&f.brightness) && f.brightness > 0.0);
            assert!((0..=10_000).contains(&f.scroll_row));
            assert!(f.title.chars().count() <= 256);
        }
        // id 去重且都合法
        let ids: HashSet<u32> = cfg.fences.iter().map(|f| f.id).collect();
        assert_eq!(ids.len(), 3);
        assert!(ids.iter().all(|&id| (1..=1_000_000).contains(&id)));
        // 图标全局唯一（按先出现者为准）
        assert_eq!(cfg.fences[0].icons, vec!["a".to_string()]);
        assert_eq!(cfg.fences[1].icons, vec!["b".to_string()]);
        assert_eq!(cfg.fences[2].icons, vec!["c".to_string()]);
        // 页：最多 16 条（含默认页 id 0 被视为已占用，自定义页总数不超过 15 条保留 + 缺失补全）
        assert!(cfg.pages.len() <= 16);
        assert!(cfg.pages.iter().all(|p| p.id != 0 && p.id <= 100_000));
        assert!(cfg.active_page == 0 || cfg.pages.iter().any(|p| p.id == cfg.active_page));
        // 页 5 无效（pages 被截断后是否保留看截断）：围栏不能引用不存在的页
        for f in &cfg.fences {
            assert!(f.page == 0 || cfg.pages.iter().any(|p| p.id == f.page), "围栏引用了不存在的页");
        }
        // 标签组：跨页 / 单成员组被拆
        for f in &cfg.fences {
            if f.tab_group != 0 {
                assert!(f.tab_group <= 1_000_000);
                assert!(cfg.fences.iter().filter(|g| g.tab_group == f.tab_group).count() >= 2);
                assert!(cfg.fences.iter().filter(|g| g.tab_group == f.tab_group).all(|g| g.page == f.page));
            }
        }
        // 规则只保留有效围栏与非空模式
        assert!(cfg.rules.iter().all(|r| ids.contains(&r.fence_id) && !r.pattern.trim().is_empty()));
        assert_eq!(cfg.rules.len(), 1);
        // 布局截断 32 条且名字截到 64 字
        assert_eq!(cfg.layouts.len(), 32);
        assert!(cfg.layouts.iter().all(|l| l.name.chars().count() <= 64));
        // open_counts 压回上限且只留当前归属图标
        assert!(cfg.open_counts.len() <= 2048);
        assert!(cfg.open_counts.keys().all(|k| ["a", "b", "c"].contains(&k.as_str())));
    }

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn sanitize_keeps_valid_tab_group_and_page_and_resets_only_bad_ones() {
        let mut cfg = Config::default();
        cfg.pages = vec![PageConfig { id: 3, name: "工作页".into() }];
        cfg.active_page = 3;
        cfg.fences = vec![
            FenceConfig { id: 1, page: 3, tab_group: 9, ..Default::default() },
            FenceConfig { id: 2, page: 3, tab_group: 9, ..Default::default() },
            // 跨页组 10：拆
            FenceConfig { id: 3, page: 3, tab_group: 10, ..Default::default() },
            FenceConfig { id: 4, page: 0, tab_group: 10, ..Default::default() },
            // 单成员组 11：拆
            FenceConfig { id: 5, page: 0, tab_group: 11, ..Default::default() },
            // 引用非法页 id 100001（超出页 id 上限）→ 归默认页
            FenceConfig { id: 6, page: 100_001, ..Default::default() },
        ];
        cfg.sanitize();
        assert_eq!(cfg.active_page, 3);
        assert_eq!(cfg.fences[0].tab_group, 9);
        assert_eq!(cfg.fences[1].tab_group, 9);
        assert_eq!(cfg.fences[2].tab_group, 0);
        assert_eq!(cfg.fences[3].tab_group, 0);
        assert_eq!(cfg.fences[4].tab_group, 0);
        assert_eq!(cfg.fences[5].page, 0);
        // 合法范围内的未知页（如手改配置）会自动补全页定义而不是丢归属
        cfg.fences[5].page = 4;
        cfg.sanitize();
        assert_eq!(cfg.fences[5].page, 4);
        assert!(cfg.pages.iter().any(|p| p.id == 4 && p.name == "页面 4"));
    }

    #[test]
    fn load_corrupt_json_backs_up_and_falls_back_to_default() {
        let dir = std::env::temp_dir().join(format!("corral-corrupt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(&path, "{ this is not json").unwrap();
        let cfg = Config::load(&path);
        assert!(cfg.fences.is_empty());
        assert_eq!(cfg.version, 5);
        // 原文件保留，并生成 corrupt 备份
        let backups: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
            .collect();
        assert_eq!(backups.len(), 1, "损坏配置必须备份后再回退默认");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ this is not json");
        // 不存在的文件直接默认，不产生备份
        let missing = dir.join("missing.json");
        assert!(Config::load(&missing).fences.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn sanitize_reset_open_counts_keeps_only_owned_icons_before_capping() {
        let mut cfg = Config::default();
        cfg.fences = vec![FenceConfig {
            id: 1,
            icons: (0..2500).map(|i| format!("icon{i}")).collect(),
            ..Default::default()
        }];
        cfg.open_counts = (0..2500).map(|i| (format!("icon{i}"), i as u32)).collect();
        cfg.open_counts.insert("free-not-owned".into(), 5);
        cfg.sanitize();
        assert!(!cfg.open_counts.contains_key("free-not-owned"));
        assert_eq!(cfg.open_counts.len(), 2048);
    }

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn sanitize_also_cleans_fences_stored_inside_saved_layouts() {
        let mut cfg = Config::default();
        cfg.layouts = vec![LayoutProfile {
            name: "带坏数据的布局".into(),
            saved_at: 1,
            fences: vec![
                FenceConfig { id: 0, w: 999_999, h: -5, x: 999_999, y: -999_999, opacity: f32::NAN, ..Default::default() },
                FenceConfig { id: 0, ..Default::default() },
            ],
        }];
        cfg.sanitize();
        let fs = &cfg.layouts[0].fences;
        assert_eq!(fs.len(), 2);
        assert!(fs[0].id >= 1 && fs[1].id >= 1 && fs[0].id != fs[1].id);
        for f in fs {
            assert!((MIN_W..=4096).contains(&f.w) && (MIN_H..=4096).contains(&f.h));
            assert!((-4096..=32768).contains(&f.x) && (-4096..=32768).contains(&f.y));
            assert!(f.opacity.is_finite() && (0.25..=1.0).contains(&f.opacity));
        }
        // 幂等：再次整理结果不变
        cfg.sanitize();
        assert_eq!(cfg.layouts[0].fences.len(), 2);
    }
}
