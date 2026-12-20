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
    // 导入文件的条数上限：合并时本就只保留 32 条，先截断避免巨大数组占内存 / 卡界面
    if list.len() > 64 {
        list.truncate(64);
    }
    for l in &mut list {
        if l.name.trim().is_empty() {
            l.name = "导入的布局".to_string();
        }
        l.name = l.name.trim().chars().take(64).collect();
    }
    Ok(list)
}

/// 用 `Config::sanitize` 的同一套规则整理单条布局里的围栏快照
/// （几何钳制、id 去重、页 / Tab 组一致性、每仓至多 256 个围栏等），
/// 防止导入文件或手改配置里的异常布局在应用前一直原样躺在 config.json 里。
fn sanitize_layout(l: &mut LayoutProfile) {
    if !l.fences.is_empty() {
        l.fences = Config::sanitize_layout_fences(std::mem::take(&mut l.fences));
    }
}

/// 合并导入的布局：同名布局覆盖内容，不同名追加；超上限挤掉最旧的。返回实际导入条数。
pub fn merge_imported_layouts(cfg: &mut Config, incoming: Vec<LayoutProfile>) -> usize {
    let mut n = 0usize;
    for mut l in incoming {
        if l.name == BACKUP_NAME {
            // 备份名保留给自动备份，不覆盖
            continue;
        }
        sanitize_layout(&mut l);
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
    fn applying_layout_with_larger_ids_resyncs_next_id() {
        // 重启后 next_id 从当前围栏推出（空桌面 = 1）；应用带回 id=7 的布局后
        // 新建围栏必须接着 8 往后排，不能生成与已有围栏重复的 id
        let mut app = crate::app::test_util::app_with_env(Vec::new(), false);
        app.cfg.fences.clear();
        let layout = LayoutProfile {
            name: "带高 id 的布局".into(),
            saved_at: 1,
            fences: vec![FenceConfig { id: 7, title: "高id".into(), ..Default::default() }],
        };
        app.cfg.layouts.push(layout.clone());
        app.next_id = 1;
        assert_eq!(app.next_id, 1);
        apply_layout_data(&mut app.cfg, &layout);
        app.resync_next_id();
        let new_id = app.add_fence();
        assert_eq!(new_id, 8);
        assert!(app.cfg.fences.iter().filter(|f| f.id == new_id).count() == 1);
        // 不重复应用时 id 继续递增
        let again = app.add_fence();
        assert_eq!(again, 9);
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

    #[test]
    fn imported_layout_names_are_normalized_and_bad_shapes_rejected() {
        // 空名回退「导入的布局」，超长名截到 64 字，首尾空白去掉
        let long = format!("  {}  ", "长".repeat(80));
        let text = format!(
            r#"[{{"name":"   ","saved_at":1,"fences":[]}},{{"name":{},"saved_at":2,"fences":[]}}]"#,
            serde_json::to_string(&long).unwrap()
        );
        let list = parse_imported_layouts(&text).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name, "导入的布局");
        assert_eq!(list[1].name.chars().count(), 64);
        assert!(list[1].name.starts_with('长'));
        // 结构错误给出明确错误而不是 panic
        assert!(parse_imported_layouts("123").is_err());
        assert!(parse_imported_layouts("{}").is_err());
        assert!(parse_imported_layouts(r#"{"layouts":{}}"#).is_err());
        // 缺 name 字段按宽松解析补默认名（旧版导出兼容）
        let loose = parse_imported_layouts(r#"[{"saved_at":1,"fences":[]}]"#).unwrap();
        assert_eq!(loose.len(), 1);
        assert_eq!(loose[0].name, "导入的布局");
        assert!(parse_imported_layouts(r#"[{"name":123}]"#).is_err(), "字段类型错误应报错");
    }

    #[test]
    fn merge_imported_layouts_skips_backup_overwrites_and_caps_at_max() {
        let mut cfg = Config::default();
        save_current_layout(&mut cfg, 1);
        cfg.layouts[0].name = "同名".into();
        backup_before_apply(&mut cfg, 2);
        assert_eq!(cfg.layouts.iter().filter(|l| l.name == BACKUP_NAME).count(), 1);
        // 导入一条同名 + 一条试图冒充备份名的（必须被跳过）
        let incoming = vec![
            LayoutProfile { name: "同名".into(), saved_at: 99, fences: vec![FenceConfig { id: 5, ..Default::default() }] },
            LayoutProfile { name: BACKUP_NAME.into(), saved_at: 100, fences: vec![] },
        ];
        let n = merge_imported_layouts(&mut cfg, incoming);
        assert_eq!(n, 1, "备份名保留给自动备份，不计入导入");
        let same = cfg.layouts.iter().find(|l| l.name == "同名").unwrap();
        assert_eq!(same.saved_at, 99);
        assert_eq!(same.fences.len(), 1);
        assert_eq!(cfg.layouts.iter().filter(|l| l.name == BACKUP_NAME).count(), 1);
        assert_eq!(
            cfg.layouts.iter().find(|l| l.name == BACKUP_NAME).unwrap().saved_at,
            2,
            "导入不能覆盖自动备份"
        );

        // 一次导入超过上限（32）条：最新 31 条 + 自动备份仍保留，总条数不超过上限
        let mut cfg = Config::default();
        backup_before_apply(&mut cfg, 7);
        let many: Vec<LayoutProfile> = (0..40)
            .map(|i| LayoutProfile { name: format!("布局 {i}"), saved_at: i, fences: vec![] })
            .collect();
        let n = merge_imported_layouts(&mut cfg, many);
        assert_eq!(n, 40);
        assert_eq!(cfg.layouts.len(), MAX_LAYOUTS);
        assert!(cfg.layouts.iter().any(|l| l.name == BACKUP_NAME), "自动备份不能被挤掉");
        assert!(cfg.layouts.iter().any(|l| l.name == "布局 39"), "最新导入项应保留");
        assert!(!cfg.layouts.iter().any(|l| l.name == BACKUP_NAME && l.saved_at != 7));
    }

    #[test]
    fn backup_eviction_prefers_oldest_non_backup_entries() {
        // 测 make_room 与 sanitize 上限一致：连续保存 40 次仍保留最近 32 条（按保存时间淘汰最旧）
        let mut cfg = Config::default();
        for i in 0..40 {
            save_current_layout(&mut cfg, i);
        }
        assert_eq!(cfg.layouts.len(), MAX_LAYOUTS);
        let times: Vec<u64> = cfg.layouts.iter().map(|l| l.saved_at).collect();
        assert_eq!(times, (8..40).collect::<Vec<u64>>(), "应淘汰最旧 8 条，保留最近 32 条");
        // 自动命名复用已空出的最小编号：删除的编号会被重新使用，但不会与现存布局重名
        let names: Vec<&str> = cfg.layouts.iter().map(|l| l.name.as_str()).collect();
        let mut uniq = names.clone();
        uniq.sort();
        uniq.dedup();
        assert_eq!(uniq.len(), names.len(), "布局名称必须唯一: {names:?}");
    }

    #[test]
    fn merged_layout_fences_are_sanitized_like_live_config() {
        // 恶意 / 损坏的导入布局：越界几何、重复 id、重复归属图标都应在合并时被整理
        let mut bad = FenceConfig {
            id: 0,
            title: "坏".repeat(300),
            x: 99_999,
            y: -99_999,
            w: 9_999_999,
            h: 0,
            opacity: f32::NAN,
            color: 9999,
            icons: vec!["a".into(), "a".into(), "".into()],
            spacing_scale: 99.0,
            ..Default::default()
        };
        let mut dup = bad.clone();
        dup.id = 0;
        dup.icons = vec!["b".into()];
        bad.id = 0;
        let mut cfg = Config::default();
        let incoming = vec![LayoutProfile { name: "恶意布局".into(), saved_at: 1, fences: vec![bad, dup] }];
        assert_eq!(merge_imported_layouts(&mut cfg, incoming), 1);
        let fences = &cfg.layouts[0].fences;
        assert_eq!(fences.len(), 2);
        assert!(fences.iter().all(|f| f.id >= 1) && fences[0].id != fences[1].id, "重复 id 应被去重");
        for f in fences {
            assert!(f.w >= crate::config::MIN_W && f.w <= 4096, "w 未钳制: {}", f.w);
            assert!(f.h >= crate::config::MIN_H && f.h <= 4096, "h 未钳制: {}", f.h);
            assert!((-4096..=32768).contains(&f.x) && (-4096..=32768).contains(&f.y));
            assert!(f.opacity.is_finite() && (0.25..=1.0).contains(&f.opacity));
            assert!(f.color < crate::config::PALETTE.len());
            assert!(f.title.chars().count() <= 256);
            assert!((0.6..=1.8).contains(&f.spacing_scale));
        }
        // 同一图标只留在先出现的围栏里
        assert_eq!(fences[0].icons, vec!["a".to_string()]);
        assert_eq!(fences[1].icons, vec!["b".to_string()]);
        // 超长布局列表在解析阶段就被截断，不会把巨大数组带进内存
        let many = serde_json::to_string(
            &(0..200)
                .map(|i| LayoutProfile { name: format!("L{i}"), saved_at: i, fences: vec![] })
                .collect::<Vec<_>>(),
        )
        .unwrap();
        assert_eq!(parse_imported_layouts(&many).unwrap().len(), 64);
    }
}
