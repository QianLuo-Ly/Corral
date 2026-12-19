//! 布局管理（保存 / 应用 / 应用前备份 / 导入导出）的纯数据操作，可单测。
//!
//! 布局快照 = 全部围栏的完整配置（几何 / 标题 / 颜色 / 不透明度 / 图标归属 / 排序 / 页等），
//! 应用布局替换 `cfg.fences` 后走 `Config::sanitize` 做一遍安全整理（ID 去重、范围钳制、
//! 图标归属去重、失效规则清理）。窗口级的销毁 / 重建由平台层负责（见 settings/actions.rs）。

use super::*;
use crate::config::LayoutProfile;

/// 应用布局前自动保存的备份名（全局最多保留 1 条）
pub const BACKUP_NAME: &str = "应用前备份";
/// 布局数量上限（与 `Config::sanitize` 的截断上限一致）
pub const MAX_LAYOUTS: usize = 32;

/// 自动命名：取第一个未被占用的「布局 N」
pub fn next_layout_name(cfg: &Config) -> String {
    let mut n = 1u32;
    loop {
        let name = format!("布局 {n}");
        if !cfg.layouts.iter().any(|l| l.name == name) {
            return name;
        }
        n += 1;
    }
}

/// 把当前全部围栏做成一份布局快照
pub fn snapshot_fences(cfg: &Config, name: String, saved_at: u64) -> LayoutProfile {
    LayoutProfile { name, saved_at, fences: cfg.fences.clone() }
}

/// 超出上限时挤掉一条：优先挤掉最旧的非备份项，只剩备份时挤掉第一条
fn make_room(cfg: &mut Config) {
    while cfg.layouts.len() >= MAX_LAYOUTS {
        if let Some(pos) = cfg.layouts.iter().position(|l| l.name != BACKUP_NAME) {
            cfg.layouts.remove(pos);
        } else {
            cfg.layouts.remove(0);
        }
    }
}

/// 保存当前布局：自动命名「布局 N」追加到末尾，返回新布局在 `cfg.layouts` 中的下标
pub fn save_current_layout(cfg: &mut Config, now: u64) -> usize {
    let name = next_layout_name(cfg);
    let profile = snapshot_fences(cfg, name, now);
    make_room(cfg);
    cfg.layouts.push(profile);
    cfg.layouts.len() - 1
}

/// 应用布局前自动备份当前围栏：替换旧的「应用前备份」（上限 1 条），保证备份始终最新
pub fn backup_before_apply(cfg: &mut Config, now: u64) {
    let profile = snapshot_fences(cfg, BACKUP_NAME.to_string(), now);
    cfg.layouts.retain(|l| l.name != BACKUP_NAME);
    make_room(cfg);
    cfg.layouts.push(profile);
}

/// 把布局快照写进配置：替换 `fences` 并 sanitize（不负责平台窗口）
pub fn apply_layout_data(cfg: &mut Config, profile: &LayoutProfile) {
    cfg.fences = profile.fences.clone();
    cfg.sanitize();
}

/// 删除一条布局（越界忽略）；返回是否删除
pub fn delete_layout(cfg: &mut Config, idx: usize) -> bool {
    if idx < cfg.layouts.len() {
        cfg.layouts.remove(idx);
        true
    } else {
        false
    }
}

/// 解析导入文件：接受布局数组 `[...]` 或配置对象 `{"layouts": [...]}`
pub fn parse_imported_layouts(text: &str) -> Result<Vec<LayoutProfile>, String> {
    let v: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("不是有效的 JSON：{e}"))?;
    let arr = match &v {
        serde_json::Value::Array(_) => &v,
        serde_json::Value::Object(o) => o.get("layouts").ok_or_else(|| "文件里没有 layouts 字段".to_string())?,
        _ => return Err("文件格式不支持（需要布局数组或含有 layouts 的对象）".to_string()),
    };
    let mut list: Vec<LayoutProfile> = serde_json::from_value(arr.clone()).map_err(|e| format!("布局格式不正确：{e}"))?;
    for l in &mut list {
        if l.name.trim().is_empty() {
            l.name = "导入的布局".to_string();
        }
        l.name = l.name.trim().chars().take(64).collect();
    }
    Ok(list)
}

/// 合并导入的布局：同名布局覆盖内容，不同名追加；超上限挤掉最旧的。返回实际导入条数。
pub fn merge_imported_layouts(cfg: &mut Config, incoming: Vec<LayoutProfile>) -> usize {
    let mut n = 0usize;
    for l in incoming {
        if l.name == BACKUP_NAME {
            // 备份名保留给自动备份，不覆盖
            continue;
        }
        if let Some(old) = cfg.layouts.iter_mut().find(|x| x.name == l.name) {
            *old = l;
        } else {
            make_room(cfg);
            cfg.layouts.push(l);
        }
        n += 1;
    }
    cfg.layouts.truncate(MAX_LAYOUTS);
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Rule, SortMode, TitlebarPos};

    fn sample_cfg() -> Config {
        let mut f = FenceConfig {
            id: 7,
            title: "工作".into(),
            x: 120,
            y: 140,
            w: 380,
            h: 300,
            spacing_scale: 1.1,
            title_pos: TitlebarPos::Bottom,
            sort_mode: SortMode::Name,
            locked: true,
            icons: vec!["a.txt".into(), "b.txt".into()],
            ..Default::default()
        };
        f.custom_color = Some([1, 2, 3]);
        Config {
            fences: vec![f],
            rules: vec![Rule { fence_id: 7, pattern: "*.txt".into() }],
            ..Default::default()
        }
    }

    #[test]
    fn save_snapshot_restores_geometry_style_icons_and_sort() {
        let mut cfg = sample_cfg();
        let idx = save_current_layout(&mut cfg, 1234);
        assert_eq!(cfg.layouts[idx].name, "布局 1");
        assert_eq!(cfg.layouts[idx].saved_at, 1234);
        assert_eq!(cfg.layouts[idx].fences.len(), 1);
        let saved = cfg.layouts[idx].clone();

        // 改乱当前围栏并删光（布局快照只存围栏，不含规则表）
        cfg.fences[0].x = 900;
        cfg.fences[0].title = "改过".into();
        cfg.fences[0].icons.clear();
        cfg.fences.clear();

        apply_layout_data(&mut cfg, &saved);
        assert_eq!(cfg.fences.len(), 1);
        let f = &cfg.fences[0];
        assert_eq!(f.id, 7);
        assert_eq!(f.title, "工作");
        assert_eq!((f.x, f.y, f.w, f.h), (120, 140, 380, 300));
        assert_eq!(f.icons, vec!["a.txt", "b.txt"]);
        assert_eq!(f.sort_mode, SortMode::Name);
        assert_eq!(f.title_pos, TitlebarPos::Bottom);
        assert!(f.locked);
        assert!((f.spacing_scale - 1.1).abs() < 1e-6);
        assert_eq!(f.custom_color, Some([1, 2, 3]));
        // 规则里引用了已不存在的围栏 id 会被 sanitize 清掉（id=7 仍在 → 保留）
        assert_eq!(cfg.rules.len(), 1);
    }

    #[test]
    fn apply_layout_dedups_ids_and_drops_rules_for_missing_fences() {
        let mut cfg = sample_cfg();
        cfg.rules.push(Rule { fence_id: 99, pattern: "*.tmp".into() });
        let idx = save_current_layout(&mut cfg, 1);
        let saved = cfg.layouts[idx].clone();
        // 快照里有重复 id：应用后 sanitize 必须保证 id 唯一
        let mut bad = saved.clone();
        let mut dup = bad.fences[0].clone();
        dup.title = "重复".into();
        bad.fences.push(dup);
        apply_layout_data(&mut cfg, &bad);
        assert_eq!(cfg.fences.len(), 2);
        assert_ne!(cfg.fences[0].id, cfg.fences[1].id);
        // fence_id=99 的规则在替换后已无对应围栏 → 被清掉
        assert!(cfg.rules.iter().all(|r| r.fence_id != 99));
    }

    #[test]
    fn backup_before_apply_keeps_single_latest_backup() {
        let mut cfg = sample_cfg();
        save_current_layout(&mut cfg, 10);
        let idx = save_current_layout(&mut cfg, 11);
        let profile = cfg.layouts[idx].clone();

        cfg.fences[0].x = 555;
        backup_before_apply(&mut cfg, 20);
        backup_before_apply(&mut cfg, 21); // 再备份一次：替换旧的，仍只有一条
        let backups: Vec<&LayoutProfile> = cfg.layouts.iter().filter(|l| l.name == BACKUP_NAME).collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(backups[0].saved_at, 21);
        assert_eq!(backups[0].fences[0].x, 555);

        apply_layout_data(&mut cfg, &profile);
        assert_eq!(cfg.fences[0].x, 120);
        // 原有布局仍在
        assert!(cfg.layouts.iter().any(|l| l.name == "布局 1"));
    }

    #[test]
    fn next_name_skips_used_numbers_and_import_merges() {
        let mut cfg = Config::default();
        assert_eq!(next_layout_name(&cfg), "布局 1");
        save_current_layout(&mut cfg, 1); // 布局 1
        assert_eq!(next_layout_name(&cfg), "布局 2");
        // 删除后重新使用空缺的名字
        cfg.layouts.clear();
        cfg.layouts.push(LayoutProfile { name: "布局 2".into(), saved_at: 5, fences: Vec::new() });
        assert_eq!(next_layout_name(&cfg), "布局 1");

        let text = r#"[{"name":"我的布局","saved_at":7,"fences":[{"id":3,"title":"t"}]}]"#;
        let parsed = parse_imported_layouts(text).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].fences[0].id, 3);
        let n = merge_imported_layouts(&mut cfg, parsed.clone());
        assert_eq!(n, 1);
        assert!(cfg.layouts.iter().any(|l| l.name == "我的布局"));
        // 同名导入覆盖而不是追加
        let before = cfg.layouts.len();
        merge_imported_layouts(&mut cfg, parsed);
        assert_eq!(cfg.layouts.len(), before);

        // 配置对象形式也接受
        let wrapped = r#"{"layouts":[{"name":"X","saved_at":1,"fences":[]}]}"#;
        assert_eq!(parse_imported_layouts(wrapped).unwrap().len(), 1);
        assert!(parse_imported_layouts("not json").is_err());
    }

    #[test]
    fn delete_layout_out_of_range_is_noop() {
        let mut cfg = sample_cfg();
        assert!(!delete_layout(&mut cfg, 0));
        save_current_layout(&mut cfg, 1);
        assert!(delete_layout(&mut cfg, 0));
        assert!(cfg.layouts.is_empty());
        assert!(!delete_layout(&mut cfg, 0));
    }
}
