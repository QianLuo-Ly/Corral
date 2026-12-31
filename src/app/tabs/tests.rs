use super::*;
use crate::config::{Config, PageConfig};

fn fence(id: u32, x: i32, y: i32, w: i32, h: i32, n: usize) -> FenceConfig {
    FenceConfig {
        id,
        title: format!("Tab{id}"),
        x,
        y,
        w,
        h,
        icons: (0..n).map(|i| format!("n{id}_{i}")).collect(),
        ..Default::default()
    }
}

fn app_with(fences: Vec<FenceConfig>) -> App {
    crate::app::test_util::app_with_env(fences, true)
}

fn grouped_app() -> App {
    let mut a = fence(1, 100, 120, 400, 300, 3);
    a.title = "工作".into();
    a.tab_group = 9;
    let mut b = fence(2, 100, 120, 400, 300, 2);
    b.title = "游戏".into();
    b.tab_group = 9;
    app_with(vec![a, b])
}

#[test]
fn active_defaults_to_first_config_member_and_override_switches_hidden() {
    let mut app = grouped_app();
    let f1 = app.fence(1).unwrap().clone();
    let f2 = app.fence(2).unwrap().clone();
    // 未记录激活成员 → 取配置顺序首个成员（id 1），另一个隐藏
    assert_eq!(app.tab_active_id(9, &app.cfg.fences), 1);
    assert!(!app.fence_tab_hidden(&f1));
    assert!(app.fence_tab_hidden(&f2));
    // 切换到成员 2
    assert!(app.set_tab_active(9, 2));
    assert_eq!(app.tab_active_id(9, &app.cfg.fences), 2);
    assert!(app.fence_tab_hidden(&f1));
    assert!(!app.fence_tab_hidden(&f2));
    // 已经是激活成员 / 非法成员 / 非法组 → 不改
    assert!(!app.set_tab_active(9, 2));
    assert!(!app.set_tab_active(9, 77));
    assert!(!app.set_tab_active(123, 1));
    // tab_active 指向已不存在的成员 → 回退配置顺序首个
    app.tab_active.insert(9, 999);
    assert_eq!(app.tab_active_id(9, &app.cfg.fences), 1);
    // 普通围栏永不隐藏
    let mut plain = fence(5, 600, 120, 300, 300, 1);
    plain.tab_group = 0;
    assert!(!app.fence_tab_hidden(&plain));
}

#[test]
fn pick_merge_target_checks_overlap_cursor_page_lock_and_hidden() {
    let mut src = fence(1, 100, 100, 300, 300, 1);
    src.title = "src".into();
    // 2: 同页大幅重叠（交叠 > 50% 较小面积）；3: 异页重叠；4: 锁定重叠；5: 只沾一点边且光标不在内
    let mut d2 = fence(2, 130, 130, 300, 300, 1);
    d2.title = "dst".into();
    let mut d3 = fence(3, 100, 100, 300, 300, 1);
    d3.page = 2;
    let mut d4 = fence(4, 100, 100, 300, 300, 1);
    d4.locked = true;
    let d5 = fence(5, 380, 100, 300, 300, 1); // 交叠宽 20、高 300 = 6000 < 半面积 45000
    let fences = vec![d2, d3, d4, d5.clone()];
    let all = |_: &FenceConfig| true;
    // 光标在交叠区外但大幅重叠仍命中 2
    assert_eq!(pick_merge_target(&fences, &src, (150, 150), all), Some(2));
    // 排除 2 后：3 异页 / 4 锁定 / 5 交叠不足且光标不在内 → None
    let no2 = |f: &FenceConfig| f.id != 2;
    assert_eq!(pick_merge_target(&fences, &src, (150, 150), no2), None);
    // 光标落在 5 的可见区域内 → 即使交叠很小也命中 5（折叠态只认标题条：y=100 在标题条内）
    let no234 = |f: &FenceConfig| f.id == 5;
    assert_eq!(pick_merge_target(&fences, &src, (450, 110), no234), Some(5));
    let mut d5c = d5.clone();
    d5c.collapsed = true;
    let only5 = [d5c];
    // 折叠目标：y=110 落在标题条(高 36)内命中；y=250 在其不可见下半区不命中
    assert_eq!(pick_merge_target(&only5, &src, (450, 110), all), Some(5));
    assert_eq!(pick_merge_target(&only5, &src, (450, 250), all), None);
    // 自身永不作为目标
    let only_self = [src.clone()];
    assert_eq!(pick_merge_target(&only_self, &src, (200, 200), all), None);
}

#[test]
fn merge_creates_new_group_and_shares_dragged_geometry() {
    let mut fences = vec![fence(1, 100, 100, 300, 300, 1), fence(2, 140, 120, 320, 280, 2)];
    let shared = (fences[0].x, fences[0].y, fences[0].w, fences[0].h);
    let (group, members) = merge_groups(&mut fences, 1, 2, 5, shared, false).unwrap();
    assert_eq!(group, 5);
    assert_eq!(members, vec![1, 2]);
    for f in &fences {
        assert_eq!(f.tab_group, 5);
        assert_eq!((f.x, f.y, f.w, f.h), shared);
    }
    // 已是同组再加合并 → 无变化
    assert!(merge_groups(&mut fences, 1, 2, 6, shared, false).is_none());
    // 不同页 / 锁定拒绝
    let mut cross = vec![fence(1, 100, 100, 300, 300, 1), {
        let mut f = fence(2, 100, 100, 300, 300, 1);
        f.page = 3;
        f
    }];
    assert!(merge_groups(&mut cross, 1, 2, 5, shared, false).is_none());
    let mut locked = vec![fence(1, 100, 100, 300, 300, 1), {
        let mut f = fence(2, 100, 100, 300, 300, 1);
        f.locked = true;
        f
    }];
    assert!(merge_groups(&mut locked, 1, 2, 5, shared, false).is_none());
}

#[test]
fn merge_into_existing_group_absorbs_whole_source_group() {
    // 源组 {1,2}，目标组 {3,4}：拖 1 到 3 → 全部并入目标组 7，几何取源（1）松手后的矩形
    let mut fences = vec![
        { let mut f = fence(1, 100, 100, 300, 300, 1); f.tab_group = 5; f },
        { let mut f = fence(2, 100, 100, 300, 300, 1); f.tab_group = 5; f },
        { let mut f = fence(3, 500, 100, 340, 300, 1); f.tab_group = 7; f },
        { let mut f = fence(4, 500, 100, 340, 300, 1); f.tab_group = 7; f },
    ];
    let shared = (500, 100, 300, 300);
    let (group, members) = merge_groups(&mut fences, 1, 3, 99, shared, false).unwrap();
    assert_eq!(group, 7);
    assert_eq!(members, vec![1, 2, 3, 4]);
    assert!(fences.iter().all(|f| f.tab_group == 7 && (f.x, f.y, f.w, f.h) == shared));
}

#[test]
fn sanitize_breaks_cross_page_and_single_member_tab_groups() {
    let mut cfg = Config::default();
    // 组 3：同页 0 两个成员 → 保留；组 4：成员跨页 0/2 → 整组拆掉；组 5：只有 1 个成员 → 拆掉
    let mk = |id: u32, page: u32, group: u32| {
        let mut f = fence(id, 100 * id as i32, 100, 300, 300, 1);
        f.page = page;
        f.tab_group = group;
        f
    };
    cfg.fences = vec![mk(1, 0, 3), mk(2, 0, 3), mk(3, 0, 4), mk(4, 2, 4), mk(5, 0, 5)];
    cfg.pages.push(PageConfig { id: 2, name: "桌面 2".into() });
    cfg.sanitize();
    assert_eq!(cfg.fence_group(1), 3);
    assert_eq!(cfg.fence_group(2), 3);
    assert_eq!(cfg.fence_group(3), 0);
    assert_eq!(cfg.fence_group(4), 0);
    assert_eq!(cfg.fence_group(5), 0);
}

#[test]
fn assign_fence_page_splits_group_and_clears_active() {
    let mut app = grouped_app();
    let pid = app.add_page();
    app.tab_active.insert(9, 1);
    assert!(app.assign_fence_page(2, pid));
    // 移页导致同组跨页 → 整组拆掉
    assert!(app.cfg.fences.iter().all(|f| f.tab_group == 0));
    assert!(app.tab_active.is_empty());
    assert!(!app.fence_tab_hidden(&app.fence(1).unwrap().clone()));
    assert!(!app.fence_tab_hidden(&app.fence(2).unwrap().clone()));
    assert_eq!(app.fence(2).unwrap().page, pid);
}

#[test]
fn layout_tabs_centers_truncates_and_keeps_all_tabs_clickable() {
    // 每字符 10px 的假字体
    let measure = |s: &str| s.chars().count() as f32 * 10.0;
    // 宽 600：两侧各让 32 → 可用 536；两个短标题居中
    let labels = vec![(1u32, "工作".to_string()), (2, "abcd".to_string())];
    let rects = layout_tabs(600, &labels, &measure);
    assert_eq!(rects.len(), 2);
    assert!(rects[0].x >= TAB_SIDE_PAD && rects[1].x + rects[1].w <= 600 - TAB_SIDE_PAD);
    assert!(rects[0].x + rects[0].w + TAB_GAP <= rects[1].x);
    // 居中：左右留白相等（±1px）
    let left_gap = rects[0].x - TAB_SIDE_PAD;
    let right_gap = (600 - TAB_SIDE_PAD) - (rects[1].x + rects[1].w);
    assert!((left_gap - right_gap).abs() <= 1);
    // 短标题不截断
    assert_eq!(rects[0].label, "工作");
    assert_eq!(rects[1].label, "abcd");
    // 超长标题：单个标签受 TAB_MAX_TEXT_PX 限制截断并带省略号
    let long = "这是一个非常非常非常非常非常非常长的标签标题";
    let rects = layout_tabs(600, &[(1, long.to_string())], &measure);
    assert_eq!(rects.len(), 1);
    assert!(rects[0].label.ends_with('…'), "超长标题应截断: {}", rects[0].label);
    assert!(measure(&rects[0].label) <= TAB_MAX_TEXT_PX + 0.01);
    assert!(rects[0].x >= TAB_SIDE_PAD && rects[0].x + rects[0].w <= 600 - TAB_SIDE_PAD);
    // 很多标签窄围栏：等宽收缩，全部保留且都在可用区内、互不重叠
    let many: Vec<(u32, String)> = (0..7).map(|i| (i + 1, format!("标签{i}号"))).collect();
    let rects = layout_tabs(240, &many, &measure);
    assert_eq!(rects.len(), 7);
    let mut prev_end = 0;
    for (i, r) in rects.iter().enumerate() {
        assert!(r.w >= TAB_MIN_W, "标签宽度过小: {r:?}");
        assert!(r.x >= TAB_SIDE_PAD, "越出左侧留白: {r:?}");
        assert!(r.x + r.w <= 240 - TAB_SIDE_PAD, "越出右侧留白: {r:?}");
        if i > 0 {
            assert!(r.x >= prev_end + TAB_GAP - 1, "标签重叠: {r:?}");
        }
        prev_end = r.x + r.w;
    }
    // 过窄连一个最小标签都放不下 → 不产出标签
    assert!(layout_tabs(40, &many, &measure).is_empty());
}

#[test]
fn icon_positions_park_hidden_member_offscreen_and_active_uses_shared_grid() {
    let app = grouped_app();
    let f1 = app.fence(1).unwrap().clone(); // 激活（默认首个）
    let f2 = app.fence(2).unwrap().clone(); // 隐藏
    let (vx, vy, vw, vh) = app.desktop_bounds();
    let (right, bottom) = (vx + vw, vy + vh);
    // 激活成员图标在围栏共享格子内
    let act = app.icon_cell_positions(&f1);
    assert_eq!(act.len(), 3);
    for (x, y) in &act {
        assert!(*x >= f1.x && *x < f1.x + f1.w, "激活图标应在围栏内: {x}");
        assert!(*y >= f1.y && *y < f1.y + f1.h, "激活图标应在围栏内: {y}");
    }
    // 非激活成员图标全部停放到虚拟桌面之外，且各不相同（按网格排开）
    let parked = app.icon_cell_positions(&f2);
    assert_eq!(parked.len(), 2);
    for (x, y) in &parked {
        assert!(*x >= right || *y >= bottom, "非激活图标应停放到屏幕外: ({x},{y})");
        assert!(*x < 0 || *x >= right || *y < 0 || *y >= bottom);
    }
    assert_ne!(parked[0], parked[1]);
    // 激活成员/非激活成员都不应在围栏共享矩形内（停放点绝不落在共享面板范围）
    assert!(parked.iter().all(|(x, y)| !(*x >= f2.x && *x < f2.x + f2.w && *y >= f2.y && *y < f2.y + f2.h)));
}

#[test]
fn hit_test_returns_tab_for_inactive_and_titletext_for_active_label() {
    let mut app = grouped_app();
    // 加宽让两个标签都放得下
    for f in &mut app.cfg.fences {
        f.w = 460;
    }
    let active = app.fence(1).unwrap().clone();
    let hidden = app.fence(2).unwrap().clone();
    let (tabs, act) = app.tab_strip(&active);
    assert_eq!(act, 1);
    assert_eq!(tabs.len(), 2);
    let t1 = tabs.iter().find(|t| t.id == 1).unwrap().clone();
    let t2 = tabs.iter().find(|t| t.id == 2).unwrap().clone();
    let y = active.y + TITLE_H / 2;
    // 非激活标签 → Tab(目标成员 id)
    let h2 = app.hit_test((active.x + t2.x + t2.w / 2, y));
    assert_eq!(h2, Some((1, HitKind::Tab(2))));
    // 激活标签文字 → TitleText（单击改名候选，不拖动）
    let h1 = app.hit_test((active.x + t1.x + t1.w / 2, y));
    assert_eq!(h1, Some((1, HitKind::TitleText)));
    // 标签条两侧留白（悬停控件区）→ Title（可拖动的空白区）
    let blank = app.hit_test((active.x + TITLE_CTRL_W / 2, y));
    assert_eq!(blank, Some((1, HitKind::Title)));
    // 非激活成员自身矩形上的点：命中的是激活成员（隐藏成员不参与命中）
    assert_eq!(app.hit_test((hidden.x + hidden.w / 2, hidden.y + 150)).map(|(id, _)| id), Some(1));
    // 内容区 → Body
    assert_eq!(app.hit_test((active.x + 30, active.y + 150)).map(|(id, k)| (id, k == HitKind::Body)), Some((1, true)));
}

#[test]
fn drag_and_resize_sync_shared_geometry_across_group() {
    let mut app = grouped_app();
    let f1 = app.fence(1).unwrap().clone();
    app.begin_drag(1, DragKind::Move, (f1.x + 20, f1.y + 10));
    app.apply_drag((f1.x + 120, f1.y + 70), false);
    let (a, b) = (app.fence(1).unwrap().clone(), app.fence(2).unwrap().clone());
    assert_eq!((a.x, a.y, a.w, a.h), (b.x, b.y, b.w, b.h));
    assert_ne!((a.x, a.y), (f1.x, f1.y));
    // 缩放同样同步给组内非激活成员（先把非激活成员挪远，避免防重叠把缩放边挡住）
    app.drag = None;
    app.cfg.fences[1].x = 1200;
    app.cfg.fences[1].y = 600;
    let a0 = app.fence(1).unwrap().clone();
    app.begin_drag(1, DragKind::Resize(crate::app::EDGE_R), (a0.x + a0.w, a0.y + 40));
    app.apply_drag((a0.x + a0.w + 100, a0.y + 40), false);
    let (a, b) = (app.fence(1).unwrap().clone(), app.fence(2).unwrap().clone());
    assert_eq!((a.x, a.y, a.w, a.h), (b.x, b.y, b.w, b.h));
    assert_ne!(a.w, a0.w);
}

#[test]
fn switching_to_member_with_more_icons_grows_shared_geometry_for_whole_group() {
    // 两成员共享 2 列宽 214：成员 2 有 12 个图标（6 行），共享高度 200 放不下
    let mut a = fence(1, 100, 100, 206, 200, 2);
    a.tab_group = 3;
    let mut b = fence(2, 100, 100, 206, 200, 12);
    b.tab_group = 3;
    let mut app = app_with(vec![a, b]);
    assert!(app.set_tab_active(3, 2));
    assert!(app.ensure_tab_group_fits(3, Some(2)));
    let f1 = app.fence(1).unwrap().clone();
    let f2 = app.fence(2).unwrap().clone();
    let (cw, ch) = app.cell_for(&f2);
    let cols = ((206 - 2 * CELL_PAD_X) / cw).max(1);
    let rows = (12 + cols - 1) / cols;
    let need = TITLE_H + CELL_PAD_TOP + rows * ch + CELL_PAD_BOTTOM;
    assert_eq!(f1.h, need);
    assert_eq!((f1.x, f1.y, f1.w, f1.h), (f2.x, f2.y, f2.w, f2.h));
    // 已足够时不再变化
    assert!(!app.ensure_tab_group_fits(3, Some(2)));
}

#[test]
fn drop_merge_on_app_merges_and_activates_dragged_fence() {
    // 拖动围栏 1 落到围栏 2 上：合并、共享几何为被拖动围栏松手后几何、激活 = 1
    let mut app = app_with(vec![
        fence(1, 100, 100, 300, 300, 2),
        fence(2, 150, 130, 360, 300, 2),
    ]);
    let (group, members) = app.try_merge_tabs_on_drop(1, (200, 200)).unwrap();
    assert_eq!(members, vec![1, 2]);
    assert!(group != 0);
    let f1 = app.fence(1).unwrap().clone();
    let f2 = app.fence(2).unwrap().clone();
    assert_eq!(f1.tab_group, group);
    assert_eq!(f2.tab_group, group);
    assert_eq!((f2.x, f2.y, f2.w, f2.h), (f1.x, f1.y, f1.w, f1.h));
    assert_eq!(app.tab_active_id(group, &app.cfg.fences), 1);
    assert!(app.fence_tab_hidden(&f2));
    assert!(!app.fence_tab_hidden(&f1));
    // 拆组：成员复位为普通围栏，激活表清空，几何保留
    let members = app.ungroup_tabs(2);
    assert_eq!(members.len(), 2);
    assert!(app.cfg.fences.iter().all(|f| f.tab_group == 0));
    assert!(app.tab_active.is_empty());
    assert_eq!((app.fence(1).unwrap().x, app.fence(1).unwrap().y), (f1.x, f1.y));
}

#[test]
fn layout_tabs_many_labels_stay_inside_fence_when_gap_must_shrink() {
    let measure = |s: &str| s.chars().count() as f32 * 10.0;
    // 最小宽度围栏 200：可用 136px；60 个标签按「2px 间距 + 至少 1px 宽」会占 178px 越界
    let labels: Vec<(u32, String)> = (0..60).map(|i| (i + 1, format!("成员{i}"))).collect();
    let rects = layout_tabs(200, &labels, &measure);
    assert_eq!(rects.len(), 60);
    for (i, r) in rects.iter().enumerate() {
        assert!(r.w >= 1, "标签宽度至少 1px: {r:?}");
        assert!(r.x >= TAB_SIDE_PAD, "越出左侧留白: {r:?}");
        assert!(r.x + r.w <= 200 - TAB_SIDE_PAD, "越出右侧留白: {r:?}");
        if i > 0 {
            assert!(r.x >= rects[i - 1].x + rects[i - 1].w, "标签重叠: {r:?}");
        }
    }
    // 每个成员 id 都还在标签条上（可点击切换）
    assert!(labels.iter().all(|(id, _)| rects.iter().any(|r| r.id == *id)));
}

#[test]
fn switching_or_ungrouping_syncs_shared_collapsed_to_all_members() {
    let mut app = grouped_app();
    app.tab_active.insert(9, 1);
    // 激活成员被卷起，非激活成员还留着旧折叠态
    app.cfg.fences[0].collapsed = true;
    app.cfg.fences[1].collapsed = false;
    assert!(app.set_tab_active(9, 2));
    assert!(app.cfg.fences.iter().all(|f| f.collapsed), "切标签后全组折叠态应一致");
    // 模拟展开后再次只保留一个成员的不同折叠态，再拆组
    app.cfg.fences[1].collapsed = false;
    let members = app.ungroup_tabs(1);
    assert_eq!(members.len(), 2);
    assert!(app.cfg.fences.iter().all(|f| !f.collapsed), "拆组后所有成员沿用激活成员折叠态");
    // 跨页拆组同样对齐
    let mut app = grouped_app();
    let pid = app.add_page();
    app.cfg.fences[0].collapsed = true;
    app.cfg.fences[1].collapsed = false;
    let g = app.cfg.fences[0].tab_group;
    app.tab_active.insert(g, 1);
    assert!(app.assign_fence_page(2, pid));
    assert!(app.cfg.fences.iter().all(|f| f.tab_group == 0));
    assert!(app.cfg.fences.iter().all(|f| f.collapsed), "跨页拆组后折叠态也应一致");
}

#[test]
fn refresh_rollup_keeps_group_members_collapsed_in_sync() {
    use crate::config::set_edge_tops;
    let mut app = grouped_app();
    for f in &mut app.cfg.fences {
        f.y = 0;
    }
    set_edge_tops(vec![0]);
    app.cfg.settings.rollup_enabled = true;
    // 悬停激活成员 → 展开，非激活成员也同步成展开
    app.refresh_rollup(1);
    assert!(app.cfg.fences.iter().all(|f| !f.collapsed));
    assert!(app.cfg.fences.iter().all(|f| f.collapsed == app.cfg.fences[0].collapsed));
    // 移开悬停 → 卷起，全组一致
    app.rollup_anims.clear();
    app.refresh_rollup(0);
    assert!(app.cfg.fences.iter().all(|f| f.collapsed));
}

#[test]
fn switching_tabs_takes_collapsed_from_previous_active_and_rejects_foreign_member() {
    let mut app = grouped_app();
    // 第三个围栏在别的组里：不能把它设进 9 号组
    let mut other = fence(3, 800, 100, 300, 200, 1);
    other.tab_group = 12;
    let mut other2 = fence(4, 800, 100, 300, 200, 1);
    other2.tab_group = 12;
    app.cfg.fences.push(other);
    app.cfg.fences.push(other2);
    app.tab_active.insert(9, 1);
    app.cfg.fences[0].collapsed = true; // 当前激活成员 1 已折叠
    app.cfg.fences[1].collapsed = false; // 非激活成员残留旧值
    assert!(!app.set_tab_active(9, 3), "别组成员不能设为激活");
    assert!(!app.set_tab_active(9, 0));
    assert!(!app.set_tab_active(10, 1), "无效组不能切换");
    // 切到 2：沿用切换前激活成员 1 的折叠态 true 给全组（其余无关组不受影响）
    assert!(app.set_tab_active(9, 2));
    assert!(app.cfg.fences[..2].iter().all(|f| f.collapsed));
    assert!(app.cfg.fences[2..].iter().all(|f| !f.collapsed));
    // 激活成员 2 展开后切回 1：全组跟随展开
    app.cfg.fences[1].collapsed = false;
    assert!(app.set_tab_active(9, 1));
    assert!(app.cfg.fences[..2].iter().all(|f| !f.collapsed));
}

#[test]
fn normalize_and_next_group_id_boundaries() {
    let mut fences = vec![
        FenceConfig { id: 1, tab_group: 4, ..Default::default() },
        FenceConfig { id: 2, tab_group: 4, ..Default::default() },
    ];
    assert_eq!(next_group_id(&fences), 5);
    // 中间有空号也取最大值 +1，保证不会与现有组冲突
    fences[1].tab_group = 9;
    assert_eq!(next_group_id(&fences), 10);
    // 达到上限 1_000_000 后再无可用组 id → 0（调用方拒绝新建组）
    let capped = vec![FenceConfig { id: 1, tab_group: 1_000_000, ..Default::default() }];
    assert_eq!(next_group_id(&capped), 0);
    // normalize_groups：跨页 / 单成员清理，返回是否有变化；幂等
    let mut mixed = vec![
        FenceConfig { id: 1, tab_group: 3, page: 0, ..Default::default() },
        FenceConfig { id: 2, tab_group: 3, page: 0, ..Default::default() },
        FenceConfig { id: 3, tab_group: 3, page: 1, ..Default::default() },
        FenceConfig { id: 4, tab_group: 8, page: 0, ..Default::default() },
    ];
    assert!(normalize_groups(&mut mixed));
    assert!(mixed.iter().all(|f| f.tab_group == 0));
    assert!(!normalize_groups(&mut mixed));
}

#[test]
fn ensure_tab_group_fits_moves_group_up_inside_work_and_caps_to_work_height() {
    // 围栏放在工作区底部：长高后底边超出 1080 → 整组上移，仍完整留在工作区
    let mut a = fence(1, 100, 900, 206, 120, 2);
    a.tab_group = 3;
    let mut b = fence(2, 100, 900, 206, 120, 20);
    b.tab_group = 3;
    let mut app = app_with(vec![a, b]);
    assert!(app.ensure_tab_group_fits(3, None));
    let f1 = app.fence(1).unwrap().clone();
    let f2 = app.fence(2).unwrap().clone();
    assert_eq!((f1.x, f1.y, f1.w, f1.h), (f2.x, f2.y, f2.w, f2.h));
    assert!(f1.y >= 0 && f1.y + f1.h <= 1080, "长高后必须完整在工作区内: {f1:?}");
    // 图标极多需要的理想高度超过工作区高度：高度封顶在工作区高度，不越界
    let mut c = fence(1, 100, 900, 206, 120, 2);
    c.tab_group = 3;
    let mut d = fence(2, 100, 900, 206, 120, 500);
    d.tab_group = 3;
    let mut app = app_with(vec![c, d]);
    let _ = app.ensure_tab_group_fits(3, Some(2));
    let f = app.fence(1).unwrap().clone();
    assert_eq!(f.h, 1080);
    assert_eq!(f.y, 0);
}
