//! 围栏图标排序（9 种方式）与图标元数据解析。
//!
//! - 元数据（大小 / 修改时间 / 创建时间 / 真实扩展名）从桌面文件解析：图标显示名可能省略
//!   扩展名（如「年度报告」对应 `年度报告.docx`），解析时同时匹配 `name` 与 `name.*`；
//!   找不到文件（此电脑 / 回收站这类系统图标）按兜底规则排最后并用名称比较。
//! - 排序核心 `sort_icon_names` 通过注入的元数据闭包取数，桌面文件系统之外的来源（测试 /
//!   未来缓存）也可以复用；`SystemMetaFetcher` 是一次扫描桌面目录后的真实实现。

use super::*;
use crate::config::SortMode;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// 图标元数据快照：`found=false` 表示桌面上找不到对应文件（系统图标等）
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IconInfo {
    pub found: bool,
    pub is_dir: bool,
    /// 文件字节数（目录记 0）
    pub size: Option<u64>,
    /// 修改时间（unix 秒）
    pub modified: Option<u64>,
    /// 创建时间（unix 秒；系统不提供时退回修改时间）
    pub created: Option<u64>,
    /// 真实扩展名（小写、不含点；无扩展名为空串）
    pub ext: String,
}

impl IconInfo {
    /// 仅从显示名推断扩展名（找不到磁盘文件 / 不需要磁盘 IO 时的兜底）
    pub fn from_name(name: &str) -> Self {
        Self { ext: ext_of_name(name), ..Default::default() }
    }
}

/// 从文件名取扩展名：最后一个 `.` 之后的部分（没有点 / 点开头 / 过长的伪后缀视为无扩展名）
pub fn ext_of_name(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() && ext.chars().count() <= 16 => {
            ext.to_lowercase()
        }
        _ => String::new(),
    }
}

/// 桌面目录候选：公共桌面 + 当前用户桌面（大小写不敏感匹配）
fn desktop_dirs() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = Vec::new();
    for key in ["PUBLIC", "USERPROFILE"] {
        if let Some(base) = std::env::var_os(key) {
            let p = PathBuf::from(base).join("Desktop");
            if !v.contains(&p) {
                v.push(p);
            }
        }
    }
    v
}

/// 真实桌面文件元数据抓取器：创建时扫描一次桌面目录（小写文件名 → 路径），之后按名 O(1) 解析。
pub struct SystemMetaFetcher {
    files: Vec<(String, PathBuf)>,
}

impl SystemMetaFetcher {
    pub fn new() -> Self {
        Self::with_dirs(desktop_dirs())
    }

    /// 指定目录构造（测试注入临时目录用）
    pub fn with_dirs(dirs: Vec<PathBuf>) -> Self {
        let mut files: Vec<(String, PathBuf)> = Vec::new();
        for d in dirs {
            let Ok(rd) = std::fs::read_dir(&d) else { continue };
            for e in rd.flatten() {
                let fname = e.file_name().to_string_lossy().to_string();
                files.push((fname.to_lowercase(), e.path()));
            }
        }
        files.sort_by(|a, b| a.0.cmp(&b.0));
        Self { files }
    }

    /// 把图标显示名解析成磁盘路径：先精确匹配文件名，再匹配省略扩展名的 `name.*`
    /// （多个候选时取文件名最短者，结果确定）。
    fn resolve(&self, name: &str) -> Option<&Path> {
        let key = name.to_lowercase();
        if let Some((_, p)) = self.files.iter().find(|(f, _)| *f == key) {
            return Some(p.as_path());
        }
        let prefix = format!("{key}.");
        self.files
            .iter()
            .filter(|(f, _)| f.starts_with(&prefix))
            .min_by_key(|(f, _)| f.chars().count())
            .map(|(_, p)| p.as_path())
    }

    /// 抓取图标元数据
    pub fn fetch(&self, name: &str) -> IconInfo {
        let Some(path) = self.resolve(name) else {
            return IconInfo::from_name(name);
        };
        let mut info = IconInfo { found: true, ..Default::default() };
        match std::fs::metadata(path) {
            Ok(md) => {
                info.is_dir = md.is_dir();
                info.size = Some(if info.is_dir { 0 } else { md.len() });
                info.modified = md
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs());
                let created = md
                    .created()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs());
                info.created = created.or(info.modified);
                info.ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
                if info.ext.is_empty() {
                    info.ext = ext_of_name(name);
                }
            }
            Err(_) => {
                info.found = false;
                info.ext = ext_of_name(name);
            }
        }
        info
    }
}

// ---------------------------------------------------------------- 分类

/// 排序用分类序号（顺序与「分类」排序一致）：文件夹、压缩包、文档、图片、视频、音乐、程序/快捷方式、其他
pub fn category_of(info: &IconInfo) -> u8 {
    if info.is_dir {
        return 0;
    }
    match info.ext.as_str() {
        "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" | "iso" => 1,
        "doc" | "docx" | "txt" | "md" | "pdf" | "rtf" | "xls" | "xlsx" | "ppt" | "pptx" | "csv" | "wps" | "et"
        | "dps" | "odt" | "ods" => 2,
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "svg" | "ico" | "tif" | "tiff" | "psd" | "heic" => 3,
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "flv" | "webm" | "m4v" | "mpg" | "mpeg" | "ts" => 4,
        "mp3" | "wav" | "flac" | "aac" | "ogg" | "m4a" | "wma" | "ape" => 5,
        "exe" | "lnk" | "msi" | "bat" | "cmd" | "com" | "scr" | "url" | "appref-ms" => 6,
        _ => 7,
    }
}

pub(crate) fn name_cmp(a: &str, b: &str) -> Ordering {
    // 与 Explorer「按名称」一致：StrCmpLogicalW 做数字自然序（2 < 10）与系统区域设置排序（中文按拼音）。
    // 简单大小写字典序会把 "AI 空间" 排到中文后面、把 "2" 排在 "10" 后面，体感上就是"没排序"。
    use windows::Win32::UI::Shell::StrCmpLogicalW;
    let wa: Vec<u16> = a.encode_utf16().chain(std::iter::once(0)).collect();
    let wb: Vec<u16> = b.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        (StrCmpLogicalW(windows::core::PCWSTR(wa.as_ptr()), windows::core::PCWSTR(wb.as_ptr())) as i32)
            .cmp(&0)
    }
}

/// 单项比较；`found=false` 的兜底项（系统图标）在需要元数据的排序里一律排最后并按名称比较
fn cmp_items(
    mode: SortMode,
    open_counts: &HashMap<String, u32>,
    a: &(String, IconInfo),
    b: &(String, IconInfo),
) -> Ordering {
    let (na, ia) = (&a.0, &a.1);
    let (nb, ib) = (&b.0, &b.1);
    let found_first = ib.found.cmp(&ia.found);
    match mode {
        SortMode::None => Ordering::Equal,
        SortMode::Name => name_cmp(na, nb),
        SortMode::OpenedCount => {
            let ca = open_counts.get(na).copied().unwrap_or(0);
            let cb = open_counts.get(nb).copied().unwrap_or(0);
            cb.cmp(&ca).then_with(|| name_cmp(na, nb))
        }
        SortMode::Size => found_first.then_with(|| {
            let sa = if ia.is_dir { 0 } else { ia.size.unwrap_or(0) };
            let sb = if ib.is_dir { 0 } else { ib.size.unwrap_or(0) };
            sb.cmp(&sa).then_with(|| name_cmp(na, nb))
        }),
        SortMode::ItemType => found_first
            .then_with(|| ia.ext.cmp(&ib.ext))
            .then_with(|| name_cmp(na, nb)),
        SortMode::DateModified => found_first
            .then_with(|| ib.modified.unwrap_or(0).cmp(&ia.modified.unwrap_or(0)))
            .then_with(|| name_cmp(na, nb)),
        SortMode::DateCreated => found_first
            .then_with(|| ib.created.unwrap_or(0).cmp(&ia.created.unwrap_or(0)))
            .then_with(|| name_cmp(na, nb)),
        // 「已添加日期」没有单独的持久化时间戳：以文件创建时间（≈ 出现在桌面上的时刻）近似，
        // 取不到创建时间时退回修改时间；新加入的排前面。
        SortMode::DateAdded => found_first
            .then_with(|| {
                let ta = ia.created.or(ia.modified).unwrap_or(0);
                let tb = ib.created.or(ib.modified).unwrap_or(0);
                tb.cmp(&ta)
            })
            .then_with(|| name_cmp(na, nb)),
        SortMode::Category => found_first
            .then_with(|| category_of(ia).cmp(&category_of(ib)))
            .then_with(|| name_cmp(na, nb)),
    }
}

/// 按排序方式重排图标名列表；元数据通过 `fetch` 注入（测试 / 缓存可替换）。
/// 返回顺序是否发生变化；`SortMode::None`（手动顺序）或不足 2 项时不动。
pub fn sort_icon_names<F: FnMut(&str) -> IconInfo>(
    icons: &mut Vec<String>,
    mode: SortMode,
    open_counts: &HashMap<String, u32>,
    mut fetch: F,
) -> bool {
    if mode == SortMode::None || icons.len() < 2 {
        return false;
    }
    let original = icons.clone();
    let mut items: Vec<(String, IconInfo)> = icons.drain(..).map(|n| {
        let info = fetch(&n);
        (n, info)
    }).collect();
    // sort_by 是稳定排序；比较器末尾仍按名称兜底，结果与输入顺序无关
    items.sort_by(|a, b| cmp_items(mode, open_counts, a, b));
    *icons = items.into_iter().map(|(n, _)| n).collect();
    *icons != original
}

impl App {
    /// 该围栏的有效图标格步进：基础步进 × spacing_scale 四舍五入，最小 40。
    /// scale=1.0 时与 `fence_cell_w/h` 完全一致（保持既有几何行为与测试不变）。
    pub fn cell_for(&self, f: &FenceConfig) -> (i32, i32) {
        let s = if f.spacing_scale.is_finite() { f.spacing_scale.clamp(0.6, 1.8) } else { 1.0 };
        let cw = ((self.fence_cell_w.max(1) as f32) * s).round() as i32;
        let ch = ((self.fence_cell_h.max(1) as f32) * s).round() as i32;
        (cw.max(40), ch.max(40))
    }

    /// 按 `f.sort_mode` 重排该围栏的 icons（None 不改动）。返回顺序是否变化。
    pub fn resort_fence(&mut self, id: u32) -> bool {
        let Some(mode) = self.fence(id).map(|f| f.sort_mode) else {
            return false;
        };
        if mode == SortMode::None {
            return false;
        }
        let fetcher = SystemMetaFetcher::new();
        let open = &self.cfg.open_counts;
        let Some(f) = self.cfg.fences.iter_mut().find(|f| f.id == id) else {
            return false;
        };
        sort_icon_names(&mut f.icons, mode, open, |n| fetcher.fetch(n))
    }

    /// 设置排序方式并立即重排（调用方负责保存 + refresh）。返回顺序是否变化。
    pub fn set_sort_mode(&mut self, id: u32, mode: SortMode) -> bool {
        let Some(f) = self.fence_mut(id) else {
            return false;
        };
        f.sort_mode = mode;
        self.resort_fence(id)
    }

    /// 对所有 `sort_mode != None` 的围栏按当前桌面状态重排（sync 里归属变化后调用）。
    /// 手动顺序（None）的围栏不动。返回是否有围栏顺序发生变化。
    pub fn resort_sorted_fences(&mut self) -> bool {
        if !self.cfg.fences.iter().any(|f| f.sort_mode != SortMode::None) {
            return false;
        }
        let fetcher = SystemMetaFetcher::new();
        let open = &self.cfg.open_counts;
        let mut any = false;
        for f in &mut self.cfg.fences {
            if f.sort_mode == SortMode::None {
                continue;
            }
            if sort_icon_names(&mut f.icons, f.sort_mode, open, |n| fetcher.fetch(n)) {
                any = true;
            }
        }
        any
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(found: bool, is_dir: bool, size: u64, ext: &str) -> IconInfo {
        IconInfo {
            found,
            is_dir,
            size: Some(size),
            modified: Some(1000),
            created: Some(1000),
            ext: ext.to_string(),
        }
    }

    #[test]
    fn name_cmp_matches_explorer_logical_order() {
        assert_eq!(name_cmp("2", "10"), Ordering::Less, "数字按数值自然序");
        assert_eq!(name_cmp("AI 空间", "此电脑"), Ordering::Less, "ASCII 排在中文前");
        assert_eq!(name_cmp("此电脑", "回收站"), Ordering::Less, "中文按拼音序");
    }

    #[test]
    fn name_sort_ignores_case_and_is_stable() {
        let mut icons: Vec<String> = ["beta", "Alpha", "gamma", "alpha"].iter().map(|s| s.to_string()).collect();
        let changed = sort_icon_names(&mut icons, SortMode::Name, &HashMap::new(), IconInfo::from_name);
        assert!(changed);
        // 大写优先（ASCII 排列）但小写相同者保持稳定
        let lower: Vec<String> = icons.iter().map(|s| s.to_lowercase()).collect();
        assert_eq!(lower, vec!["alpha", "alpha", "beta", "gamma"]);
        // 已是该顺序再排一次不变化
        assert!(!sort_icon_names(&mut icons, SortMode::Name, &HashMap::new(), IconInfo::from_name));
        // None 不改手动顺序
        let mut manual = vec!["z".to_string(), "a".to_string()];
        assert!(!sort_icon_names(&mut manual, SortMode::None, &HashMap::new(), IconInfo::from_name));
        assert_eq!(manual, vec!["z", "a"]);
    }

    #[test]
    fn size_sort_desc_puts_unknown_last() {
        let sizes: HashMap<&str, u64> = [("small.txt", 10), ("big.iso", 9000), ("mid.pdf", 500)].into();
        let mut icons: Vec<String> = ["此电脑", "small.txt", "mid.pdf", "big.iso"].iter().map(|s| s.to_string()).collect();
        sort_icon_names(&mut icons, SortMode::Size, &HashMap::new(), |n| match sizes.get(n) {
            Some(&s) => info(true, false, s, &ext_of_name(n)),
            None => IconInfo::from_name(n), // found=false 系统图标
        });
        assert_eq!(icons, vec!["big.iso", "mid.pdf", "small.txt", "此电脑"]);
        // 两个兜底项之间按名称比较，且永远排在最后
        let mut icons: Vec<String> = ["回收站", "b.bin", "此电脑", "a.bin"].iter().map(|s| s.to_string()).collect();
        sort_icon_names(&mut icons, SortMode::Size, &HashMap::new(), |n| {
            if n.ends_with(".bin") { info(true, false, 5, "bin") } else { IconInfo::from_name(n) }
        });
        // 两个兜底项之间按系统名称序（拼音）比较：此(ci) < 回收(hui)，且永远排在最后
        assert_eq!(icons, vec!["a.bin", "b.bin", "此电脑", "回收站"]);
    }

    #[test]
    fn category_sort_orders_folders_archives_docs_images_videos_audio_exe_other() {
        let mut icons: Vec<String> = ["x.unknown", "run.exe", "song.mp3", "clip.mp4", "pic.png", "doc.pdf", "pack.zip", "folder"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        sort_icon_names(&mut icons, SortMode::Category, &HashMap::new(), |n| {
            if n == "folder" {
                info(true, true, 0, "")
            } else {
                info(true, false, 1, &ext_of_name(n))
            }
        });
        assert_eq!(icons, vec!["folder", "pack.zip", "doc.pdf", "pic.png", "clip.mp4", "song.mp3", "run.exe", "x.unknown"]);
    }

    #[test]
    fn opened_count_sort_desc_then_name_and_dates() {
        let mut counts: HashMap<String, u32> = HashMap::new();
        counts.insert("b".to_string(), 5);
        counts.insert("c".to_string(), 5);
        counts.insert("a".to_string(), 2);
        let mut icons: Vec<String> = ["d", "c", "a", "b"].iter().map(|s| s.to_string()).collect();
        sort_icon_names(&mut icons, SortMode::OpenedCount, &counts, IconInfo::from_name);
        assert_eq!(icons, vec!["b", "c", "a", "d"]);
        // 修改时间降序
        let mut icons: Vec<String> = ["old", "new", "mid"].iter().map(|s| s.to_string()).collect();
        sort_icon_names(&mut icons, SortMode::DateModified, &counts, |n| {
            let t = match n {
                "old" => 100,
                "mid" => 200,
                _ => 300,
            };
            IconInfo { found: true, modified: Some(t), created: Some(t), ..Default::default() }
        });
        assert_eq!(icons, vec!["new", "mid", "old"]);
    }

    #[test]
    fn item_type_sorts_by_extension_then_name() {
        let mut icons: Vec<String> = ["b.txt", "a.zip", "c.txt", "sys"].iter().map(|s| s.to_string()).collect();
        sort_icon_names(&mut icons, SortMode::ItemType, &HashMap::new(), |n| {
            if n == "sys" { IconInfo::from_name(n) } else { info(true, false, 1, &ext_of_name(n)) }
        });
        assert_eq!(icons, vec!["b.txt", "c.txt", "a.zip", "sys"]);
    }

    #[test]
    fn fetcher_resolves_display_name_without_extension_and_reads_metadata() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("corral-sort-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // 显示名「年度报告」对应 年度报告.docx（Explorer 隐藏扩展名时的显示名）
        let mut f = std::fs::File::create(dir.join("年度报告.docx")).unwrap();
        f.write_all(&vec![7u8; 2048]).unwrap();
        drop(f);
        std::fs::create_dir_all(dir.join("资料")).unwrap();
        let fetcher = SystemMetaFetcher::with_dirs(vec![dir.clone()]);
        let doc = fetcher.fetch("年度报告");
        assert!(doc.found && !doc.is_dir);
        assert_eq!(doc.size, Some(2048));
        assert_eq!(doc.ext, "docx");
        assert!(doc.created.is_some() && doc.modified.is_some());
        let folder = fetcher.fetch("资料");
        assert!(folder.found && folder.is_dir);
        assert_eq!(folder.size, Some(0));
        let sys = fetcher.fetch("此电脑");
        assert!(!sys.found);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn app_resort_only_touches_sorted_fences_and_keeps_manual_order() {
        let mut cfg = Config::default();
        let mut f1 = FenceConfig { id: 1, title: "sorted".into(), x: 100, y: 100, sort_mode: SortMode::Name, ..Default::default() };
        f1.icons = vec!["b".into(), "a".into()];
        let mut f2 = FenceConfig { id: 2, title: "manual".into(), x: 500, y: 100, ..Default::default() };
        f2.icons = vec!["z".into(), "y".into()];
        cfg.fences = vec![f1, f2];
        let mut app = App::new(cfg, PathBuf::new(), None, None, crate::app::test_util::test_env());
        app.cfg.open_counts.insert("x".into(), 3);
        assert!(app.resort_fence(1));
        assert_eq!(app.cfg.fences[0].icons, vec!["a", "b"]);
        assert!(!app.resort_fence(2));
        assert_eq!(app.cfg.fences[1].icons, vec!["z", "y"]);
    }
}
