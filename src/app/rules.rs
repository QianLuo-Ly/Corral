//! 自动归类规则引擎（扩展语法）。
//!
//! 子句用逗号 / 分号分隔，全部忽略大小写；`!` 或 `-` 前缀表示排除子句，任一排除子句命中则
//! 整条规则不命中。正子句之间是「或」关系：没有正子句（如只写 `!*.tmp`）时，未被排除的图标都命中。
//!
//! 支持的子句：
//! - 普通关键词：包含匹配（保留旧语义）
//! - `*.ext`：后缀匹配；`*关键词*`：包含匹配
//! - `type:<类别>[|类别…]`：folder / file / image / video / audio / archive / doc / exe / shortcut / other
//! - `ext:a,b`（`|` 亦可）：按真实扩展名匹配（等价 `*.a`；`ext:jpg,png` 逗号后不带冒号的
//!   片段会并回同一条 ext 子句）
//! - `size:>10MB` / `size:<100KB`（支持 B / KB / MB / GB；目录不参与大小判定）
//! - `modified:<7d` / `modified:>30d`、`created:...`（d 天 / w 周 / h 小时 / m 分 / s 秒 / mo 月 / y 年）
//! - 未知前缀子句（如 `foo:bar`）按旧的关键词包含兜底
//!
//! 大小 / 日期取不到（自由图标、此电脑 / 回收站这类系统项）时不命中带对应子句的规则。
//! 图标显示名可能省略扩展名：需要文件信息（type / ext / size / modified / created）时通过
//! `SystemMetaFetcher` 解析桌面文件（同时匹配 `name` 与 `name.*`）。

use super::sort::{IconInfo, SystemMetaFetcher};
use super::*;
use crate::config::Rule;
use std::time::UNIX_EPOCH;

/// 比较运算符
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuleOp {
    Gt,
    Ge,
    Lt,
    Le,
    Eq,
}

fn cmp_num(v: f64, th: f64, op: RuleOp) -> bool {
    match op {
        RuleOp::Gt => v > th,
        RuleOp::Ge => v >= th,
        RuleOp::Lt => v < th,
        RuleOp::Le => v <= th,
        RuleOp::Eq => (v - th).abs() <= 0.5,
    }
}

/// 解析一个带运算符的数值子句（如 `>10MB`、`<7d`），返回 (运算符, 数值, 单位)
fn parse_op_value(s: &str) -> Option<(RuleOp, f64, &str)> {
    let s = s.trim();
    let (op, rest) = if let Some(r) = s.strip_prefix(">=") {
        (RuleOp::Ge, r)
    } else if let Some(r) = s.strip_prefix("<=") {
        (RuleOp::Le, r)
    } else if let Some(r) = s.strip_prefix("==") {
        (RuleOp::Eq, r)
    } else if let Some(r) = s.strip_prefix('>') {
        (RuleOp::Gt, r)
    } else if let Some(r) = s.strip_prefix('<') {
        (RuleOp::Lt, r)
    } else {
        let r = s.strip_prefix('=')?;
        (RuleOp::Eq, r)
    };
    let rest = rest.trim();
    let end = rest
        .char_indices()
        .take_while(|(_, c)| c.is_ascii_digit() || *c == '.')
        .last()
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or(0);
    if end == 0 {
        return None;
    }
    let num: f64 = rest[..end].parse().ok()?;
    Some((op, num, rest[end..].trim()))
}

/// 大小单位 → 字节倍率（B / K / M / G / T，默认字节）
fn size_unit(unit: &str) -> Option<u64> {
    match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" | "字节" => Some(1),
        "k" | "kb" | "kib" | "千字节" => Some(1024),
        "m" | "mb" | "mib" | "兆字节" => Some(1024 * 1024),
        "g" | "gb" | "gib" | "吉字节" => Some(1024 * 1024 * 1024),
        "t" | "tb" | "tib" => Some(1024u64 * 1024 * 1024 * 1024),
        _ => None,
    }
}

/// 时间单位 → 秒倍率（d / w / h / m / s / mo / y）
fn age_unit(unit: &str) -> Option<u64> {
    match unit.trim().to_ascii_lowercase().as_str() {
        "s" | "sec" | "秒" => Some(1),
        "m" | "min" | "分" | "分钟" => Some(60),
        "h" | "hour" | "小时" => Some(3600),
        "d" | "day" | "天" | "日" => Some(86400),
        "w" | "week" | "周" => Some(7 * 86400),
        "mo" | "month" | "月" => Some(30 * 86400),
        "y" | "year" | "年" => Some(365 * 86400),
        _ => None,
    }
}

fn parse_size_clause(s: &str) -> Option<(RuleOp, u64)> {
    let (op, num, unit) = parse_op_value(s)?;
    let mul = size_unit(unit)?;
    Some((op, (num * mul as f64).round().max(0.0) as u64))
}

fn parse_age_clause(s: &str) -> Option<(RuleOp, u64)> {
    let (op, num, unit) = parse_op_value(s)?;
    let mul = age_unit(unit)?;
    Some((op, (num * mul as f64).round().max(0.0) as u64))
}

const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "gif", "bmp", "webp", "svg", "ico", "tif", "tiff", "psd", "heic", "raw"];
const VIDEO_EXTS: &[&str] = &["mp4", "mkv", "avi", "mov", "wmv", "flv", "webm", "m4v", "mpg", "mpeg", "ts"];
const AUDIO_EXTS: &[&str] = &["mp3", "wav", "flac", "aac", "ogg", "m4a", "wma", "ape"];
const ARCHIVE_EXTS: &[&str] = &["zip", "rar", "7z", "tar", "gz", "bz2", "xz", "iso"];
const DOC_EXTS: &[&str] = &[
    "doc", "docx", "txt", "md", "pdf", "rtf", "xls", "xlsx", "ppt", "pptx", "csv", "wps", "et", "dps", "odt", "ods",
];
const EXE_EXTS: &[&str] = &["exe", "msi", "bat", "cmd", "com", "scr", "ps1"];
const SHORTCUT_EXTS: &[&str] = &["lnk", "url", "appref-ms"];

fn ext_in(ext: &str, set: &[&str]) -> bool {
    !ext.is_empty() && set.contains(&ext)
}

/// 扩展名是否属于某个已知类别（other 判定用）
fn ext_known(ext: &str) -> bool {
    ext_in(ext, IMAGE_EXTS)
        || ext_in(ext, VIDEO_EXTS)
        || ext_in(ext, AUDIO_EXTS)
        || ext_in(ext, ARCHIVE_EXTS)
        || ext_in(ext, DOC_EXTS)
        || ext_in(ext, EXE_EXTS)
        || ext_in(ext, SHORTCUT_EXTS)
}

#[derive(Clone, Debug, PartialEq)]
enum Clause {
    /// 普通关键词包含
    Keyword(String),
    /// `前缀*` 前缀匹配
    Prefix(String),
    /// `*.ext` 后缀（存 ".ext"）
    WildSuffix(String),
    /// `*kw*` 包含（空串匹配全部）
    WildContains(String),
    /// `type:...`
    Type(Vec<String>),
    /// `ext:...`
    Ext(Vec<String>),
    Size(RuleOp, u64),
    Modified(RuleOp, u64),
    Created(RuleOp, u64),
}

/// 取 `key:` 后面的内容（兼容全角冒号），大小写不敏感；不是「key + 冒号」前缀返回 None
fn after_prefix<'a>(s: &'a str, key: &str) -> Option<&'a str> {
    let low = s.to_ascii_lowercase();
    if !low.starts_with(key) {
        return None;
    }
    let rest = &s[key.len()..];
    rest.strip_prefix(':').or_else(|| rest.strip_prefix('：')).map(|r| r.trim())
}

fn parse_clause(rest: &str) -> Clause {
    let rest = rest.trim();
    if let Some(v) = after_prefix(rest, "type") {
        let types: Vec<String> = v
            .split(['|', ',', '，'])
            .map(|t| t.trim().to_lowercase())
            .filter(|t| !t.is_empty())
            .collect();
        return Clause::Type(types);
    }
    if let Some(v) = after_prefix(rest, "ext") {
        let exts: Vec<String> = v
            .split(['|', ',', '，'])
            .map(|t| {
                let t = t.trim().to_lowercase();
                t.trim_start_matches("*.").trim_start_matches('.').to_string()
            })
            .filter(|t| !t.is_empty())
            .collect();
        return Clause::Ext(exts);
    }
    if let Some(v) = after_prefix(rest, "size") {
        if let Some((op, th)) = parse_size_clause(v) {
            return Clause::Size(op, th);
        }
        // 解析失败（如 size:abc）按旧关键词兜底
        return Clause::Keyword(rest.to_lowercase());
    }
    if let Some(v) = after_prefix(rest, "modified") {
        if let Some((op, th)) = parse_age_clause(v) {
            return Clause::Modified(op, th);
        }
        return Clause::Keyword(rest.to_lowercase());
    }
    if let Some(v) = after_prefix(rest, "created") {
        if let Some((op, th)) = parse_age_clause(v) {
            return Clause::Created(op, th);
        }
        return Clause::Keyword(rest.to_lowercase());
    }
    // 旧语法：*.ext / *kw* / 普通包含
    let low = rest.to_lowercase();
    if let Some(after_star) = low.strip_prefix('*') {
        if let Some(k) = after_star.strip_suffix('*') {
            return Clause::WildContains(k.to_string());
        }
        return Clause::WildSuffix(after_star.to_string());
    }
    // `前缀*`：以该前缀开头（如 `!draft*`、`报告*`）
    if let Some(prefix) = low.strip_suffix('*') {
        return Clause::Prefix(prefix.to_string());
    }
    Clause::Keyword(low)
}

/// 把 pattern 拆成 (是否排除, 子句) 列表
fn parse_clauses(pattern: &str) -> Vec<(bool, Clause)> {
    // 先按逗号 / 分号切片段；`ext:a,b` 里逗号后的纯值片段（不含冒号、不是排除）并回 ext 子句
    let mut merged: Vec<String> = Vec::new();
    for raw in pattern.split([',', ';', '，', '；']) {
        let t = raw.trim();
        if t.is_empty() {
            continue;
        }
        let last_is_ext = merged
            .last()
            .map(|p: &String| {
                let body = p.trim_start_matches(['!', '-', '！']);
                let low = body.to_ascii_lowercase();
                low.starts_with("ext:") || low.starts_with("ext：")
            })
            .unwrap_or(false);
        let is_neg_or_prefixed = t.starts_with(['!', '-', '！']) || t.contains(':') || t.contains('：');
        if last_is_ext && !is_neg_or_prefixed {
            if let Some(last) = merged.last_mut() {
                last.push('|');
                last.push_str(t);
            }
            continue;
        }
        merged.push(t.to_string());
    }
    let mut out = Vec::new();
    for tok in merged {
        let tok = tok.trim();
        if tok.is_empty() {
            continue;
        }
        let (neg, body) = if let Some(rest) = tok.strip_prefix('!').or_else(|| tok.strip_prefix('-')).or_else(|| tok.strip_prefix('！')) {
            (true, rest.trim())
        } else {
            (false, tok)
        };
        if body.is_empty() {
            continue;
        }
        out.push((neg, parse_clause(body)));
    }
    out
}

/// pattern 是否包含需要读取文件元数据（类型 / 扩展名 / 大小 / 日期）的子句
fn pattern_needs_info(pattern: &str) -> bool {
    let low = pattern.to_lowercase();
    ["type:", "type：", "ext:", "ext：", "size:", "size：", "modified:", "modified：", "created:", "created："]
        .iter()
        .any(|k| low.contains(k))
}

fn clause_match(c: &Clause, info: &IconInfo, lname: &str, now: u64) -> bool {
    match c {
        Clause::Keyword(k) => !k.is_empty() && lname.contains(k.as_str()),
        Clause::Prefix(k) => !k.is_empty() && lname.starts_with(k.as_str()),
        Clause::WildSuffix(s) => !s.is_empty() && lname.ends_with(s.as_str()),
        Clause::WildContains(k) => k.is_empty() || lname.contains(k.as_str()),
        Clause::Type(types) => types.iter().any(|t| match t.as_str() {
            "folder" | "dir" | "directory" | "文件夹" => info.is_dir,
            "file" | "文件" => !info.is_dir,
            "image" | "img" | "pic" | "picture" | "图片" => ext_in(&info.ext, IMAGE_EXTS),
            "video" | "视频" => ext_in(&info.ext, VIDEO_EXTS),
            "audio" | "music" | "音乐" => ext_in(&info.ext, AUDIO_EXTS),
            "archive" | "zip" | "压缩包" => ext_in(&info.ext, ARCHIVE_EXTS),
            "doc" | "document" | "文档" => ext_in(&info.ext, DOC_EXTS),
            "exe" | "program" | "app" | "程序" => ext_in(&info.ext, EXE_EXTS),
            "shortcut" | "lnk" | "快捷方式" => ext_in(&info.ext, SHORTCUT_EXTS),
            "other" | "其他" => !info.is_dir && !ext_known(&info.ext),
            _ => false,
        }),
        Clause::Ext(exts) => !info.ext.is_empty() && exts.iter().any(|e| e == &info.ext),
        // 大小 / 日期：系统项 / 找不到文件（found=false）或目录 / 时间不可得 → 不命中
        Clause::Size(op, th) => {
            info.found && !info.is_dir && info.size.is_some_and(|s| cmp_num(s as f64, *th as f64, *op))
        }
        Clause::Modified(op, th) => {
            info.found
                && info.modified.is_some_and(|t| {
                    let age = now.saturating_sub(t);
                    cmp_num(age as f64, *th as f64, *op)
                })
        }
        Clause::Created(op, th) => {
            info.found
                && info.created.is_some_and(|t| {
                    let age = now.saturating_sub(t);
                    cmp_num(age as f64, *th as f64, *op)
                })
        }
    }
}

/// 判断单个图标是否命中规则 pattern（`info` 为解析出的元数据，`name` 为图标显示名）
pub fn rule_matches(pattern: &str, info: &IconInfo, name: &str, now: u64) -> bool {
    let clauses = parse_clauses(pattern);
    if clauses.is_empty() {
        return false;
    }
    let lname = name.to_lowercase();
    let mut has_positive = false;
    let mut positive_hit = false;
    for (neg, c) in &clauses {
        let hit = clause_match(c, info, &lname, now);
        if *neg {
            // 任一排除子句命中 → 整条规则不命中
            if hit {
                return false;
            }
        } else {
            has_positive = true;
            if hit {
                positive_hit = true;
            }
        }
    }
    // 只有排除子句（例如 `!*.tmp`）：未被排除的都命中
    if !has_positive {
        return true;
    }
    positive_hit
}

/// 规则求值上下文：携带当前时间，并按需懒加载桌面文件元数据抓取器（避免每条规则都扫描目录）
pub struct RuleCtx {
    pub now: u64,
    fetcher: Option<SystemMetaFetcher>,
}

impl RuleCtx {
    pub fn new() -> Self {
        Self { now: now_secs(), fetcher: None }
    }

    #[cfg(test)]
    pub fn with_now(now: u64) -> Self {
        Self { now, fetcher: None }
    }

    fn probe(&mut self, name: &str) -> IconInfo {
        let f = self.fetcher.get_or_insert_with(SystemMetaFetcher::new);
        f.fetch(name)
    }
}

impl Default for RuleCtx {
    fn default() -> Self {
        Self::new()
    }
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// 在给定规则表 / 围栏表里按顺序找命中规则的围栏下标
pub fn rule_target_in(rules: &[Rule], fences: &[FenceConfig], name: &str, ctx: &mut RuleCtx) -> Option<usize> {
    for r in rules {
        let info = if pattern_needs_info(&r.pattern) {
            ctx.probe(name)
        } else {
            IconInfo::from_name(name)
        };
        if rule_matches(&r.pattern, &info, name, ctx.now)
            && let Some(idx) = fences.iter().position(|f| f.id == r.fence_id) {
                return Some(idx);
            }
    }
    None
}

impl App {
    /// 按规则表找图标应该归属的围栏下标；批量判定时复用同一个 `RuleCtx`（桌面元数据只扫描一次）
    pub fn rule_target_ctx(&self, name: &str, ctx: &mut RuleCtx) -> Option<usize> {
        rule_target_in(&self.cfg.rules, &self.cfg.fences, name, ctx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Rule;

    fn info(found: bool, is_dir: bool, size: Option<u64>, ext: &str) -> IconInfo {
        IconInfo { found, is_dir, size, modified: None, created: None, ext: ext.to_string() }
    }

    const NOW: u64 = 1_700_000_000;

    #[test]
    fn legacy_syntax_keywords_wildcards_and_multiple_clauses() {
        let n = |name: &str| rule_matches("*.txt, *.doc; 报告", &IconInfo::from_name(name), name, NOW);
        assert!(n("a.txt"));
        assert!(n("b.DOC"));
        assert!(n("年度报告.pdf"));
        assert!(!n("photo.png"));
        // *关键词* 包含
        assert!(rule_matches("*设置*", &IconInfo::from_name("系统设置面板"), "系统设置面板", NOW));
        // 空 pattern / 空子句不命中
        assert!(!rule_matches("", &IconInfo::from_name("a"), "a", NOW));
        assert!(!rule_matches(" , ; ", &IconInfo::from_name("a"), "a", NOW));
    }

    #[test]
    fn exclusion_clauses_reject_matches() {
        // 纯排除：未排除的图标都命中
        assert!(!rule_matches("!*.tmp", &IconInfo::from_name("a.tmp"), "a.tmp", NOW));
        assert!(rule_matches("!*.tmp", &IconInfo::from_name("a.txt"), "a.txt", NOW));
        // 正子句 + 排除
        assert!(rule_matches("*.txt, !secret*", &IconInfo::from_name("note.txt"), "note.txt", NOW));
        assert!(!rule_matches("*.txt, !secret*", &IconInfo::from_name("secret.txt"), "secret.txt", NOW));
        // `-` 前缀等价排除
        assert!(!rule_matches("type:doc, -临时", &info(true, false, Some(1), "docx"), "临时备忘", NOW));
        // 排除子句自己也支持扩展语法
        assert!(!rule_matches("!type:video", &info(true, false, Some(1), "mp4"), "movie.mp4", NOW));
        assert!(rule_matches("!type:video", &info(true, false, Some(1), "png"), "pic.png", NOW));
    }

    #[test]
    fn type_and_ext_clauses_with_multiple_values() {
        let img = info(true, false, Some(10), "png");
        let vid = info(true, false, Some(10), "mp4");
        let folder = info(true, true, Some(0), "");
        let lnk = info(true, false, Some(10), "lnk");
        assert!(rule_matches("type:image", &img, "a.png", NOW));
        assert!(!rule_matches("type:image", &vid, "a.mp4", NOW));
        assert!(rule_matches("type:image|video", &vid, "a.mp4", NOW));
        assert!(rule_matches("type:folder", &folder, "资料", NOW));
        assert!(rule_matches("type:shortcut", &lnk, "Chrome", NOW));
        assert!(rule_matches("type:exe", &info(true, false, Some(1), "exe"), "setup.exe", NOW));
        assert!(rule_matches("type:archive", &info(true, false, Some(1), "zip"), "p.zip", NOW));
        assert!(rule_matches("type:audio", &info(true, false, Some(1), "mp3"), "s.mp3", NOW));
        assert!(rule_matches("type:other", &info(true, false, Some(1), "xyz"), "data.xyz", NOW));
        assert!(rule_matches("type:file", &img, "a.png", NOW));
        assert!(!rule_matches("type:file", &folder, "dir", NOW));
        // ext:a,b 逗号列表，等价 *.a / *.b；隐藏扩展名的显示名用真实扩展名判定
        assert!(rule_matches("ext:jpg,png", &img, "截图", NOW));
        assert!(!rule_matches("ext:jpg,png", &vid, "clip", NOW));
        assert!(rule_matches("ext:jpg|png, type:image", &img, "截图", NOW));
        assert!(rule_matches("ext:.docx", &info(true, false, Some(1), "docx"), "年度报告", NOW));
    }

    #[test]
    fn size_clauses_and_missing_metadata() {
        let big = info(true, false, Some(20 * 1024 * 1024), "iso");
        let small = info(true, false, Some(50 * 1024), "txt");
        let dir = info(true, true, Some(0), "");
        let sys = info(false, false, None, "");
        assert!(rule_matches("size:>10MB", &big, "big.iso", NOW));
        assert!(!rule_matches("size:>10MB", &small, "small.txt", NOW));
        assert!(rule_matches("size:<100KB", &small, "small.txt", NOW));
        assert!(!rule_matches("size:<100KB", &big, "big.iso", NOW));
        assert!(rule_matches("size:>=1024", &big, "big.iso", NOW));
        // 目录不参与大小判定；系统项取不到元数据也不命中
        assert!(!rule_matches("size:>1B", &dir, "folder", NOW));
        assert!(!rule_matches("size:>1B", &sys, "此电脑", NOW));
        // 未知单位退回关键词包含
        assert!(!rule_matches("size:>10XB", &big, "big.iso", NOW));
    }

    #[test]
    fn date_clauses_use_relative_age_and_require_metadata() {
        let day = 86400u64;
        let recent = IconInfo { found: true, modified: Some(NOW - 3 * day), created: Some(NOW - 2 * day), ..info(true, false, Some(1), "txt") };
        let old = IconInfo { found: true, modified: Some(NOW - 40 * day), created: Some(NOW - 90 * day), ..info(true, false, Some(1), "txt") };
        let sys = info(false, false, None, "");
        assert!(rule_matches("modified:<7d", &recent, "r.txt", NOW));
        assert!(!rule_matches("modified:<7d", &old, "o.txt", NOW));
        assert!(rule_matches("modified:>30d", &old, "o.txt", NOW));
        assert!(!rule_matches("modified:>30d", &recent, "r.txt", NOW));
        assert!(rule_matches("created:<7d", &recent, "r.txt", NOW));
        assert!(rule_matches("created:>2mo", &old, "o.txt", NOW));
        assert!(!rule_matches("modified:<7d", &sys, "此电脑", NOW));
        assert!(!rule_matches("created:>1d", &sys, "此电脑", NOW));
        // 组合：近 7 天改过的图片
        assert!(rule_matches("type:image, modified:<7d", &recent, "r.png", NOW));
        assert!(!rule_matches("type:image, modified:<7d", &old, "o.png", NOW));
    }

    #[test]
    fn unknown_clause_prefix_falls_back_to_keyword_and_target_priority() {
        let name = "note foo:bar.txt";
        assert!(rule_matches("foo:bar", &IconInfo::from_name(name), name, NOW));
        assert!(!rule_matches("foo:baz", &IconInfo::from_name(name), name, NOW));

        let fences = vec![
            FenceConfig { id: 1, title: "imgs".into(), ..Default::default() },
            FenceConfig { id: 2, title: "docs".into(), ..Default::default() },
        ];
        // 只用关键词 / 排除规则：不触发磁盘元数据读取（SystemMetaFetcher 仅在有结构化子句时懒加载）
        let rules = vec![
            Rule { fence_id: 99, pattern: "*.txt".into() }, // 围栏已不存在 → 跳过，继续看后面的规则
            Rule { fence_id: 2, pattern: "*.pdf, !draft*".into() },
            Rule { fence_id: 1, pattern: "*.pdf".into() },
        ];
        let mut ctx = RuleCtx::with_now(NOW);
        // 99 号围栏无效被跳过；先命中的是 fence 2（fences 下标 1）
        assert_eq!(rule_target_in(&rules, &fences, "doc.pdf", &mut ctx), Some(1));
        // fence 2 的规则被 !draft* 排除 → 落到 fence 1（下标 0）
        assert_eq!(rule_target_in(&rules, &fences, "draft.pdf", &mut ctx), Some(0));
        assert_eq!(rule_target_in(&rules, &fences, "photo.png", &mut ctx), None);
    }

    #[test]
    fn equality_boundaries_and_full_width_separators() {
        let day = 86400u64;
        let mb = 1024u64 * 1024;
        let exact = IconInfo {
            found: true,
            is_dir: false,
            size: Some(mb),
            modified: Some(NOW - day),
            created: Some(NOW - 2 * day),
            ext: "txt".into(),
        };
        // 数值比较边界：== 精确（±0.5 容差），>= / <= 含等号，> / < 不含
        assert!(rule_matches("size:==1MB", &exact, "a.txt", NOW));
        assert!(rule_matches("size:=1024KB", &exact, "a.txt", NOW));
        assert!(!rule_matches("size:==1MB", &info(true, false, Some(mb + 1), "txt"), "a.txt", NOW));
        assert!(rule_matches("size:>=1MB", &exact, "a.txt", NOW));
        assert!(rule_matches("size:<=1MB", &exact, "a.txt", NOW));
        assert!(!rule_matches("size:>1MB", &exact, "a.txt", NOW));
        assert!(!rule_matches("size:<1MB", &exact, "a.txt", NOW));
        // 小数与单位（1.5MB = 1572864B）
        let one_half = info(true, false, Some(1_572_864), "bin");
        assert!(rule_matches("size:>=1.5MB", &one_half, "a.bin", NOW));
        assert!(rule_matches("size:<=1.5MB", &one_half, "a.bin", NOW));
        assert!(rule_matches("size:>1.4MB", &one_half, "a.bin", NOW));
        // 年龄边界：恰好 1 天
        assert!(rule_matches("modified:>=1d", &exact, "a.txt", NOW));
        assert!(rule_matches("modified:<=1d", &exact, "a.txt", NOW));
        assert!(!rule_matches("modified:>1d", &exact, "a.txt", NOW));
        assert!(!rule_matches("modified:<1d", &exact, "a.txt", NOW));
        assert!(rule_matches("created:>=2d", &exact, "a.txt", NOW));
        // 全角分隔符 / 大小写 / 多值 ext 子句
        assert!(rule_matches("TYPE:IMAGE；EXT:txt，md", &exact, "a.txt", NOW));
        assert!(rule_matches("type:image|video，ext:txt", &exact, "a.txt", NOW));
        assert!(!rule_matches("type:image|video，ext:pdf", &exact, "a.txt", NOW));
        // 多个排除子句：任一命中即不命中；纯排除时未命中任何排除才命中
        assert!(!rule_matches("!*.tmp; !*.txt", &exact, "a.txt", NOW));
        assert!(rule_matches("!*.tmp; !*.log", &exact, "a.txt", NOW));
        assert!(rule_matches("type:doc, !*.tmp, !*.log", &exact, "a.txt", NOW));
        // 隐藏扩展名的显示名仍按元数据真实扩展名判定 ext
        assert!(rule_matches("ext:txt", &exact, "年度报告", NOW));
        assert!(rule_matches("type:doc", &exact, "年度报告", NOW));
        // 未来时间 / 时钟回拨：saturating_sub 得 0，不应误判成超大年龄
        let future = IconInfo { modified: Some(NOW + 10 * day), created: Some(NOW + 10 * day), ..exact.clone() };
        assert!(!rule_matches("modified:>30d", &future, "a.txt", NOW));
        assert!(rule_matches("modified:<1s", &future, "a.txt", NOW));
    }
}
