use super::*;
use std::path::PathBuf;

fn fence(id: u32, x: i32, y: i32, w: i32, h: i32, n: usize) -> FenceConfig {
    FenceConfig {
        id,
        title: format!("f{id}"),
        x,
        y,
        w,
        h,
        icons: (0..n).map(|i| format!("i{i}")).collect(),
        ..Default::default()
    }
}

fn app_with(fences: Vec<FenceConfig>) -> App {
    let cfg = Config { fences, ..Default::default() };
    let mut app = App::new(cfg, PathBuf::new(), None, None, crate::app::test_util::test_env());
    // 测试进程无桌面：注入假的单屏显示器与固定工作区，避免依赖真机分辨率 / 多屏拓扑
    app.monitors = vec![crate::app::test_util::mono_monitor()];
    app.screen = (1920, 1080);
    app.work_area = (0, 0, 1920, 1080);
    crate::config::set_edge_tops(vec![0]);
    app
}

/// 左置副屏（负坐标、工作区底部扣 40 任务栏）+ 主屏
fn dual_left_monitors() -> Vec<MonitorInfo> {
    vec![
        MonitorInfo {
            rect: (-1920, 0, 0, 1080),
            work: (-1920, 0, 0, 1040),
            primary: false,
            dpi: 96,
        },
        MonitorInfo {
            rect: (0, 0, 1920, 1080),
            work: (0, 0, 1920, 1040),
            primary: true,
            dpi: 96,
        },
    ]
}

#[test]
fn resize_snaps_width_to_icon_columns_and_grows_height_for_wrapped_rows() {
    let mut app = app_with(vec![fence(1, 100, 100, 324, 161, 4)]);
    let fw = app.fence_cell_w;
    let fh = app.fence_cell_h;
    app.begin_drag(1, DragKind::Resize(EDGE_R), (424, 150));
    // 拖右边：宽度先落到整数列步进（91 格宽下 200px → 2 列 = 2*91+24 = 206）
    app.apply_drag((300, 150), false).unwrap();
    let f = app.fence(1).unwrap().clone();
    assert_eq!(app.cols_for(&f), 2);
    assert_eq!(f.w, 2 * fw + 2 * CELL_PAD_X);
    // 4 个图标排 2 行：高度自动长高到恰好容纳 2 行（36+10+2*91+12 = 240）
    assert_eq!(f.h, TITLE_H + CELL_PAD_TOP + 2 * fh + CELL_PAD_BOTTOM);
    // 拉宽回 4 列：宽度吸附到 4*91+24 = 388
    app.begin_drag(1, DragKind::Resize(EDGE_R), (f.x + f.w, 150));
    app.apply_drag((f.x + 4 * fw + 2 * CELL_PAD_X, 150), false).unwrap();
    let f = app.fence(1).unwrap().clone();
    assert_eq!(f.w, 4 * fw + 2 * CELL_PAD_X);
    assert_eq!(app.cols_for(&f), 4);
}

#[test]
fn resize_height_snaps_to_rows_and_never_below_icon_rows() {
    let mut app = app_with(vec![fence(1, 100, 100, 388, 264, 4)]);
    let fw = app.fence_cell_w;
    let fh = app.fence_cell_h;
    let one_row = TITLE_H + CELL_PAD_TOP + fh + CELL_PAD_BOTTOM;
    let two_rows = TITLE_H + CELL_PAD_TOP + 2 * fh + CELL_PAD_BOTTOM;
    app.begin_drag(1, DragKind::Resize(EDGE_B), (200, 364));
    // 往下压高度：4 个图标 4 列只需 1 行，高度按整行步进落到 1 行
    app.apply_drag((200, 180), false).unwrap();
    let f = app.fence(1).unwrap().clone();
    assert_eq!(f.h, one_row);
    // 宽度变窄到 2 列（拖到磁吸值附近 6px 内才吸附）：2 行所需高度必须把高度顶回去，不能截断第二行
    app.begin_drag(1, DragKind::Resize(EDGE_R), (f.x + f.w, 180));
    app.apply_drag((f.x + 2 * fw + 2 * CELL_PAD_X - 6, 180), false).unwrap();
    let f = app.fence(1).unwrap().clone();
    assert_eq!(f.w, 2 * fw + 2 * CELL_PAD_X);
    assert_eq!(app.cols_for(&f), 2);
    assert_eq!(f.h, two_rows);
}

#[test]
fn resize_stops_width_when_wrapped_rows_cannot_fit_before_neighbor() {
    // 上方 4 个图标 4 列；下方 22px 处有邻居，只够 1 行高度
    let mut app = app_with(vec![
        fence(1, 100, 100, 388, 149, 4),
        fence(2, 100, 271, 300, 200, 0),
    ]);
    app.begin_drag(1, DragKind::Resize(EDGE_R), (488, 150));
    app.apply_drag((400, 150), false).unwrap();
    let f = app.fence(1).unwrap().clone();
    let other = app.fence(2).unwrap().clone();
    // 高度长不到第二行 → 宽度回退到 4 列，且绝不压住下面的围栏
    assert_eq!(app.cols_for(&f), 4);
    assert!(!layout::overlaps((f.x, f.y, f.w, f.h), (other.x, other.y, other.w, other.h)));
    assert!(f.h >= TITLE_H + CELL_PAD_TOP + app.fence_cell_h + CELL_PAD_BOTTOM);
}

#[test]
fn grid_is_horizontally_symmetric_by_visual_icon_width() {
    let mut app = app_with(vec![fence(1, 100, 100, 5 * 91 + 2 * CELL_PAD_X, 240, 6)]);
    app.cell_w = 76;
    app.cell_h = 100;
    app.fence_cell_w = 91;
    app.fence_cell_h = 91;
    let f = app.fence(1).unwrap().clone();
    let first = app.icon_cell_positions(&f)[0].0 - f.x;
    let last = first + 4 * app.fence_cell_w;
    let vw = app.icon_visual_w();
    // 可视范围中心在项坐标 + icon_center_offset（100% DPI +24），不是项坐标本身
    let cx = crate::app::appearance::icon_center_offset(vw);
    let left = first + cx - vw / 2;
    let right = f.w - (last + cx + vw - vw / 2);
    assert!((right - left).abs() <= 1, "left={left} right={right}");
    // 显式钉住视觉留白相等（旧实现按项坐标起算，右边比左边多 vw/2-cx = 6px）
    assert_eq!((left, right), (27, 28));
}

#[test]
fn resize_follows_cursor_until_close_to_magnet_step() {
    let mut app = app_with(vec![fence(1, 100, 100, 388, 264, 4)]);
    let fw = app.fence_cell_w;
    let fh = app.fence_cell_h;
    let row_h = TITLE_H + CELL_PAD_TOP + fh + CELL_PAD_BOTTOM;
    // 高度：远离行磁吸值时跟手
    app.begin_drag(1, DragKind::Resize(EDGE_B), (200, 364));
    app.apply_drag((200, 100 + row_h + 30), false).unwrap();
    let f = app.fence(1).unwrap().clone();
    assert_eq!(f.h, row_h + 30);
    // 靠近行磁吸值时吸到整行
    app.begin_drag(1, DragKind::Resize(EDGE_B), (200, f.y + f.h));
    app.apply_drag((200, 100 + row_h + 4), false).unwrap();
    let f = app.fence(1).unwrap().clone();
    assert_eq!(f.h, row_h);
    // 宽度：离整列磁吸值较远时跟手，不强制跳到列步进
    app.begin_drag(1, DragKind::Resize(EDGE_R), (f.x + f.w, 150));
    app.apply_drag((100 + 3 * fw + 2 * CELL_PAD_X + 30, 150), false).unwrap();
    let f = app.fence(1).unwrap().clone();
    assert_eq!(f.w, 3 * fw + 2 * CELL_PAD_X + 30);
    // 拖到磁吸值附近（阈值内）：吸附到整列
    app.begin_drag(1, DragKind::Resize(EDGE_R), (f.x + f.w, 150));
    app.apply_drag((100 + 3 * fw + 2 * CELL_PAD_X + 4, 150), false).unwrap();
    let f = app.fence(1).unwrap().clone();
    assert_eq!(f.w, 3 * fw + 2 * CELL_PAD_X);
}

#[test]
fn resize_magnet_latches_and_catches_fast_crossing() {
    let mut app = app_with(vec![fence(1, 100, 100, 388, 264, 4)]);
    let fw = app.fence_cell_w;
    let col = |n: i32| n * fw + 2 * CELL_PAD_X;
    // 离磁吸值 40px：跟手
    app.begin_drag(1, DragKind::Resize(EDGE_R), (100 + 388, 150));
    app.apply_drag((100 + col(3) + 40, 150), false).unwrap();
    assert_eq!(app.fence(1).unwrap().w, col(3) + 40);
    // 靠近到 20px（捕获半径内）：吸到 3 列并锁定
    app.apply_drag((100 + col(3) + 20, 150), false).unwrap();
    assert_eq!(app.fence(1).unwrap().w, col(3));
    // 锁定后在保持半径内（偏 30px）仍吸住，不会在临界点来回抖
    let _ = app.apply_drag((100 + col(3) + 30, 150), false);
    assert_eq!(app.fence(1).unwrap().w, col(3));
    // 超过保持半径（约 0.45 步进）：松开跟手
    app.apply_drag((100 + col(3) + 50, 150), false).unwrap();
    assert_eq!(app.fence(1).unwrap().w, col(3) + 50);
    // 快速拖动一帧跨过 4 列磁吸值且落点已在捕获半径外：仍按跨过吸到 4 列
    app.apply_drag((100 + col(4) + 35, 150), false).unwrap();
    assert_eq!(app.fence(1).unwrap().w, col(4));
}

#[test]
fn secondary_left_monitor_drag_is_clamped_to_its_own_work() {
    let mut app = app_with(vec![fence(1, -500, 100, 300, 200, 0)]);
    app.monitors = dual_left_monitors();
    app.work_area = (0, 0, 1920, 1040);
    // 围栏位于左侧副屏（负坐标）；App::new 按真机显示器校正过，这里还原测试起点
    app.cfg.fences[0].x = -500;
    app.cfg.fences[0].y = 100;
    // 光标始终留在副屏内向左下拖：钳在副屏 work [-1920, 0] x [0, 1040]，绝不被拽回主屏
    app.begin_drag(1, DragKind::Move, (-350, 150));
    app.apply_drag((-1730, 990), false).unwrap();
    let f = app.fence(1).unwrap().clone();
    assert_eq!((f.x, f.y), (-1880, 840));
    // 在副屏上向右推：右边界是副屏 work 右边 0（不是主屏 1920）
    app.begin_drag(1, DragKind::Move, (f.x + 150, f.y + 50));
    app.apply_drag((f.x + 150 + 1580, f.y + 50), false).unwrap();
    let f = app.fence(1).unwrap().clone();
    assert_eq!(f.x, -300);
    assert_eq!(f.x + f.w, 0);
    // 缩放右边缘时即使光标划到主屏上，仍按缩放起始围栏所在副屏 work 钳制
    // （先把面板左移留出可拉宽空间，避免起点已在边界上导致尺寸不变）
    app.cfg.fences[0].x = -600;
    app.begin_drag(1, DragKind::Resize(EDGE_R), (-300, f.y + 40));
    app.apply_drag((500, f.y + 40), true).unwrap();
    let f = app.fence(1).unwrap().clone();
    assert_eq!(f.x, -600);
    assert_eq!(f.x + f.w, 0);
}

#[test]
fn locked_fence_rejects_drag_and_resize_but_stays_hit_testable() {
    let mut app = app_with(vec![
        fence(1, 100, 100, 388, 264, 4),
        fence(2, 600, 100, 388, 264, 4),
    ]);
    app.cfg.fences[0].locked = true;
    // 命中测试不受锁定影响：仍返回 Title / Body / Resize，右键菜单（含解锁入口）才能弹出
    assert_eq!(app.hit_test((150, 110)).map(|(id, k)| (id, k == HitKind::Title)), Some((1, true)));
    assert_eq!(app.hit_test((150, 300)).map(|(id, k)| (id, k == HitKind::Body)), Some((1, true)));
    assert!(matches!(app.hit_test((102, 150)), Some((1, HitKind::Resize(_)))));
    // 锁定围栏 begin_drag 直接不生效（移动与缩放都一样）
    let before = (app.cfg.fences[0].x, app.cfg.fences[0].y, app.cfg.fences[0].w, app.cfg.fences[0].h);
    app.begin_drag(1, DragKind::Move, (150, 110));
    assert!(app.drag.is_none());
    app.begin_drag(1, DragKind::Resize(EDGE_R), (488, 150));
    assert!(app.drag.is_none());
    // 拖动中途目标围栏被锁定（竞态）：apply_drag 也不改动几何并结束拖动
    app.begin_drag(2, DragKind::Move, (700, 110));
    assert!(app.drag.is_some());
    app.drag.as_mut().unwrap().fence_id = 1;
    assert!(app.apply_drag((400, 400), false).is_none());
    assert!(app.drag.is_none());
    assert_eq!((app.cfg.fences[0].x, app.cfg.fences[0].y, app.cfg.fences[0].w, app.cfg.fences[0].h), before);
    // 单栏锁定不影响其他未锁围栏：2 号仍可正常拖动
    app.begin_drag(2, DragKind::Move, (700, 110));
    assert!(app.apply_drag((760, 180), false).is_some());
    let f2 = app.fence(2).unwrap().clone();
    assert_eq!((f2.x, f2.y), (660, 170));
}

#[test]
fn spacing_scale_scales_grid_step_and_titlebar_pos_moves_content() {
    let mut app = app_with(vec![fence(1, 100, 100, 388, 264, 4)]);
    let f = app.fence(1).unwrap().clone();
    // spacing_scale = 1.0：有效步进等于基础步进，保持既有几何
    assert_eq!(app.cell_for(&f), (app.fence_cell_w, app.fence_cell_h));
    let p0 = app.icon_cell_positions(&f);
    assert_eq!(app.cols_for(&f), 4);
    // 1.2x：列距按有效步进放大，4 列放不下 → 自动变 3 列
    app.cfg.fences[0].spacing_scale = 1.2;
    let f = app.fence(1).unwrap().clone();
    let scaled = app.cell_for(&f);
    assert_eq!(scaled.0, (app.fence_cell_w as f32 * 1.2).round() as i32);
    assert_eq!(scaled.1, (app.fence_cell_h as f32 * 1.2).round() as i32);
    assert_eq!(app.cols_for(&f), 3);
    let p1 = app.icon_cell_positions(&f);
    assert_eq!(p1[1].0 - p1[0].0, scaled.0);
    assert_eq!(p1[0].1, p0[0].1);
    // 0.6x 时步进不低于 40
    app.cfg.fences[0].spacing_scale = 0.6;
    let f = app.fence(1).unwrap().clone();
    let small = app.cell_for(&f);
    assert!(small.0 >= 40 && small.1 >= 40);
    // 标题栏位置：普通围栏默认在顶部（内容区让出 TITLE_H）；强制底部后内容从 0 开始、标题命中移到底部
    app.cfg.fences[0].spacing_scale = 1.0;
    assert_eq!(f.content_top_offset(), TITLE_H);
    assert!(!f.titlebar_at_bottom());
    app.cfg.fences[0].title_pos = crate::config::TitlebarPos::Bottom;
    let f = app.fence(1).unwrap().clone();
    assert!(f.titlebar_at_bottom());
    assert_eq!(f.content_top_offset(), 0);
    // 内容区顶部现在是图标格子（y 110..201），格子外 (150,215) 是面板空白区 Body
    assert_eq!(app.hit_test((150, 215)).map(|(id, k)| (id, k == HitKind::Body)), Some((1, true)));
    assert_eq!(app.hit_test((150, 100 + 264 - 10)).map(|(id, k)| (id, k == HitKind::Title)), Some((1, true)));
}

#[test]
fn monitor_change_clamps_each_fence_to_its_own_monitor_work() {
    let mut app = app_with(vec![
        fence(1, -1500, 100, 300, 200, 0),
        fence(2, 100, 100, 300, 200, 0),
    ]);
    // App::new 按真机显示器校正过，这里还原到左置副屏 + 主屏的测试起点
    app.cfg.fences[0].x = -1500;
    app.cfg.fences[0].y = 100;
    app.cfg.fences[1].x = 100;
    app.cfg.fences[1].y = 100;
    let env = ScreenEnv { screen: (1920, 1080), work_area: (0, 0, 1920, 1040), monitors: dual_left_monitors() };
    let changed = app.on_monitors_changed(env);
    assert!(changed.is_empty(), "已在各自屏工作区内的围栏不应被移动: {changed:?}");
    assert_eq!((app.cfg.fences[0].x, app.cfg.fences[0].y), (-1500, 100));
    assert_eq!((app.cfg.fences[1].x, app.cfg.fences[1].y), (100, 100));
    // 矩形仍与副屏相交、但底部越出副屏 work（1040）：按副屏工作区拉回到 1040-200
    app.cfg.fences[0].x = -1900;
    app.cfg.fences[0].y = 1000;
    let env = ScreenEnv { screen: (1920, 1080), work_area: (0, 0, 1920, 1040), monitors: dual_left_monitors() };
    let changed = app.on_monitors_changed(env);
    assert!(changed.contains(&1));
    assert_eq!((app.cfg.fences[0].x, app.cfg.fences[0].y), (-1900, 840));
    assert_eq!((app.cfg.fences[1].x, app.cfg.fences[1].y), (100, 100));
}

/// 标题文字命中矩形与绘制度量共享：水平居中于标题带、不侵入两端悬停控件区
#[test]
fn title_text_hit_rect_is_centered_in_title_band() {
    let app = app_with(vec![fence(1, 100, 100, 388, 264, 0)]);
    let f = app.fence(1).unwrap();
    let (rx, ry, rw, rh) = crate::paint::title_text_hit_rect(f, app.visible_h(f))
        .expect("真实标题应有文字命中区");
    assert_eq!((ry, rh), (0, TITLE_H));
    assert!(rw > 0);
    // 文字矩形中心与围栏中线对齐（像素取整容差 1px）
    assert!((rx * 2 + rw - f.w).abs() <= 1, "rx={rx} rw={rw} fw={}", f.w);
    assert!(rx >= TITLE_CTRL_W);
    assert!(rx + rw <= f.w - TITLE_CTRL_W);
}

/// 标题文字区 = TitleText（改名不拖），同一条标题带的空白区 / 控件区 = Title（拖动）
#[test]
fn title_text_click_hits_title_text_while_blank_title_area_is_title() {
    let app = app_with(vec![fence(1, 100, 100, 388, 264, 0)]);
    let f = app.fence(1).unwrap();
    let (rx, _, rw, _) = crate::paint::title_text_hit_rect(f, app.visible_h(f)).unwrap();
    let text_pt = (f.x + rx + rw / 2, f.y + TITLE_H / 2);
    assert_eq!(app.hit_test(text_pt), Some((1, HitKind::TitleText)));
    let blank = (f.x + TITLE_CTRL_W + 4, f.y + TITLE_H / 2);
    assert!(blank.0 < f.x + rx, "测试前提：空白点应位于文字矩形左侧");
    assert_eq!(app.hit_test(blank), Some((1, HitKind::Title)));
    // 右端空白与左端悬停控件区都保持 Title，菜单 / 关闭控件命中不被文字区破坏
    assert_eq!(app.hit_test((f.x + f.w - TITLE_CTRL_W - 4, f.y + TITLE_H / 2)), Some((1, HitKind::Title)));
    assert_eq!(app.hit_test((f.x + 10, f.y + TITLE_H / 2)), Some((1, HitKind::Title)));
}

/// 折叠态只剩标题条：同样区分文字区（改名）与空白区（拖动）
#[test]
fn collapsed_fence_distinguishes_title_text_and_blank_area() {
    let mut app = app_with(vec![fence(1, 100, 100, 388, 264, 2)]);
    app.cfg.fences[0].collapsed = true;
    let f = app.fence(1).unwrap().clone();
    assert_eq!(app.visible_h(&f), TITLE_H);
    let (rx, ry, rw, rh) = crate::paint::title_text_hit_rect(&f, app.visible_h(&f)).unwrap();
    assert_eq!((ry, rh), (0, TITLE_H));
    let text_pt = (f.x + rx + rw / 2, f.y + ry + rh / 2);
    assert_eq!(app.hit_test(text_pt), Some((1, HitKind::TitleText)));
    assert_eq!(app.hit_test((f.x + TITLE_CTRL_W + 4, f.y + TITLE_H / 2)), Some((1, HitKind::Title)));
}

/// 空标题（仅绘制占位名）不算可点文字区；标题栏在底部时文字命中区跟随移到底部标题带
#[test]
fn empty_title_is_not_title_text_and_bottom_titlebar_uses_bottom_band() {
    let mut app = app_with(vec![
        fence(1, 100, 100, 388, 264, 0),
        fence(2, 100, 400, 388, 264, 0),
    ]);
    app.cfg.fences[0].title = "   ".into();
    let f0 = app.fence(1).unwrap().clone();
    assert!(crate::paint::title_text_hit_rect(&f0, app.visible_h(&f0)).is_none());
    assert_eq!(app.hit_test((f0.x + f0.w / 2, f0.y + TITLE_H / 2)), Some((1, HitKind::Title)));

    app.cfg.fences[1].title_pos = crate::config::TitlebarPos::Bottom;
    let f1 = app.fence(2).unwrap().clone();
    let (rx, ry, rw, rh) = crate::paint::title_text_hit_rect(&f1, app.visible_h(&f1)).unwrap();
    assert_eq!((ry, rh), (f1.h - TITLE_H, TITLE_H));
    let text_pt = (f1.x + rx + rw / 2, f1.y + ry + rh / 2);
    assert_eq!(app.hit_test(text_pt), Some((2, HitKind::TitleText)));
    assert_eq!(app.hit_test((f1.x + TITLE_CTRL_W + 4, f1.y + ry + rh / 2)), Some((2, HitKind::Title)));
    assert_eq!(app.hit_test((f1.x + f1.w / 2, f1.y + TITLE_H / 2)), Some((2, HitKind::Body)));
}

/// 标题栏在底部（贴顶 / 强制底部）时底边仍可拖拽调高度：底边 8px = Resize(EDGE_B)，
/// 标题文字区上半部仍单击改名、标题空白上半部仍可拖动；折叠态只剩标题条不触发底边缩放
#[test]
fn bottom_titlebar_bottom_edge_resizes_fence_height() {
    let mut app = app_with(vec![fence(1, 100, 100, 388, 264, 4)]);
    app.cfg.fences[0].title_pos = crate::config::TitlebarPos::Bottom;
    let f = app.fence(1).unwrap().clone();
    let cx = f.x + f.w / 2;
    let bottom = (cx, f.y + f.h - 4);
    // 底边 8px 内 → 底边缩放；紧贴底边 1px 同样命中
    assert_eq!(app.hit_test(bottom), Some((1, HitKind::Resize(EDGE_B))));
    assert_eq!(app.hit_test((cx, f.y + f.h - 1)), Some((1, HitKind::Resize(EDGE_B))));
    // 往上离开底边热区 → 回到标题文字 / 标题空白命中
    assert_eq!(
        app.hit_test((cx, f.y + f.h - RESIZE_BORDER - 1)),
        Some((1, HitKind::TitleText))
    );
    assert_eq!(
        app.hit_test((f.x + TITLE_CTRL_W + 4, f.y + f.h - TITLE_H / 2)),
        Some((1, HitKind::Title))
    );
    // 折叠态（只剩标题条）：整条都是标题拖动，不做底边缩放
    app.cfg.fences[0].collapsed = true;
    assert_eq!(
        app.hit_test((f.x + TITLE_CTRL_W + 4, f.y + TITLE_H - 2)),
        Some((1, HitKind::Title))
    );
    // 展开后从底边起拖下拉：高度变大、顶边不动（仍贴顶）
    app.cfg.fences[0].collapsed = false;
    app.begin_drag(1, DragKind::Resize(EDGE_B), bottom);
    app.apply_drag((bottom.0, bottom.1 + 60), false);
    let f2 = app.fence(1).unwrap().clone();
    assert_eq!(f2.y, f.y, "底边缩放不应移动顶边");
    assert!(f2.h > f.h, "底边下拉应撑高：{} -> {}", f.h, f2.h);
}

/// 落点卡片 @100% DPI（桌面步进 76、围栏格 91）：对齐 Explorer 项选框——
/// 宽 76 高 89，中心水平落在项坐标 + 24（48px 图标盒中心），垂直落在格中心
#[test]
fn drop_card_matches_explorer_item_box() {
    assert_eq!(crate::app::appearance::icon_visual_w(76), 60);
    assert_eq!(crate::app::appearance::icon_center_offset(60), 24);
    assert_eq!(drop_card_rect(209, 101, 91, 91, 60), (209 - 14, 102, 76, 89));
    // 中心 = (项坐标+24, 格中心)
    let (x, y, w, h) = drop_card_rect(209, 101, 91, 91, 60);
    assert_eq!((x + w / 2, y + h / 2), (209 + 24, 101 + 91 / 2));
}

/// 落点高亮卡片与 icon_cell_positions 同一套网格：指针落在格内时返回该格内的图标卡片
/// （围绕图标本体盒中心居中、左右留白对称）；网格留白 / 图标下方的内容区空白夹到指针
/// 所在行列的合法格（越界夹到最后一格）
#[test]
fn drop_hover_matches_icon_cells_and_clamps_to_grid() {
    let app = app_with(vec![fence(1, 100, 100, 324, 400, 5)]);
    let f = app.fence(1).unwrap().clone();
    let (cw, ch) = app.cell_for(&f);
    let cols = app.cols_for(&f);
    assert_eq!(cols, 3, "5 icons in 3 cols => 2 rows");
    let cells = app.icon_cell_positions(&f);
    let vw = app.icon_visual_w();
    let card = |k: usize| drop_card_rect(cells[k].0, cells[k].1, cw, ch, vw);
    for (k, &(cx, cy)) in cells.iter().enumerate() {
        let h = app.drop_hover_at(cx + cw / 2, cy + ch / 2).expect("格子中心应命中原格");
        assert_eq!(h.fence_id, 1);
        assert_eq!(h.index, k as i32);
        assert_eq!(h.rect, card(k));
        // 卡片以图标本体中心居中共左右留白对称，高度盖满整格（不切第二行标签）
        let (x, y, w, hh) = h.rect;
        let icon_cx = cx + crate::app::appearance::icon_center_offset(vw);
        let (left, right) = (icon_cx - x, (x + w) - icon_cx);
        assert!((left - right).abs() <= 1, "卡片左右留白应对称: left={left} right={right}");
        assert_eq!((y, hh), (cy + 1, ch - 2), "卡片垂直居中且盖满整格");
        assert_eq!(h.color, crate::app::appearance::effective_base(&f));
    }
    // 网格左侧留白（仍在围栏内容区）：夹到第 0 列，矩形 = 第 0 格卡片
    let h = app.drop_hover_at(f.x + 2, cells[0].1 + ch / 2).unwrap();
    assert_eq!((h.index, h.rect), (0, card(0)));
    // 网格右侧留白：夹到最后一列（第 2 格）
    let h = app.drop_hover_at(f.x + f.w - 2, cells[0].1 + ch / 2).unwrap();
    assert_eq!((h.index, h.rect), (2, card(2)));
    // 已有图标下方的大片内容区空白：夹到最后一个合法图标格，不返回 None
    let h = app.drop_hover_at(cells[4].0 + cw / 2, f.y + f.h - 20).unwrap();
    assert_eq!((h.index, h.rect), (4, card(4)));
    // 空围栏：给出第 0 格（新图标将落的位置）
    let app2 = app_with(vec![fence(2, 100, 100, 324, 200, 0)]);
    let f2 = app2.fence(2).unwrap().clone();
    let (cw, ch) = app2.cell_for(&f2);
    let gx = app2.grid_left(&f2);
    let h = app2.drop_hover_at(150, 200).unwrap();
    assert_eq!(h.fence_id, 2);
    assert_eq!(h.index, 0);
    assert_eq!(
        h.rect,
        drop_card_rect(gx, 100 + TITLE_H + CELL_PAD_TOP, cw, ch, app2.icon_visual_w())
    );
}

/// 标题带 / 围栏外都不显示落点高亮
#[test]
fn drop_hover_ignores_title_band_and_outside() {
    let app = app_with(vec![fence(1, 100, 100, 324, 300, 4)]);
    // 标题带（顶部 TITLE_H 高）：不显示格子高亮
    assert!(app.drop_hover_at(150, 100 + TITLE_H / 2).is_none());
    assert!(app.drop_hover_at(150, 100 + TITLE_H - 1).is_none());
    // 内容区第一像素开始命中
    assert!(app.drop_hover_at(150, 100 + TITLE_H).is_some());
    // 围栏外：左 / 右 / 上 / 下
    assert!(app.drop_hover_at(99, 200).is_none());
    assert!(app.drop_hover_at(100 + 324, 200).is_none());
    assert!(app.drop_hover_at(150, 99).is_none());
    assert!(app.drop_hover_at(150, 100 + 300).is_none());
}

/// Peek 浮空预览期间速隐状态保持（icons_hidden 仍为 true），但全部围栏临时按正常显示处理
/// （含非排除项），drop_hover / hit_test 等交互逻辑跟着恢复正常
#[test]
fn peek_showing_temporarily_shows_quick_hidden_fences() {
    let mut app = app_with(vec![
        fence(1, 100, 100, 324, 300, 4),
        FenceConfig { exclude_quick_hide: true, ..fence(2, 500, 100, 324, 300, 4) },
    ]);
    let f1 = app.fence(1).unwrap().clone();
    let f2 = app.fence(2).unwrap().clone();
    // 速隐激活：非排除项隐藏，排除项保持可见
    app.icons_hidden = true;
    assert!(app.quick_hide_covering());
    assert!(app.fence_quick_hidden(&f1));
    assert!(!app.fence_quick_hidden(&f2));
    assert!(app.drop_hover_at(150, 200).is_none());
    assert!(app.hit_test((150, 130)).is_none());
    // Peek 浮空预览：速隐状态保持（icons_hidden 仍为 true），但全部围栏按正常显示
    app.peek_showing = true;
    assert!(app.icons_hidden);
    assert!(!app.quick_hide_covering());
    assert!(!app.fence_quick_hidden(&f1));
    assert!(!app.fence_quick_hidden(&f2));
    assert!(app.hit_test((150, 130)).is_some());
    assert!(app.drop_hover_at(150, 200).is_some());
    assert!(app.drop_hover_at(550, 200).is_some());
    // 收起预览回到速隐遮盖：未排除项重新隐藏、排除项照常显示
    app.peek_showing = false;
    assert!(app.quick_hide_covering());
    assert!(app.fence_quick_hidden(&f1));
    assert!(!app.fence_quick_hidden(&f2));
    assert!(app.drop_hover_at(150, 200).is_none());
    assert!(app.drop_hover_at(550, 200).is_some());
    // 彻底退出速隐：全部恢复显示
    app.icons_hidden = false;
    assert!(!app.quick_hide_covering());
    assert!(!app.fence_quick_hidden(&f1));
    assert!(!app.fence_quick_hidden(&f2));
}

/// 折叠态（只剩标题条）与速隐隐藏的围栏都不高亮；速隐排除项照常高亮
#[test]
fn drop_hover_skips_collapsed_and_quick_hidden_fences() {
    let mut app = app_with(vec![fence(1, 100, 100, 324, 300, 4), fence(2, 500, 100, 324, 300, 4)]);
    assert!(app.drop_hover_at(150, 200).is_some());
    // 折叠态：即使指针落在原图标格位置也不高亮
    app.cfg.fences[0].collapsed = true;
    assert!(app.drop_hover_at(150, 200).is_none());
    app.cfg.fences[0].collapsed = false;
    // 速隐激活：默认全部隐藏
    app.icons_hidden = true;
    assert!(app.drop_hover_at(150, 200).is_none());
    assert!(app.drop_hover_at(550, 200).is_none());
    // 从速隐排除的围栏保持可见：高亮正常
    app.cfg.fences[1].exclude_quick_hide = true;
    assert!(app.drop_hover_at(550, 200).is_some());
    assert!(app.drop_hover_at(150, 200).is_none());
}

/// 标题栏在底部：内容区从面板顶边排（content_top_offset = 0），底部标题带不高亮；
/// 卷帘动画实时高度不够时（只剩标题条）内容区为空 → 无高亮，完全展开后恢复
#[test]
fn drop_hover_bottom_titlebar_offsets_content_and_respects_visible_height() {
    let mut app = app_with(vec![fence(1, 100, 100, 324, 300, 2)]);
    app.cfg.fences[0].title_pos = crate::config::TitlebarPos::Bottom;
    let f = app.fence(1).unwrap().clone();
    assert!(f.titlebar_at_bottom());
    assert_eq!(f.content_top_offset(), 0);
    let (cw, ch) = app.cell_for(&f);
    let cells = app.icon_cell_positions(&f);
    assert_eq!(cells[0].1, f.y + CELL_PAD_TOP, "底部标题栏时首行格子紧贴面板顶部留白");
    let h = app.drop_hover_at(cells[0].0 + cw / 2, cells[0].1 + ch / 2).unwrap();
    assert_eq!(h.rect, drop_card_rect(cells[0].0, cells[0].1, cw, ch, app.icon_visual_w()));
    // 底部标题带（面板最下方 TITLE_H）不高亮；标题带上方 1px 仍是内容区
    assert!(app.drop_hover_at(f.x + f.w / 2, f.y + f.h - TITLE_H / 2).is_none());
    assert!(app.drop_hover_at(f.x + f.w / 2, f.y + f.h - TITLE_H - 1).is_some());
    // 卷帘动画：刚展开（vis_h = TITLE_H）内容区为空 → None；完全展开后恢复
    let now = std::time::Instant::now();
    app.rollup_anims.insert(1, RollAnim { from: TITLE_H, to: TITLE_H, start: now, dur_ms: 10_000 });
    assert!(app.drop_hover_at(cells[0].0 + cw / 2, cells[0].1 + 5).is_none());
    app.rollup_anims.insert(1, RollAnim { from: f.h, to: f.h, start: now, dur_ms: 10_000 });
    assert!(app.drop_hover_at(cells[0].0 + cw / 2, cells[0].1 + 5).is_some());
}

/// 溢出滚动偏移 scroll_row 按整行移动网格：同一屏幕位置高亮到下一行图标，
/// 目标格矩形仍贴在当前可见位置（不跑到围栏外）；scroll_row 与图标布局共用同一套
/// `clamp_scroll_row` 夹紧（超出 max_scroll 不会错位，放得下的围栏滚动行恒为 0）
#[test]
fn drop_hover_applies_scroll_row_offset() {
    // 9 颗 3 列 3 行、高 300 只放得下 2 行 → 可滚动 1 行
    let mut app = app_with(vec![fence(1, 100, 100, 324, 300, 9)]);
    let f = app.fence(1).unwrap().clone();
    let (cw, ch) = app.cell_for(&f);
    let vw = app.icon_visual_w();
    let cols = app.cols_for(&f);
    assert_eq!(cols, 3);
    let gx = app.grid_left(&f);
    let top = f.y + f.content_top_offset() + CELL_PAD_TOP;
    let cells = app.icon_cell_positions(&f);
    // 未滚动：第一可见行是图标 0..2
    let probe_x = cells[1].0 + cw / 2;
    let probe_y = cells[1].1 + ch / 2;
    let card1 = drop_card_rect(cells[1].0, cells[1].1, cw, ch, vw);
    let h0 = app.drop_hover_at(probe_x, probe_y).unwrap();
    assert_eq!((h0.index, h0.rect), (1, card1));
    // 滚动 1 行：同一屏幕位置高亮图标 4（第 1 行第 1 列），矩形位置不变
    app.cfg.fences[0].scroll_row = 1;
    let h1 = app.drop_hover_at(probe_x, probe_y).unwrap();
    assert_eq!(h1.index, 1 + cols);
    assert_eq!(h1.rect, card1);
    // 越界 scroll_row（99）夹紧到 max_scroll=1，不能继续上移错位
    app.cfg.fences[0].scroll_row = 99;
    let h99 = app.drop_hover_at(probe_x, probe_y).unwrap();
    assert_eq!((h99.index, h99.rect), (h1.index, h1.rect));
    // 最后一行最右格（图标 8）落在可见区第 2 行第 3 列
    let cell8 = (gx + 2 * cw, top + ch);
    let h8 = app
        .drop_hover_at(cell8.0 + cw / 2, cell8.1 + ch / 2)
        .unwrap();
    assert_eq!(h8.index, 8);
    assert_eq!(h8.rect, drop_card_rect(cell8.0, cell8.1, cw, ch, vw));
    // 目标格始终在可见内容区内，不越出面板
    let f = app.fence(1).unwrap().clone();
    let h = app.drop_hover_at(f.x + 5, f.y + TITLE_H + 5).unwrap();
    assert!(h.rect.1 >= f.y + TITLE_H && h.rect.1 + h.rect.3 <= f.y + f.h);
    // 放得下的围栏（高 340，3 行全放得下）：scroll_row 无论多大都不该错位高亮
    let mut fits = app_with(vec![fence(1, 100, 100, 324, 340, 9)]);
    fits.cfg.fences[0].scroll_row = 99;
    let ff = fits.fence(1).unwrap().clone();
    let fc = fits.icon_cell_positions(&ff);
    let probe = (fc[1].0 + cw / 2, fc[1].1 + ch / 2);
    let hf = fits.drop_hover_at(probe.0, probe.1).unwrap();
    assert_eq!(hf.index, 1);
}

/// 重叠围栏取最上层（后加入）的；上层折叠后回落到下层；spacing_scale 改变步进与列数时
/// 高亮格仍等于图标落位格
#[test]
fn drop_hover_prefers_topmost_fence_and_follows_spacing_scale() {
    let mut app = app_with(vec![fence(1, 100, 100, 388, 300, 4), fence(2, 100, 100, 388, 300, 4)]);
    // App::new 启动时会把重叠围栏挪开：还原成完全重叠，验证层叠顺序（索引靠后者在上层）
    for f in app.cfg.fences.iter_mut() {
        f.x = 100;
        f.y = 100;
    }
    let f2 = app.fence(2).unwrap().clone();
    let cell = app.icon_cell_positions(&f2)[0];
    assert_eq!(app.drop_hover_at(cell.0 + 5, cell.1 + 5).unwrap().fence_id, 2);
    // 上层折叠（只剩标题条）→ 落到下层围栏的同一格
    app.cfg.fences[1].collapsed = true;
    assert_eq!(app.drop_hover_at(cell.0 + 5, cell.1 + 5).unwrap().fence_id, 1);
    app.cfg.fences[1].collapsed = false;
    // spacing_scale 1.2：步进放大、列数重算，高亮格仍与 icon_cell_positions 一致
    for f in app.cfg.fences.iter_mut() {
        f.spacing_scale = 1.2;
    }
    let f = app.fence(1).unwrap().clone();
    let (cw, ch) = app.cell_for(&f);
    assert_eq!(cw, (app.fence_cell_w as f32 * 1.2).round() as i32);
    let scaled = app.icon_cell_positions(&f);
    let h = app.drop_hover_at(scaled[1].0 + cw / 2, scaled[1].1 + ch / 2).unwrap();
    assert_eq!(h.fence_id, 2);
    assert_eq!(h.rect, drop_card_rect(scaled[1].0, scaled[1].1, cw, ch, app.icon_visual_w()));
}
/// 溢出度量与钳制：可见行按高度扣标题带与上下留白整行取整；放得下时 max_scroll=0；
/// 滚轮向下加行、向上减行，到头夹紧
#[test]
fn scroll_metrics_clamps_rows_and_wheel_steps() {
    // 324×300 / 9 图标 3 列：3 行内容仅放得下 2 行 → 可滚动 1 行
    let f = fence(1, 100, 100, 324, 300, 9);
    let (cols, total_rows, vis_rows, max_scroll) = scroll_metrics(&f, 91, 91);
    assert_eq!((cols, total_rows, vis_rows, max_scroll), (3, 3, 2, 1));
    assert_eq!(clamp_scroll_row(-5, total_rows, vis_rows), 0);
    assert_eq!(clamp_scroll_row(9, total_rows, vis_rows), 1);
    assert_eq!(clamp_scroll_row(1, 1, 2), 0);
    assert_eq!(clamp_scroll_row(3, 0, 2), 0);
    // 高度 340 刚好放下 3 行：不再溢出
    let fits = fence(1, 100, 100, 324, 340, 9);
    let (cols, total_rows, vis_rows, max_scroll) = scroll_metrics(&fits, 91, 91);
    assert_eq!((cols, total_rows, vis_rows, max_scroll), (3, 3, 3, 0));
    // 滚轮：delta<0 向下（行号增大），delta>0 向上（行号减小）
    assert_eq!(scroll_for_wheel(0, -120, total_rows, vis_rows), 0);
    assert_eq!(scroll_for_wheel(0, -120, 3, 2), 1);
    assert_eq!(scroll_for_wheel(1, -120, 3, 2), 1);
    assert_eq!(scroll_for_wheel(1, 120, 3, 2), 0);
    assert_eq!(scroll_for_wheel(0, 120, 3, 2), 0);
    // 高精度滚轮小增量也至少滚 1 行；一次多刻度滚多行但夹紧
    assert_eq!(scroll_for_wheel(0, -30, 5, 2), 1);
    assert_eq!(scroll_for_wheel(0, -360, 5, 2), 3);
    assert_eq!(scroll_for_wheel(1, -600, 5, 2), 3);
    assert_eq!(scroll_for_wheel(0, 0, 3, 2), 0);
}

/// 滚动后可见行映射到 `row - scroll` 的格子，其余行统一停放到围栏左上角并被标记隐藏；
/// scroll_row 超出范围时按 max_scroll 夹紧，绝不把可见行滚空
#[test]
fn scrolled_rows_show_visible_window_and_park_hidden_rows() {
    let mut app = app_with(vec![fence(1, 100, 100, 324, 300, 9)]);
    let f = app.fence(1).unwrap().clone();
    let (cw, ch) = app.cell_for(&f);
    let gx = app.grid_left(&f);
    let top = f.y + f.content_top_offset() + CELL_PAD_TOP;
    assert_eq!((cw, ch), (91, 91));
    assert_eq!(gx, 146);
    assert_eq!(top, 146);
    // 未滚动：前两行可见（0..6），第三行 6..8 停放到左上角并隐藏
    let cells0 = app.icon_cell_positions(&f);
    for (k, &(x, y)) in cells0.iter().enumerate().take(6) {
        assert_eq!((x, y), (gx + (k as i32 % 3) * cw, top + (k as i32 / 3) * ch));
        assert!(!app.icon_scroll_hidden(&f, &format!("i{k}")));
    }
    for (k, cell) in cells0.iter().enumerate().skip(6).take(3) {
        assert_eq!(*cell, (102, 102), "滚出可见区的图标停放在围栏左上角");
        assert!(app.icon_scroll_hidden(&f, &format!("i{k}")));
    }
    // 滚动 1 行：下标 3..8 上移到可见区，第 0 行停放隐藏
    app.cfg.fences[0].scroll_row = 1;
    let f = app.fence(1).unwrap().clone();
    let cells1 = app.icon_cell_positions(&f);
    for (k, cell) in cells1.iter().enumerate().take(3) {
        assert_eq!(*cell, (102, 102));
        assert!(app.icon_scroll_hidden(&f, &format!("i{k}")));
    }
    for (k, &(x, y)) in cells1.iter().enumerate().skip(3) {
        let k = k as i32;
        assert_eq!((x, y), (gx + (k % 3) * cw, top + (k / 3 - 1) * ch));
        assert!(!app.icon_scroll_hidden(&f, &format!("i{k}")));
    }
    // 超出范围的 scroll_row 夹紧到 max_scroll，与滚动 1 行结果一致
    app.cfg.fences[0].scroll_row = 99;
    let f = app.fence(1).unwrap().clone();
    assert_eq!(app.icon_cell_positions(&f), cells1);
}

/// 所有行放得下时：布局与旧版逐格一致、没有隐藏行、没有额外隐藏矩区
#[test]
fn no_overflow_layout_and_hidden_rects_stay_identical() {
    let app = app_with(vec![fence(1, 100, 100, 324, 400, 5)]);
    let f = app.fence(1).unwrap().clone();
    let (cw, ch) = app.cell_for(&f);
    let gx = app.grid_left(&f);
    let cells = app.icon_cell_positions(&f);
    assert_eq!(cells.len(), 5);
    assert_eq!(scroll_metrics(&f, cw, ch), (3, 2, 3, 0));
    for (k, &(x, y)) in cells.iter().enumerate() {
        let k = k as i32;
        assert_eq!((x, y), (gx + (k % 3) * cw, f.y + TITLE_H + CELL_PAD_TOP + (k / 3) * ch));
        assert!(!app.icon_scroll_hidden(&f, &format!("i{k}")));
    }
    assert!(app.icon_hidden_rects(&f).is_empty());
    // 溢出围栏展开态同样不加卷帘隐藏矩区（隐藏行由 keep 排除 + 面板覆盖，避免误裁可见行）
    let overflow = app_with(vec![fence(2, 100, 100, 324, 300, 9)]);
    let fo = overflow.fence(2).unwrap().clone();
    assert!(overflow.icon_hidden_rects(&fo).is_empty());
}

/// 折叠 / 卷帘的隐藏矩区保持原语义（顶部标题栏裁内容区、底部标题栏裁底部标题带）
#[test]
fn collapsed_rollup_hidden_rects_still_cover_content_band() {
    let mut app = app_with(vec![fence(1, 100, 100, 324, 300, 9), fence(2, 100, 450, 324, 300, 9)]);
    app.cfg.fences[0].collapsed = true;
    app.cfg.fences[1].collapsed = true;
    app.cfg.fences[1].title_pos = crate::config::TitlebarPos::Bottom;
    let f0 = app.fence(1).unwrap().clone();
    let f1 = app.fence(2).unwrap().clone();
    // 9 图标在 324×300 下溢出：折叠时除卷帘隐藏矩区外再追加停放点隐藏矩区（覆盖左上角一列）
    let r0 = app.icon_hidden_rects(&f0);
    let r1 = app.icon_hidden_rects(&f1);
    assert_eq!(r0.len(), 2);
    assert_eq!(r0[0], (100, 100 + TITLE_H, 324, 300 - TITLE_H));
    let (px, py, pw, ph) = r0[1];
    assert_eq!((px, py, ph), (100, 100, 300));
    assert!(pw >= 91 && 100 + pw <= 100 + 324);
    assert_eq!(r1[0], (100, 450, 324, 300));
    // 展开后卷帘隐藏矩区消失，溢出围栏只靠 keep 排除 + 面板覆盖，不再有额外隐藏矩区
    app.cfg.fences[0].collapsed = false;
    app.cfg.fences[1].collapsed = false;
    let f0 = app.fence(1).unwrap().clone();
    let f1 = app.fence(2).unwrap().clone();
    assert!(app.icon_hidden_rects(&f0).is_empty());
    assert!(app.icon_hidden_rects(&f1).is_empty());
}

/// 底部标题栏：滚动后内容从面板顶边（content_top_offset=0）起排，越界 scroll_row 同样夹紧
#[test]
fn bottom_titlebar_scroll_starts_content_at_panel_top() {
    let mut app = app_with(vec![fence(1, 100, 100, 324, 300, 9)]);
    app.cfg.fences[0].title_pos = crate::config::TitlebarPos::Bottom;
    app.cfg.fences[0].scroll_row = 1;
    let f = app.fence(1).unwrap().clone();
    assert!(f.titlebar_at_bottom());
    let (cw, ch) = app.cell_for(&f);
    let gx = app.grid_left(&f);
    let top = f.y + CELL_PAD_TOP;
    let cells = app.icon_cell_positions(&f);
    assert_eq!(cells[3], (gx, top));
    assert_eq!(cells[6], (gx, top + ch));
    assert_eq!(cells[8], (gx + 2 * cw, top + ch));
    for (k, cell) in cells.iter().enumerate().take(3) {
        assert_eq!(*cell, (102, 102));
        assert!(app.icon_scroll_hidden(&f, &format!("i{k}")));
    }
    app.cfg.fences[0].scroll_row = 50;
    let f = app.fence(1).unwrap().clone();
    assert_eq!(app.icon_cell_positions(&f), cells);
}

/// 滚轮命中围栏：只滚动溢出且展开可见的围栏，一次一刻度一行、到头不越界；
/// 放得下 / 折叠 / 拖动围栏期间 / 围栏外都不滚动
#[test]
fn wheel_scroll_at_only_scrolls_overflowing_expanded_visible_fence() {
    let mut app = app_with(vec![fence(1, 100, 100, 324, 400, 5), fence(2, 500, 100, 324, 300, 9)]);
    // 放得下的围栏不滚动
    assert_eq!(app.wheel_scroll_at((200, 200), -120), None);
    assert_eq!(app.cfg.fences[0].scroll_row, 0);
    // 溢出围栏向下滚 1 行
    assert_eq!(app.wheel_scroll_at((600, 200), -120), Some(2));
    assert_eq!(app.cfg.fences[1].scroll_row, 1);
    // 已到底再向下滚：不越界、返回 None（不吞滚轮事件）
    assert_eq!(app.wheel_scroll_at((600, 200), -120), None);
    assert_eq!(app.cfg.fences[1].scroll_row, 1);
    // 向上滚回顶，到顶后再滚也不动
    assert_eq!(app.wheel_scroll_at((600, 200), 120), Some(2));
    assert_eq!(app.cfg.fences[1].scroll_row, 0);
    assert_eq!(app.wheel_scroll_at((600, 200), 120), None);
    // 围栏之间空隙 / 折叠态不滚动
    assert_eq!(app.wheel_scroll_at((450, 200), -120), None);
    app.cfg.fences[1].collapsed = true;
    assert_eq!(app.wheel_scroll_at((600, 200), -120), None);
    app.cfg.fences[1].collapsed = false;
    // 拖动 / 缩放围栏期间不滚动
    app.begin_drag(2, DragKind::Move, (600, 200));
    assert_eq!(app.wheel_scroll_at((600, 200), -120), None);
    assert_eq!(app.cfg.fences[1].scroll_row, 0);
}

/// 着色底板与图标同一套滚动布局：只给当前可见行生成底板，滚出可见区的行不画；
/// 滚动整行后可见行的底板矩形位置不变（只是换成另一批图标）
#[test]
fn tint_plates_follow_scrolled_visible_rows_only() {
    let mut app = app_with(vec![fence(1, 100, 100, 324, 300, 9)]);
    let f = app.fence(1).unwrap().clone();
    let vw = crate::app::appearance::icon_visual_w(75);
    let all = crate::app::appearance::tint_plate_rects(&f, 91, 91, vw);
    // 9 图标 3 列 × 2 可见行：未滚动时只给前 6 颗画底板
    assert_eq!(all.len(), 6);
    let (x0, y0, _, _) = all[0];
    let (x3, y3, _, _) = all[3];
    assert_eq!(x0, x3);
    assert_eq!(y3 - y0, 91);
    assert!(all.iter().all(|&(x, y, w, h)| x >= 0 && y >= 0 && x + w <= f.w && y + h <= f.h));
    app.cfg.fences[0].scroll_row = 1;
    let f = app.fence(1).unwrap().clone();
    let scrolled = crate::app::appearance::tint_plate_rects(&f, 91, 91, vw);
    assert_eq!(scrolled, all);
}

/// 右键分层：图标真实项框内算图标（放行 Explorer 原生图标菜单），
/// 项框外的空白 / 边距算围栏本体（可拖围栏），不能漏给系统桌面菜单；隐藏围栏不命中
#[test]
fn right_click_layers_icon_tight_box_vs_fence_blank_area() {
    let mut app = app_with(vec![fence(1, 100, 100, 324, 300, 1)]);
    let f = app.fence(1).unwrap().clone();
    let (ix, iy) = app.icon_cell_positions(&f)[0];
    let (cw, ch) = app.cell_for(&f);
    app.icon_screen = vec![("i0".to_string(), ix, iy)];
    app.rebuild_icon_screen_index();
    // 图标中心：hit_test 放行给 Explorer（None），紧命中为 true
    let center = (ix + cw / 2, iy + ch / 2);
    assert_eq!(app.hit_test(center), None);
    assert!(app.icon_tight_hit(center.0, center.1));
    // 真实项框内、可视线条外（左侧标签边）：hit_test 仍放行 Explorer，但不算紧命中
    let item_edge = (ix - 10, iy + ch / 2);
    assert_eq!(app.hit_test(item_edge), None);
    assert!(!app.icon_tight_hit(item_edge.0, item_edge.1));
    assert_eq!(app.visible_fence_at(item_edge.0, item_edge.1), Some(1));
    // 项框右侧之外（旧实现把整格 91 宽都当图标）：不再是图标，落回围栏本体
    let blank = (ix + 70, iy + ch / 2);
    assert_eq!(app.hit_test(blank), Some((1, HitKind::Body)));
    assert!(!app.icon_tight_hit(blank.0, blank.1));
    assert_eq!(app.visible_fence_at(blank.0, blank.1), Some(1));
    // 围栏外空白：既不是图标也不是围栏
    assert!(!app.icon_tight_hit(900, 900));
    assert_eq!(app.visible_fence_at(900, 900), None);
    // 速隐遮盖：围栏与所有图标都不参与右键判定
    app.icons_hidden = true;
    assert!(!app.icon_tight_hit(center.0, center.1));
    assert_eq!(app.visible_fence_at(item_edge.0, item_edge.1), None);
    app.icons_hidden = false;
    // 非当前页：围栏与归属图标都不命中
    app.cfg.active_page = 2;
    assert!(!app.icon_tight_hit(center.0, center.1));
    assert_eq!(app.visible_fence_at(item_edge.0, item_edge.1), None);
}

/// 图标项框水平以「位图中心（项坐标 + icon_center_offset）」居中、宽 = 桌面列宽：
/// 自由图标项坐标 (14,2)、桌面格 76×100 时真实格是 [0,76)，不是 [14,90)
#[test]
fn icon_item_hit_box_is_centered_on_icon_center_not_item_left() {
    let mut app = app_with(vec![]);
    app.cell_w = 76;
    app.cell_h = 100;
    app.icon_screen = vec![("a".to_string(), 14, 2)];
    app.rebuild_icon_screen_index();
    assert!(app.icon_hit_cached(0, 50), "真实格左边缘应命中");
    assert!(app.icon_hit_cached(75, 50), "真实格右边缘应命中");
    assert!(!app.icon_hit_cached(76, 50), "下一列起点不属于该图标");
    // 图标本体 60 宽围绕中心 38：8..68
    assert!(app.icon_tight_hit(8, 50));
    assert!(app.icon_tight_hit(67, 50));
    assert!(!app.icon_tight_hit(7, 50));
    assert!(!app.icon_tight_hit(68, 50));
    assert_eq!(app.icon_cached_at(0, 50), Some("a"));
    assert_eq!(app.icon_cached_at(76, 50), None);
    // 归属图标同样用桌面列宽包围图标中心，而不是围栏格步进 91 从项坐标起算
    let mut f = fence(1, 100, 100, 324, 300, 1);
    f.icons = vec!["a".to_string()];
    app.cfg.fences = vec![f.clone()];
    let (ix, iy) = app.icon_cell_positions(&f)[0];
    app.icon_screen = vec![("a".to_string(), ix, iy)];
    app.rebuild_icon_screen_index();
    assert!(app.icon_hit_cached(ix - 14, iy + 10));
    assert!(!app.icon_hit_cached(ix + 62, iy + 10));
    assert_eq!(app.icon_cached_at(ix - 14, iy + 10), Some("a"));
}
