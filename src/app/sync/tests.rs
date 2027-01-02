use super::recycle::{prune_missing_icons, update_recycling};
use super::rename::detect_owned_renames;
use super::slide::{should_slide, split_slide_moves};
use super::*;

fn actual(names: &[&str]) -> Vec<(i32, String, i32, i32)> {
    names.iter().enumerate().map(|(i, n)| (i as i32, n.to_string(), 0, 0)).collect()
}

fn fence_with(icons: &[&str]) -> FenceConfig {
    FenceConfig { id: 1, icons: icons.iter().map(|s| s.to_string()).collect(), ..Default::default() }
}

#[test]
fn prune_missing_icons_ignores_empty_actual_snapshot() {
    let mut fences = vec![fence_with(&["a", "b"])];
    let mut pending = HashSet::new();
    assert!(!prune_missing_icons(&mut fences, &[], &mut pending));
    assert_eq!(fences[0].icons, vec!["a", "b"], "空列表（Explorer 刷新瞬间）绝不能清空归属");
    assert!(pending.is_empty());
}

#[test]
fn prune_missing_icons_requires_two_consecutive_missing_polls() {
    let mut fences = vec![fence_with(&["a", "b"])];
    let mut pending = HashSet::new();
    // 第一拍 b 缺失：先保留归属并登记待确认
    assert!(!prune_missing_icons(&mut fences, &actual(&["a"]), &mut pending));
    assert_eq!(fences[0].icons, vec!["a", "b"]);
    assert!(pending.contains("b"));
    // 第二拍仍缺失：确认删除
    assert!(prune_missing_icons(&mut fences, &actual(&["a"]), &mut pending));
    assert_eq!(fences[0].icons, vec!["a"]);
    assert!(pending.is_empty());
}

#[test]
fn park_moves_apply_directly_while_cell_moves_slide() {
    let actual = vec![
        (0, "a".to_string(), 100, 100),
        (1, "b".to_string(), 300, 300),
    ];
    // a 滑到格子里；b 是溢出隐藏行 → 应直接提交到停放点 (fx+2, fy+2)
    let moves = vec![(0, 140, 120), (1, 502, 302)];
    let (slides, direct) =
        split_slide_moves(&moves, &actual, |x, y| (x, y) == (502, 302), Instant::now(), false);
    assert_eq!(slides.len(), 1);
    assert_eq!((slides[0].idx, slides[0].to), (0, (140, 120)));
    assert_eq!(slides[0].ms, SLIDE_MS, "拖放落位仍是 180ms 即时起步");
    assert_eq!(slides[0].ease, Ease::Cubic);
    assert_eq!(direct, vec![(1, 502, 302)]);
    // 没有可滑行的项（只有停放点）→ 全部直接提交
    let (slides, direct) =
        split_slide_moves(&[(1, 502, 302)], &actual, |x, y| (x, y) == (502, 302), Instant::now(), false);
    assert!(slides.is_empty());
    assert_eq!(direct, vec![(1, 502, 302)]);
    // 已到位的项（delta <= 2）不启动滑行，直接提交
    let (slides, direct) =
        split_slide_moves(&[(0, 101, 101)], &actual, |_, _| false, Instant::now(), false);
    assert!(slides.is_empty());
    assert_eq!(direct, vec![(0, 101, 101)]);
}

#[test]
fn desk_change_slides_stagger_top_to_bottom_with_ease_in_out() {
    let actual = vec![
        (0, "a".to_string(), 100, 300),
        (1, "b".to_string(), 100, 400),
        (2, "c".to_string(), 100, 500),
    ];
    // 同一列三颗各上移一格：目标 y 越靠上越先起步，形成自上而下的波浪
    let moves = vec![(0, 100, 200), (1, 100, 300), (2, 100, 400)];
    let t0 = Instant::now();
    let (slides, direct) = split_slide_moves(&moves, &actual, |_, _| false, t0, true);
    assert!(direct.is_empty());
    assert_eq!(slides.len(), 3);
    let by_to = |y: i32| slides.iter().find(|s| s.to.1 == y).unwrap();
    assert_eq!(by_to(200).start, t0);
    assert_eq!(by_to(300).start, t0 + std::time::Duration::from_millis(20));
    assert_eq!(by_to(400).start, t0 + std::time::Duration::from_millis(40));
    for s in &slides {
        assert_eq!(s.ease, Ease::InOutCubic);
        assert_eq!(s.ms, auto_sort_ms(100.0));
        assert_eq!(s.current(t0), s.from, "错峰未起步时不应提前移动");
    }
}

#[test]
fn should_slide_covers_drop_and_desk_change_but_not_startup_or_sort() {
    let hook = true;
    assert!(!should_slide(true, false, false, false, hook), "启动接管必须瞬移");
    assert!(!should_slide(false, false, false, false, hook), "普通轮询不触发补间");
    assert!(!should_slide(false, true, false, true, hook), "原生排序时不能自己补间");
    assert!(!should_slide(false, false, true, false, false), "钩子不可用时降级瞬移");
    assert!(should_slide(false, true, false, false, hook), "拖放落位走补间");
    assert!(should_slide(false, false, true, false, hook), "桌面增删补位走补间");
}

#[test]
fn detect_owned_renames_requires_same_item_and_position() {
    let fences = vec![fence_with(&["旧名"])];
    let indices: HashMap<String, i32> = [("旧名".to_string(), 4)].into_iter().collect();
    let expected: HashMap<String, (i32, i32)> = [("旧名".to_string(), (100, 200))].into_iter().collect();
    // 同一 ListView 项、位置未变、名字是新的 → 认定为围栏内改名
    let renamed = vec![
        (4, "新名".to_string(), 101, 200),
        (2, "别的图标".to_string(), 0, 0),
    ];
    assert_eq!(
        detect_owned_renames(&fences, &indices, &expected, &renamed),
        vec![("旧名".to_string(), "新名".to_string())]
    );
    // 索引变了（不是同一项）→ 不认
    let other_idx = vec![(9, "新名".to_string(), 100, 200)];
    assert!(detect_owned_renames(&fences, &indices, &expected, &other_idx).is_empty());
    // 位置变了（图标已被挪走）→ 不认
    let moved = vec![(4, "新名".to_string(), 500, 500)];
    assert!(detect_owned_renames(&fences, &indices, &expected, &moved).is_empty());
    // 旧名还在桌面上（没改名）→ 不认
    let still = vec![(4, "旧名".to_string(), 100, 200), (5, "新名".to_string(), 100, 200)];
    assert!(detect_owned_renames(&fences, &indices, &expected, &still).is_empty());
    // 新名字原本就是已知自由图标 → 不当作改名
    let mut exp2 = expected.clone();
    exp2.insert("新名".to_string(), (0, 0));
    let known_free = vec![(4, "新名".to_string(), 100, 200)];
    assert!(detect_owned_renames(&fences, &indices, &exp2, &known_free).is_empty());
}

#[test]
fn prune_missing_icons_clears_pending_when_icon_reappears() {
    let mut fences = vec![fence_with(&["a", "b"])];
    let mut pending = HashSet::new();
    assert!(!prune_missing_icons(&mut fences, &actual(&["a"]), &mut pending));
    assert!(pending.contains("b"));
    // 下一拍又读到了 b（上一拍只是瞬时残缺）：归属保留、待确认清空
    assert!(!prune_missing_icons(&mut fences, &actual(&["a", "b"]), &mut pending));
    assert_eq!(fences[0].icons, vec!["a", "b"]);
    assert!(pending.is_empty());
}

#[test]
fn expired_recycle_wait_triggers_immediate_sync() {
    let mut a = App::new(
        Config::default(),
        std::path::PathBuf::new(),
        None,
        None,
        crate::app::test_util::test_env(),
    );
    let now = Instant::now();
    a.recycling.insert("b".to_string(), now + std::time::Duration::from_secs(4));
    assert!(!a.recycling_due(now), "等待期内不触发起始同步");
    assert!(!a.owned_probe_inputs().0, "等待期内预检不应强制全量");
    // 超时仍在：视为删除被取消，预检必须立即升级为全量同步把它放回归位
    let later = now + std::time::Duration::from_secs(5);
    assert!(a.recycling_due(later));
    a.recycling.insert("b".to_string(), now); // 已到期
    assert!(a.owned_probe_inputs().0, "等待到期后预检应带 immediate 强制全量");
}

#[test]
fn recycle_watch_waits_for_two_beat_missing_confirmation() {
    let mut a = App::new(
        Config::default(),
        std::path::PathBuf::new(),
        None,
        None,
        crate::app::test_util::test_env(),
    );
    // 模拟回收站等待收尾中：第一拍缺失只登记 pending（等待名单已先清空）
    a.recycle_watch_pending = true;
    a.ownership_missing.insert("b".to_string());
    a.settle_recycle_watch();
    assert!(!a.take_drop_watch_settled(), "归属还没确认移除时不能提前关观察窗");
    // 第二拍确认移除归属后才算收尾
    a.ownership_missing.clear();
    a.settle_recycle_watch();
    assert!(a.take_drop_watch_settled());
    // 消费后不重复置位
    a.settle_recycle_watch();
    assert!(!a.take_drop_watch_settled());
}

#[test]
fn failed_or_early_sync_does_not_end_recycle_watch() {
    let mut a = App::new(
        Config::default(),
        std::path::PathBuf::new(),
        None,
        None,
        crate::app::test_util::test_env(),
    );
    a.recycle_watch_pending = true;
    let drop = IconDrop {
        names: vec!["x".to_string()],
        point: (0, 0),
        over_desktop: true,
        to_recycle_bin: true,
        target: DropTarget::Live,
    };
    // 没有桌面 / 读回失败（icons=None）的同步不能把观察窗当成已收尾
    a.apply_sync_icons(false, Some(drop), None, None);
    assert!(!a.take_drop_watch_settled());
    assert!(a.recycle_watch_pending, "待收尾标记必须保留，后续成功同步才能收窗");
}

#[test]
fn update_recycling_handles_deleted_cancelled_and_empty_snapshots() {
    let now = Instant::now();
    let until = now + std::time::Duration::from_secs(4);
    let actual = |names: &[&str]| -> Vec<(i32, String, i32, i32)> {
        names.iter().enumerate().map(|(i, n)| (i as i32, n.to_string(), 0, 0)).collect()
    };
    // 仍在桌面上且未到期：保留等待
    let mut r: HashMap<String, Instant> = [("x".to_string(), until)].into_iter().collect();
    assert!(!update_recycling(&mut r, &actual(&["x", "y"]), now));
    assert!(r.contains_key("x"));
    // 删除完成（名字已不在桌面）：移除且不需要补位（由自由名单变化触发）
    assert!(!update_recycling(&mut r, &actual(&["y"]), now));
    assert!(r.is_empty());
    // 超时仍在桌面：移除并要求触发补位
    let mut r: HashMap<String, Instant> = [("x".to_string(), now)].into_iter().collect();
    assert!(update_recycling(&mut r, &actual(&["x"]), now));
    assert!(r.is_empty(), "取消失败的等待项不能残留，否则预检会永远强制全量");
    // 空快照（刷新瞬间残缺读）：未到期的保留，已到期的清掉但不当作取消
    let mut r: HashMap<String, Instant> = [
        ("live".to_string(), until),
        ("expired".to_string(), now),
    ]
    .into_iter()
    .collect();
    assert!(!update_recycling(&mut r, &[], now));
    assert!(r.contains_key("live"));
    assert!(!r.contains_key("expired"), "空快照下已到期项也要清掉，避免预检永久强制全量");
}

#[test]
fn free_icon_target_is_resubmitted_after_explorer_rollback() {
    let mut a = App::new(
        Config::default(),
        std::path::PathBuf::new(),
        None,
        None,
        crate::app::test_util::test_env(),
    );
    let target = (14, 510);
    let old = (999, 391);
    a.expected.insert("EV".to_string(), target);
    a.move_pending.insert(
        "EV".to_string(),
        (target, Instant::now() - std::time::Duration::from_millis(MOVE_GRACE_MS + 50)),
    );
    // 宽限期已过、真实位置被 Explorer 回滚到旧格：重新提交目标并保持目标期望
    let mut moves = Vec::new();
    let pos = a.reconcile_free_position("EV", 5, old.0, old.1, &mut moves);
    assert_eq!(pos, target);
    assert_eq!(a.expected.get("EV"), Some(&target));
    assert_eq!(moves, vec![(5, target.0, target.1)]);
    assert_eq!(a.free_move_tries.get("EV"), Some(&1));
    // 刚重新提交 → 新宽限期内的偏离不重复提交，也不认领旧格
    let mut moves = Vec::new();
    let pos = a.reconcile_free_position("EV", 5, old.0, old.1, &mut moves);
    assert_eq!(pos, target);
    assert!(moves.is_empty(), "宽限期内不重复提交");
    // 真实位置落到目标 → 核验通过，清掉记录
    let mut moves = Vec::new();
    let pos = a.reconcile_free_position("EV", 5, target.0, target.1, &mut moves);
    assert_eq!(pos, target);
    assert!(moves.is_empty());
    assert!(!a.move_pending.contains_key("EV"));
    assert!(!a.free_move_tries.contains_key("EV"));
    // 重试次数用尽仍落不了地：认领真实位置，不再无限拉扯
    a.move_pending.insert(
        "EV".to_string(),
        (target, Instant::now() - std::time::Duration::from_millis(MOVE_GRACE_MS + 50)),
    );
    a.free_move_tries.insert("EV".to_string(), FREE_MOVE_MAX_RETRIES);
    let mut moves = Vec::new();
    let pos = a.reconcile_free_position("EV", 5, old.0, old.1, &mut moves);
    assert_eq!(pos, old);
    assert!(moves.is_empty());
    assert!(!a.move_pending.contains_key("EV"));
}

#[test]
fn probe_inputs_include_expired_free_pending_targets() {
    let mut a = App::new(
        Config::default(),
        std::path::PathBuf::new(),
        None,
        None,
        crate::app::test_util::test_env(),
    );
    a.icon_indices.insert("EV".to_string(), 5);
    a.expected.insert("EV".to_string(), (14, 510));
    // 宽限期内：免费图标已提交但还没到核验时间 → 不查
    a.move_pending.insert("EV".to_string(), ((14, 510), Instant::now()));
    let (_imm, free_pending, _owned) = a.owned_probe_inputs();
    assert!(free_pending.is_empty(), "宽限期内的自由图标不参与预检");
    // 宽限期已过：必须被列入预检清单，真实位置偏离才能发现并重新落位
    a.move_pending.insert(
        "EV".to_string(),
        ((14, 510), Instant::now() - std::time::Duration::from_millis(MOVE_GRACE_MS + 50)),
    );
    let (_imm, free_pending, _owned) = a.owned_probe_inputs();
    assert_eq!(free_pending, vec![(5, 14, 510)]);
}

#[test]
fn release_probe_only_checks_owned_icons_not_pending_free_ones() {
    let mut a = App::new(
        Config::default(),
        std::path::PathBuf::new(),
        None,
        None,
        crate::app::test_util::test_env(),
    );
    a.cfg.fences = vec![fence_with(&["EV"])];
    a.icon_indices.insert("EV".to_string(), 5);
    a.icon_indices.insert("抖音".to_string(), 9);
    a.expected.insert("EV".to_string(), (14, 510));
    a.expected.insert("抖音".to_string(), (90, 10));
    let now = Instant::now();
    // 归属图标 EV 在移动宽限内：不算偏离
    a.move_pending.insert("EV".to_string(), ((14, 510), now));
    // 自由图标「抖音」早就过了核验宽限（拖放尾段复核拍正是这个时刻）
    a.move_pending.insert(
        "抖音".to_string(),
        ((90, 10), now - std::time::Duration::from_millis(MOVE_GRACE_MS + 50)),
    );
    let (imm, owned) = a.owned_release_probe();
    assert!(!imm);
    assert!(owned.is_empty(), "收尾复核拍不能把待核验自由图标送进探测：{owned:?}");
    // 宽限一过，归属图标该被查出；自由图标仍然不在复核拍清单里（由轮询核验）
    a.move_pending.insert(
        "EV".to_string(),
        ((14, 510), now - std::time::Duration::from_millis(MOVE_GRACE_MS + 50)),
    );
    let (_, owned) = a.owned_release_probe();
    assert_eq!(owned, vec![(5, 14, 510)]);
    // 轮询路径（prepare_poll_spec 用的清单）仍带着自由图标，回滚兜底没丢
    let (_imm, free_pending, _o) = a.owned_probe_inputs();
    assert_eq!(free_pending, vec![(9, 90, 10)]);
}

#[test]
fn stale_free_pending_is_cleared_when_expected_target_is_overwritten() {
    let mut a = App::new(
        Config::default(),
        std::path::PathBuf::new(),
        None,
        None,
        crate::app::test_util::test_env(),
    );
    a.move_pending.insert("EV".to_string(), ((14, 510), Instant::now()));
    a.free_move_tries.insert("EV".to_string(), 2);
    // 期望位置仍是提交过的目标：核验记录保留（宽限计时不变）
    a.clear_stale_free_pending("EV", (14, 510));
    assert!(a.move_pending.contains_key("EV"));
    assert_eq!(a.free_move_tries.get("EV"), Some(&2));
    // 期望位置被自动排序 / 吸附改写：旧目标记录与重试次数一起作废
    a.clear_stale_free_pending("EV", (999, 391));
    assert!(!a.move_pending.contains_key("EV"));
    assert!(!a.free_move_tries.contains_key("EV"));
    // 没有记录的名字无副作用
    a.clear_stale_free_pending("不存在", (0, 0));
}
