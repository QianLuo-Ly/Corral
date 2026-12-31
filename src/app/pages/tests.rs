use super::*;

fn fence(id: u32, x: i32, y: i32, w: i32, h: i32, icons: &[&str], page: u32) -> FenceConfig {
    FenceConfig {
        id,
        title: format!("f{id}"),
        x,
        y,
        w,
        h,
        icons: icons.iter().map(|s| s.to_string()).collect(),
        page,
        ..Default::default()
    }
}

fn app_with(fences: Vec<FenceConfig>) -> App {
    crate::app::test_util::app_with_env(fences, false)
}

#[test]
fn page_visible_only_matches_active_page() {
    assert!(page_visible(0, 0));
    assert!(page_visible(3, 3));
    assert!(!page_visible(0, 3));
    assert!(!page_visible(3, 0));
    let mut app = app_with(vec![
        fence(1, 100, 100, 300, 300, &["a"], 0),
        fence(2, 500, 100, 300, 300, &["b"], 3),
    ]);
    app.cfg.pages.push(PageConfig { id: 3, name: "桌面 2".into() });
    app.cfg.active_page = 0;
    let f1 = app.fence(1).unwrap().clone();
    let f2 = app.fence(2).unwrap().clone();
    assert!(!app.fence_page_hidden(&f1));
    assert!(app.fence_page_hidden(&f2));
    app.cfg.active_page = 3;
    assert!(app.fence_page_hidden(&f1));
    assert!(!app.fence_page_hidden(&f2));
}

#[test]
fn page_exists_default_and_custom() {
    let mut app = app_with(vec![]);
    assert!(app.page_exists(0));
    assert!(!app.page_exists(1));
    let id = app.add_page();
    assert_eq!(id, 1);
    assert!(app.page_exists(1));
    assert!(!app.page_exists(2));
    assert_eq!(app.page_list().len(), 2);
    assert_eq!(app.page_name(0), "默认页面");
    assert_eq!(app.page_name(id), "桌面 2");
}

#[test]
fn add_page_ids_never_collide_and_names_increment() {
    let mut app = app_with(vec![]);
    let mut ids = Vec::new();
    for _ in 0..5 {
        let id = app.add_page();
        assert_ne!(id, 0);
        assert!(!ids.contains(&id), "新页 id 不能与已有页冲突");
        ids.push(id);
    }
    // 中间删一页后再新建也不能复用已存在页的 id
    let removed = ids.remove(2);
    assert!(app.delete_page(removed));
    let again = app.add_page();
    assert!(!ids.contains(&again));
    assert_ne!(again, removed);
    // 名称不重复
    let names: Vec<String> = app.page_list().into_iter().map(|(_, n)| n).collect();
    let mut uniq = names.clone();
    uniq.sort();
    uniq.dedup();
    assert_eq!(uniq.len(), names.len());
    assert!(names.iter().any(|n| n == "桌面 2"));
}

#[test]
fn rename_page_custom_and_default() {
    let mut app = app_with(vec![]);
    let id = app.add_page();
    assert!(app.rename_page(id, "  工作  "));
    assert_eq!(app.page_name(id), "工作");
    assert!(!app.rename_page(id, "   "));
    assert!(!app.rename_page(999, "x"));
    assert!(app.rename_page(0, "主桌面"));
    assert_eq!(app.page_name(0), "主桌面");
    assert!(!app.rename_page(0, "主桌面"));
}

#[test]
fn delete_page_migrates_fences_and_resets_active() {
    let mut app = app_with(vec![
        fence(1, 100, 100, 300, 300, &["a"], 0),
        fence(2, 500, 100, 300, 300, &["b"], 0),
    ]);
    let id = app.add_page();
    assert!(app.assign_fence_page(2, id));
    assert!(app.set_active_page(id));
    assert_eq!(app.cfg.active_page, id);
    // 默认页不可删
    assert!(!app.delete_page(0));
    assert!(app.page_exists(0));
    // 不存在的页不可删
    assert!(!app.delete_page(999));
    // 删除当前页：围栏迁回默认页，active_page 归 0
    assert!(app.delete_page(id));
    assert!(!app.page_exists(id));
    assert_eq!(app.cfg.active_page, 0);
    assert_eq!(app.fence(2).unwrap().page, 0);
    assert_eq!(app.fence(1).unwrap().page, 0);
    assert!(!app.delete_page(id));
}

#[test]
fn assign_fence_page_validates_target() {
    let mut app = app_with(vec![fence(1, 100, 100, 300, 300, &["a"], 0)]);
    let id = app.add_page();
    assert!(!app.assign_fence_page(1, 777));
    assert!(!app.assign_fence_page(42, id));
    assert!(!app.assign_fence_page(1, 0)); // 已在该页，无变化
    assert!(app.assign_fence_page(1, id));
    assert_eq!(app.fence(1).unwrap().page, id);
    assert!(app.assign_fence_page(1, 0));
    assert_eq!(app.fence(1).unwrap().page, 0);
}

#[test]
fn page_hidden_fence_returns_whole_hidden_rect_while_active_page_is_normal() {
    let mut app = app_with(vec![
        fence(1, 100, 100, 300, 300, &["a", "b"], 0),
        fence(2, 500, 100, 300, 300, &["c"], 2),
    ]);
    app.cfg.pages.push(PageConfig { id: 2, name: "桌面 2".into() });
    app.cfg.active_page = 0;
    // 当前页、完全展开、无溢出：无隐藏矩形
    let f1 = app.fence(1).unwrap().clone();
    assert!(app.icon_hidden_rects(&f1).is_empty());
    // 非当前页：整块隐藏矩形覆盖整个围栏（图标格 + 标签都在其中）
    let f2 = app.fence(2).unwrap().clone();
    let rects = app.icon_hidden_rects(&f2);
    assert_eq!(rects.len(), 1);
    let (hx, hy, hw, hh) = rects[0];
    assert!(hx <= f2.x && hy <= f2.y);
    assert!(hx + hw >= f2.x + f2.w);
    assert!(hy + hh >= f2.y + f2.h);
    // 切到第 2 页后反转：f2 正常、f1 整块隐藏
    app.cfg.active_page = 2;
    assert!(app.icon_hidden_rects(&app.fence(2).unwrap().clone()).is_empty());
    let hidden = app.icon_hidden_rects(&app.fence(1).unwrap().clone());
    assert_eq!(hidden.len(), 1);
    assert!(hidden[0].0 <= f1.x && hidden[0].1 <= f1.y);
    assert!(hidden[0].0 + hidden[0].2 >= f1.x + f1.w);
    assert!(hidden[0].1 + hidden[0].3 >= f1.y + f1.h);
}

#[test]
fn hidden_page_fence_is_skipped_by_hit_test_drop_and_scroll() {
    let mut app = app_with(vec![
        fence(1, 100, 100, 320, 300, &["a", "b", "c", "d"], 0),
        fence(2, 500, 100, 320, 300, &["x", "y", "z", "w"], 2),
    ]);
    app.cfg.pages.push(PageConfig { id: 2, name: "桌面 2".into() });
    app.cfg.active_page = 0;
    // 当前页围栏正常命中
    assert!(app.hit_test((110, 110)).is_some());
    // 非当前页围栏：标题、空白、边框全部不可命中
    assert!(app.hit_test((510, 110)).is_none());
    assert!(app.hit_test((700, 300)).is_none());
    assert!(app.drop_target_at(600, 200).is_none());
    assert!(app.drop_hover_at(600, 200).is_none());
    // 滚轮不作用于非当前页围栏（3 列 4 图标、高 120 → 2 行仅 1 行可见，可滚动）
    app.cfg.fences[1].scroll_row = 0;
    app.cfg.fences[1].h = 120;
    assert!(app.wheel_scroll_at((600, 150), -120).is_none());
    assert_eq!(app.cfg.fences[1].scroll_row, 0);
    // 切到第 2 页后反转
    app.cfg.active_page = 2;
    assert!(app.hit_test((110, 110)).is_none());
    assert!(app.hit_test((510, 110)).is_some());
    assert!(app.drop_hover_at(600, 150).is_some());
    assert_eq!(app.wheel_scroll_at((600, 150), -120), Some(2));
    assert_eq!(app.cfg.fences[1].scroll_row, 1);
}

#[test]
fn icon_hit_cached_ignores_hidden_page_icons() {
    let mut app = app_with(vec![
        fence(1, 100, 100, 320, 300, &["a"], 0),
        fence(2, 500, 100, 320, 300, &["b"], 2),
    ]);
    app.cfg.pages.push(PageConfig { id: 2, name: "桌面 2".into() });
    app.cfg.active_page = 0;
    app.icon_screen = vec![("a".into(), 110, 110), ("b".into(), 510, 110)];
    app.rebuild_icon_screen_index();
    // 当前页归属图标：命中
    assert!(app.icon_hit_cached(130, 140));
    // 非当前页归属图标：不可见也不可命中
    assert!(!app.icon_hit_cached(530, 140));
    app.cfg.active_page = 2;
    assert!(!app.icon_hit_cached(130, 140));
    assert!(app.icon_hit_cached(530, 140));
}

#[test]
fn refresh_rollup_skips_hidden_page_fences() {
    let mut app = app_with(vec![
        fence(1, 100, 0, 300, 300, &[], 0),
        fence(2, 600, 0, 300, 300, &[], 2),
    ]);
    app.cfg.pages.push(PageConfig { id: 2, name: "桌面 2".into() });
    app.cfg.active_page = 0;
    app.cfg.settings.rollup_enabled = true;
    // 非当前页贴顶围栏保持原状（不被卷起 / 展开）；当前页贴顶围栏从展开态按悬停规则收起
    app.cfg.fences[0].collapsed = false;
    app.cfg.fences[1].collapsed = false;
    let changed = app.refresh_rollup(0);
    assert!(changed.iter().all(|(id, _)| *id != 2));
    assert!(!app.cfg.fences[1].collapsed);
    // 当前页贴顶围栏按悬停规则收起
    assert!(changed.iter().any(|(id, expanding)| *id == 1 && !*expanding));
    assert!(app.cfg.fences[0].collapsed);
}
