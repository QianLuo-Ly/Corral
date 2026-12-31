use super::*;
use crate::config::{Config, Rule};
use std::path::PathBuf;

fn fence(id: u32, x: i32, y: i32, w: i32, h: i32, icons: &[&str]) -> FenceConfig {
    FenceConfig {
        id,
        title: format!("f{id}"),
        x,
        y,
        w,
        h,
        icons: icons.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    }
}

fn app_with(fences: Vec<FenceConfig>) -> App {
    let cfg = Config { fences, ..Default::default() };
    let mut app = App::new(cfg, PathBuf::new(), None, None, crate::app::test_util::test_env());
    // 测试进程无桌面：清空真实显示器快照，桌面范围退回测试里固定的主屏尺寸 a.screen
    app.monitors.clear();
    app
}

fn drop_of(names: &[&str], point: (i32, i32), over_desktop: bool) -> IconDrop {
    IconDrop {
        names: names.iter().map(|s| s.to_string()).collect(),
        point,
        over_desktop,
        to_recycle_bin: false,
        target: DropTarget::Live,
    }
}

#[test]
fn drop_free_icon_into_fence_adds_ownership() {
    let mut a = app_with(vec![fence(1, 100, 100, 300, 300, &[])]);
    let actual = vec![(0, "a.txt".to_string(), 10, 10)];
    assert!(a.apply_drop_ownership(&drop_of(&["a.txt"], (200, 200), true), &actual));
    assert_eq!(a.cfg.fences[0].icons, vec!["a.txt".to_string()]);
    // 复核拍重复调用必须幂等
    assert!(!a.apply_drop_ownership(&drop_of(&["a.txt"], (200, 200), true), &actual));
    assert_eq!(a.cfg.fences[0].icons.len(), 1);
}

#[test]
fn drag_out_on_desktop_removes_ownership_when_icon_moved_out() {
    let mut a = app_with(vec![fence(1, 100, 100, 300, 300, &["a.txt"])]);
    // Explorer 把图标落到了桌面远处（中心在围栏外）
    let actual = vec![(0, "a.txt".to_string(), 900, 500)];
    assert!(a.apply_drop_ownership(&drop_of(&["a.txt"], (930, 550), true), &actual));
    assert!(a.cfg.fences[0].icons.is_empty());
}

#[test]
fn copy_drag_to_other_app_keeps_ownership() {
    let mut a = app_with(vec![
        fence(1, 100, 100, 300, 300, &["a.txt"]),
        fence(2, 500, 100, 300, 300, &[]),
    ]);
    // 松手在别的程序窗口上（哪怕坐标压在围栏 2 上），图标实际仍在围栏 1 格子里 → 归属不动
    let actual = vec![(0, "a.txt".to_string(), 160, 150)];
    assert!(!a.apply_drop_ownership(&drop_of(&["a.txt"], (600, 200), false), &actual));
    assert_eq!(a.cfg.fences[0].icons, vec!["a.txt".to_string()]);
    assert!(a.cfg.fences[1].icons.is_empty());
}

#[test]
fn release_outside_but_icon_still_inside_keeps_ownership() {
    // 取消的拖放 / 投放没生效：图标仍在原围栏可见范围内 → 不取消归属
    let mut a = app_with(vec![fence(1, 100, 100, 300, 300, &["a.txt"])]);
    let actual = vec![(0, "a.txt".to_string(), 160, 150)];
    assert!(!a.apply_drop_ownership(&drop_of(&["a.txt"], (900, 500), true), &actual));
    assert_eq!(a.cfg.fences[0].icons, vec!["a.txt".to_string()]);
}

#[test]
fn drag_between_fences_transfers_ownership() {
    let mut a = app_with(vec![
        fence(1, 100, 100, 300, 300, &["a.txt"]),
        fence(2, 500, 100, 300, 300, &[]),
    ]);
    let actual = vec![(0, "a.txt".to_string(), 610, 150)];
    assert!(a.apply_drop_ownership(&drop_of(&["a.txt"], (620, 200), true), &actual));
    assert!(a.cfg.fences[0].icons.is_empty());
    assert_eq!(a.cfg.fences[1].icons, vec!["a.txt".to_string()]);
}

#[test]
fn collapsed_fence_only_accepts_drop_on_visible_bar() {
    // 贴顶围栏初始折叠：可见区只有底部标题条（y 0..36）
    let mut a = app_with(vec![fence(1, 100, 0, 300, 300, &[])]);
    assert!(a.cfg.fences[0].collapsed);
    // 落在展开态的隐形区域（标题条下方）不算命中
    let actual = vec![(0, "a.txt".to_string(), 10, 10)];
    assert!(!a.apply_drop_ownership(&drop_of(&["a.txt"], (150, 200), true), &actual));
    assert!(a.cfg.fences[0].icons.is_empty());
    // 落在标题条上才收
    assert!(a.apply_drop_ownership(&drop_of(&["a.txt"], (150, 10), true), &actual));
    assert_eq!(a.cfg.fences[0].icons, vec!["a.txt".to_string()]);
}

#[test]
fn internal_drop_reorders_icons_to_drop_cell() {
    let mut a = app_with(vec![fence(1, 100, 100, 388, 354, &["a", "b", "c"])]);
    let f = a.fence(1).unwrap().clone();
    let cells = a.icon_cell_positions(&f);
    let cw = a.fence_cell_w;
    let ch = a.fence_cell_h;
    // 把第一个拖到第三格中心 → 顺序变成 [b, c, a]
    let p = (cells[2].0 + cw / 2, cells[2].1 + ch / 2);
    let d = drop_of(&["a"], p, true);
    assert!(a.is_internal_reorder(&d));
    assert!(a.apply_internal_reorder(&d));
    assert_eq!(a.cfg.fences[0].icons, vec!["b", "c", "a"]);
    // 原地松手不变
    let p0 = (cells[0].0 + cw / 2, cells[0].1 + ch / 2);
    assert!(!a.apply_internal_reorder(&drop_of(&["b"], p0, true)));
    assert_eq!(a.cfg.fences[0].icons, vec!["b", "c", "a"]);
    // 把最后一个拖回第一格 → 顺序变成 [a, b, c]
    assert!(a.apply_internal_reorder(&drop_of(&["a"], p0, true)));
    assert_eq!(a.cfg.fences[0].icons, vec!["a", "b", "c"]);
}

#[test]
fn external_drop_into_fence_is_not_treated_as_internal_reorder() {
    let mut a = app_with(vec![fence(1, 100, 100, 388, 354, &["a", "b"])]);
    let f = a.fence(1).unwrap().clone();
    let cells = a.icon_cell_positions(&f);
    let d = drop_of(&["x"], (cells[0].0 + 10, cells[0].1 + 10), true);
    assert!(!a.is_internal_reorder(&d));
    assert!(!a.apply_internal_reorder(&d));
    assert_eq!(a.cfg.fences[0].icons, vec!["a", "b"]);
}

#[test]
fn dropped_free_icon_snaps_to_nearest_free_grid_cell() {
    let mut a = app_with(vec![]);
    a.cell_w = 76;
    a.cell_h = 100;
    a.screen = (1920, 1080);
    let drop = drop_of(&["a.txt"], (320, 340), true);
    let actual = vec![
        (0, "此电脑".to_string(), 14, 2),
        (1, "回收站".to_string(), 14, 102),
        (2, "AI 空间".to_string(), 90, 2),
        (3, "a.txt".to_string(), 288, 330),
    ];
    let mut moves = Vec::new();
    let mut ov = HashMap::new();
    a.snap_dropped_free_icons(&drop, &actual, &mut moves, &mut ov);
    assert_eq!(moves, vec![(3, 318, 302)]);
    assert_eq!(ov.get("a.txt"), Some(&(318, 302)));
}

#[test]
fn snap_skips_occupied_grid_cell() {
    let mut a = app_with(vec![]);
    a.cell_w = 76;
    a.cell_h = 100;
    a.screen = (1920, 1080);
    let drop = drop_of(&["a.txt"], (320, 340), true);
    let actual = vec![
        (0, "此电脑".to_string(), 14, 2),
        (1, "回收站".to_string(), 14, 102),
        (2, "AI 空间".to_string(), 90, 2),
        (3, "b.txt".to_string(), 318, 302), // 目标格子已被别的图标占住
        (4, "a.txt".to_string(), 288, 330),
    ];
    let mut moves = Vec::new();
    let mut ov = HashMap::new();
    a.snap_dropped_free_icons(&drop, &actual, &mut moves, &mut ov);
    assert_eq!(moves, vec![(4, 242, 302)]);
}

#[test]
fn snap_skips_cells_inside_fences() {
    let mut a = app_with(vec![fence(1, 318, 302, 76, 100, &[])]);
    a.cell_w = 76;
    a.cell_h = 100;
    a.screen = (1920, 1080);
    let drop = drop_of(&["a.txt"], (320, 340), true);
    let actual = vec![
        (0, "此电脑".to_string(), 14, 2),
        (1, "回收站".to_string(), 14, 102),
        (2, "AI 空间".to_string(), 90, 2),
        (3, "a.txt".to_string(), 288, 330),
    ];
    let mut moves = Vec::new();
    let mut ov = HashMap::new();
    a.snap_dropped_free_icons(&drop, &actual, &mut moves, &mut ov);
    assert_eq!(moves, vec![(3, 242, 302)]);
}

#[test]
fn owned_icon_dropped_into_fence_is_not_snapped_to_desktop_grid() {
    let mut a = app_with(vec![fence(1, 100, 100, 300, 300, &[])]);
    // 先走归属判定：落在围栏里 → 收编
    let drop = drop_of(&["a.txt"], (200, 200), true);
    let actual = vec![
        (0, "此电脑".to_string(), 14, 2),
        (1, "回收站".to_string(), 14, 102),
        (2, "AI 空间".to_string(), 90, 2),
        (3, "a.txt".to_string(), 200, 200),
    ];
    assert!(a.apply_drop_ownership(&drop, &actual));
    let mut moves = Vec::new();
    let mut ov = HashMap::new();
    a.snap_dropped_free_icons(&drop, &actual, &mut moves, &mut ov);
    assert!(moves.is_empty(), "已归属围栏的图标不应再吸附桌面网格");
}

#[test]
fn manual_drop_outside_fences_is_not_reclassified_by_rules() {
    let mut a = app_with(vec![fence(1, 100, 100, 300, 300, &[])]);
    a.cfg.rules.push(Rule { fence_id: 1, pattern: "*.txt".to_string() });
    let actual = vec![(0, "a.txt".to_string(), 800, 600)];
    assert!(!a.apply_drop_ownership(&drop_of(&["a.txt"], (820, 620), true), &actual));
    assert!(a.cfg.fences[0].icons.is_empty());
}

#[test]
fn opening_fence_accepts_drop_below_current_animation_height() {
    // 拖拽悬停把贴顶围栏展开的过程中（collapsed=false，动画还在半途），
    // 落点判定按展开后的目标高度，不会把下方格子判成围栏外
    let mut a = app_with(vec![fence(1, 100, 0, 300, 300, &[])]);
    a.cfg.fences[0].collapsed = false;
    a.cfg.fences[0].y = 0;
    let f = a.cfg.fences[0].clone();
    a.rollup_anims.insert(
        1,
        RollAnim { from: TITLE_H, to: 300, start: std::time::Instant::now(), dur_ms: 270 },
    );
    assert!(a.visible_h(&a.cfg.fences[0]) < 250, "测试前提：动画刚开始时实时高度还很小");
    assert_eq!(a.drop_target_at(250, 250), Some(0), "展开动画中途仍应能落进下方格子");
    assert_eq!(a.drop_target_at(250, f.y + 300 + 10), None, "超出目标高度之外不算命中");
}

#[test]
fn snapshot_drop_target_survives_later_collapse_and_mouse_leave() {
    // 松手瞬间锁定的目标围栏：之后指针移开、围栏卷起也不影响延迟落位判定
    let mut a = app_with(vec![fence(1, 100, 0, 300, 300, &[])]);
    a.cfg.fences[0].collapsed = false;
    let mut d = drop_of(&["a.txt"], (250, 200), true);
    d.target = DropTarget::Snapshot(Some(1));
    // 松手后指针移开：围栏重新折叠成标题条
    a.cfg.fences[0].collapsed = true;
    assert_eq!(a.drop_target_at(250, 200), None, "测试前提：折叠后实时判定已落不进去");
    let actual = vec![(0, "a.txt".to_string(), 200, 200)];
    assert!(a.apply_drop_ownership(&d, &actual));
    assert_eq!(a.cfg.fences[0].icons, vec!["a.txt".to_string()]);
}

#[test]
fn snapshot_without_target_does_not_assign_even_if_point_is_inside() {
    // 松手瞬间没落在围栏上（例如松手后又移进/变化）：快照为 None 时不得按坐标误收
    let mut a = app_with(vec![fence(1, 100, 100, 300, 300, &[])]);
    let mut d = drop_of(&["a.txt"], (200, 200), true);
    d.target = DropTarget::Snapshot(None);
    let actual = vec![(0, "a.txt".to_string(), 10, 10)];
    assert!(!a.apply_drop_ownership(&d, &actual));
    assert!(a.cfg.fences[0].icons.is_empty());
}

#[test]
fn reflow_free_icons_fills_column_top_to_bottom_in_explorer_order() {
    let mut a = app_with(vec![]);
    a.cell_w = 76;
    a.cell_h = 100;
    a.screen = (228, 300);
    a.work_area = (0, 0, 228, 300);
    // 构造一个与 ListView 项索引顺序不同的输入：必须按全局名称序（a..e）排，索引顺序被忽略
    let actual = vec![
        (0, "b".to_string(), 0, 200),
        (1, "e".to_string(), 76, 100),
        (2, "a".to_string(), 0, 0),
        (3, "d".to_string(), 152, 100),
        (4, "c".to_string(), 76, 0),
    ];
    let mut moves = Vec::new();
    let mut ov = HashMap::new();
    a.reflow_free_icons(&actual, &HashMap::new(), &mut moves, &mut ov);
    // 原生网格原点 (14,0)，列优先从上到下 a/b/c，再第二列 d/e
    let expected = [
        ("a", (14, 0)), ("b", (14, 100)), ("c", (14, 200)),
        ("d", (90, 0)), ("e", (90, 100)),
    ];
    for (name, pos) in expected {
        assert_eq!(ov.get(name), Some(&pos), "{name} 应纵向落在 {pos:?}");
    }
    assert_eq!(moves.len(), 5);
}

#[test]
fn reflow_free_icons_places_single_new_icon() {
    let mut a = app_with(vec![]);
    a.cell_w = 76;
    a.cell_h = 100;
    a.screen = (228, 300);
    a.work_area = (0, 0, 228, 300);
    // 桌面上只剩一颗自由图标（比如新拷贝进来的文件）：也要排回首格，不能停在 Explorer 随手丢的位置
    let actual = vec![(0, "新建文件夹".to_string(), 500, 300)];
    let mut moves = Vec::new();
    let mut ov = HashMap::new();
    a.reflow_free_icons(&actual, &HashMap::new(), &mut moves, &mut ov);
    assert_eq!(ov.get("新建文件夹"), Some(&(14, 0)));
    assert_eq!(moves, vec![(0, 14, 0)]);
}

#[test]
fn reflow_free_icons_keeps_system_icons_first_and_sorts_globally_by_name() {
    let mut a = app_with(vec![]);
    a.cell_w = 76;
    a.cell_h = 100;
    a.screen = (228, 500);
    a.work_area = (0, 0, 228, 500);
    // 真实桌面：此电脑 / 回收站是系统虚拟项；桌面默认布局里回收站排在前面，ListView 项索引
    // 里也常是回收站在前。公共桌面整组排在用户桌面整组前面（ListView 项索引），
    // 但「按名称排序」必须把所有自由图标合并后按名称排：系统项最前（组内名称序
    // 此电脑 < 回收站），随后 2026... < AI 空间 < Argus
    let actual = vec![
        (0, "回收站".to_string(), 90, 102),
        (1, "此电脑".to_string(), 14, 702),
        (2, "AI 空间".to_string(), 14, 2),
        (3, "Argus".to_string(), 14, 102),
        (4, "2026年度工作总结-刘煜.docx".to_string(), 1086, 10),
    ];
    let mut moves = Vec::new();
    let mut ov = HashMap::new();
    a.reflow_free_icons(&actual, &HashMap::new(), &mut moves, &mut ov);
    // 网格原点保持原生 (14,2)，与原桌面位置一致
    assert_eq!(ov.get("此电脑"), Some(&(14, 2)), "系统图标应留在最左上角");
    assert_eq!(ov.get("回收站"), Some(&(14, 102)));
    assert_eq!(ov.get("2026年度工作总结-刘煜.docx"), Some(&(14, 202)));
    assert_eq!(ov.get("AI 空间"), Some(&(14, 302)));
    assert_eq!(ov.get("Argus"), Some(&(90, 2)), "第五项换到第二列顶部");
}

#[test]
fn reflow_free_icons_sorts_public_and_user_desktop_together() {
    // 公共桌面项（微信、Corral 等）在 ListView 里整组排在用户桌面项（Corral、geek、抖音）之前；
    // 全局名称排序后 Corral 应在 AI 空间 / Argus 之后、Microsoft Edge 之前，而不是被挤到微信后面
    let mut a = app_with(vec![]);
    a.cell_w = 76;
    a.cell_h = 100;
    a.screen = (228, 600);
    a.work_area = (0, 0, 228, 600);
    let actual = vec![
        (0, "微信".to_string(), 14, 0),
        (1, "AI 空间".to_string(), 14, 200),
        (2, "Corral".to_string(), 14, 100),
        (3, "geek.exe - 快捷方式".to_string(), 14, 300),
        (4, "抖音".to_string(), 14, 400),
    ];
    let mut moves = Vec::new();
    let mut ov = HashMap::new();
    a.reflow_free_icons(&actual, &HashMap::new(), &mut moves, &mut ov);
    let expected = [
        ("AI 空间", (14, 0)),
        ("Corral", (14, 100)),
        ("geek.exe - 快捷方式", (14, 200)),
        ("抖音", (14, 300)),
        ("微信", (14, 400)),
    ];
    for (name, pos) in expected {
        assert_eq!(ov.get(name), Some(&pos), "{name} 应按名称落在 {pos:?}");
    }
}

#[test]
fn reflow_free_icons_skips_fence_cells_and_taskbar() {
    let mut a = app_with(vec![]);
    // 绕过启动防重叠校正，精确控制围栏几何（200×140，压住首两行）
    a.cfg.fences.push(fence(1, 0, 0, 200, 140, &[]));
    a.cell_w = 76;
    a.cell_h = 100;
    a.screen = (380, 500);
    a.work_area = (0, 0, 380, 400); // 底行 y=400..500 是任务栏
    let actual = vec![
        (0, "a".to_string(), 152, 100),
        (1, "b".to_string(), 76, 200),
        (2, "c".to_string(), 0, 0),
    ];
    let mut moves = Vec::new();
    let mut ov = HashMap::new();
    a.reflow_free_icons(&actual, &HashMap::new(), &mut moves, &mut ov);
    // 列优先：(14,0)/(14,100) 被围栏占，(14,400) 被任务栏挡 → a/b 落在 (14,200)/(14,300)，c 换到第二列 (90,200)
    assert_eq!(ov.get("a"), Some(&(14, 200)));
    assert_eq!(ov.get("b"), Some(&(14, 300)));
    assert_eq!(ov.get("c"), Some(&(90, 200)));
}

#[test]
fn recycle_bin_drop_skips_ownership_snap_and_reorder() {
    let mut a = app_with(vec![fence(1, 100, 100, 300, 300, &["a.txt", "b.txt"])]);
    let f = a.fence(1).unwrap().clone();
    let cells = a.icon_cell_positions(&f);
    let cw = a.fence_cell_w;
    let ch = a.fence_cell_h;
    let mut d = drop_of(&["a.txt"], (cells[1].0 + cw / 2, cells[1].1 + ch / 2), true);
    d.to_recycle_bin = true;
    let actual = vec![(0, "a.txt".to_string(), 160, 150), (1, "b.txt".to_string(), 220, 150)];
    assert!(!a.apply_drop_ownership(&d, &actual), "拖入回收站不改归属（删除后由缺失清理收走）");
    assert_eq!(a.cfg.fences[0].icons, vec!["a.txt".to_string(), "b.txt".to_string()]);
    assert!(!a.preclaim_drop(&d));
    assert!(!a.is_internal_reorder(&d));
    assert!(!a.apply_internal_reorder(&d));
    // 自由图标拖到回收站也不吸附回桌面网格
    let actual2 = vec![(0, "x".to_string(), 14, 110)];
    let mut d2 = drop_of(&["x"], (30, 140), true);
    d2.to_recycle_bin = true;
    let mut moves = Vec::new();
    let mut ov = HashMap::new();
    a.snap_dropped_free_icons(&d2, &actual2, &mut moves, &mut ov);
    assert!(moves.is_empty());
    assert!(ov.is_empty());
}

#[test]
fn reflow_free_icons_excludes_icons_pending_recycle() {
    let mut a = app_with(vec![]);
    a.cell_w = 76;
    a.cell_h = 100;
    a.screen = (228, 300);
    a.work_area = (0, 0, 228, 300);
    a.recycling.insert("b".to_string(), Instant::now() + std::time::Duration::from_secs(4));
    let actual = vec![
        (0, "a".to_string(), 14, 0),
        (1, "b".to_string(), 14, 100),
        (2, "c".to_string(), 14, 200),
    ];
    let mut moves = Vec::new();
    let mut ov = HashMap::new();
    a.reflow_free_icons(&actual, &HashMap::new(), &mut moves, &mut ov);
    assert_eq!(ov.get("a"), Some(&(14, 0)));
    assert_eq!(ov.get("c"), Some(&(14, 100)), "等待删除的图标不占槽位，后面的照常顺次补位");
    assert!(!ov.contains_key("b"), "等待删除的图标不参与补位");
}

#[test]
fn snapshot_target_is_ignored_when_released_off_desktop_context() {
    // 松手在别的程序窗口上（over_desktop=false）：即使快照有目标也不能改归属
    let mut a = app_with(vec![fence(1, 100, 100, 300, 300, &["a.txt"])]);
    let mut d = drop_of(&["a.txt"], (200, 200), false);
    d.target = DropTarget::Snapshot(Some(1));
    let actual = vec![(0, "a.txt".to_string(), 160, 120)];
    assert!(!a.apply_drop_ownership(&d, &actual));
    assert_eq!(a.cfg.fences[0].icons, vec!["a.txt".to_string()]);
}

#[test]
fn recycle_bin_drop_detection_requires_visible_recycle_target() {
    let mut a = app_with(vec![fence(1, 900, 900, 300, 300, &[])]);
    a.cell_w = 76;
    a.cell_h = 100;
    a.icon_screen = vec![
        ("回收站".to_string(), 14, 102),
        ("a.txt".to_string(), 14, 2),
    ];
    a.rebuild_icon_screen_index();
    // 桌面自由区域的回收站：命中
    assert!(a.drop_on_recycle_bin((24, 132), Some("a.txt")));
    // 拖的是回收站自己：不算删除
    assert!(!a.drop_on_recycle_bin((24, 132), Some("回收站")));
    // 普通空白处：不命中
    assert!(!a.drop_on_recycle_bin((500, 500), Some("a.txt")));

    // 围栏面板盖住回收站位置但没拥有它：掉进围栏不算回收站
    a.cfg.fences[0].x = 0;
    a.cfg.fences[0].y = 100;
    assert!(!a.drop_on_recycle_bin((24, 132), Some("a.txt")));
    // 回收站被该围栏收编：同一点才是拖入回收站
    a.cfg.fences[0].icons.push("回收站".to_string());
    assert!(a.drop_on_recycle_bin((24, 132), Some("a.txt")));
}
