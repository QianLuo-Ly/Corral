use super::*;
use std::collections::HashSet;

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
