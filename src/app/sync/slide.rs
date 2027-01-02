//! 滑行补间与直接落位拆分。

use super::*;

/// 把一次拖放要提交的图标移动拆成两组：
/// - `slides`：需要滑行补间的（从桌面当前位置滑到目标格）；
/// - `direct`：直接落位提交的（溢出隐藏行的停放点不做滑行，以及实际位置缺失/已到位的保守项）。
///
/// `stagger=true` 用于桌面增删事件引起的围栏内压缩（无拖放）：按目标行从上到下错峰起步、
/// 用 ease-in-out-cubic 并按位移微调时长，和自由图标的自动补位波浪保持同一套观感；
/// 拖放落位仍用 180ms ease-out-cubic 即时起步，保持原有跟手节奏。
///
/// 关键：即使有图标在滑行，直接落位的那部分也必须立刻提交，不能跟着补间一起丢到下一拍轮询。
pub(super) fn split_slide_moves(
    moves: &[(i32, i32, i32)],
    actual: &[(i32, String, i32, i32)],
    is_park: impl Fn(i32, i32) -> bool,
    now: Instant,
    stagger: bool,
) -> (Vec<SlideItem>, Vec<(i32, i32, i32)>) {
    let mut slides: Vec<SlideItem> = Vec::new();
    let mut direct: Vec<(i32, i32, i32)> = Vec::new();
    for &(idx, hx, hy) in moves {
        // 停放点在围栏左上角：直接从桌面当前位置提交，不做滑行补间（从桌面滑到角落很怪）
        if is_park(hx, hy) {
            direct.push((idx, hx, hy));
            continue;
        }
        match actual.iter().find(|(i, _, _, _)| *i == idx) {
            Some(&(_, _, ax, ay)) if (ax - hx).abs() > 2 || (ay - hy).abs() > 2 => {
                slides.push(SlideItem {
                    idx,
                    from: (ax, ay),
                    to: (hx, hy),
                    start: now,
                    ms: SLIDE_MS,
                    ease: Ease::Cubic,
                });
            }
            _ => direct.push((idx, hx, hy)),
        }
    }
    if stagger && !slides.is_empty() {
        // 目标行越靠上越先动，形成自上而下依次滑动的波浪；跨格大跳只错峰两步并略加时长
        slides.sort_by_key(|s| (s.to.1, s.to.0));
        for (k, s) in slides.iter_mut().enumerate() {
            let dist = (((s.to.0 - s.from.0) as f64).powi(2) + ((s.to.1 - s.from.1) as f64).powi(2)).sqrt();
            let steps = auto_sort_steps(k, dist, 240.0);
            s.start = now + std::time::Duration::from_millis(steps as u64 * AUTO_SORT_STAGGER_MS);
            s.ms = auto_sort_ms(dist);
            s.ease = Ease::InOutCubic;
        }
    }
    (slides, direct)
}

/// 本轮 moves 是否走 180ms pins 滑行补间，而不是瞬间提交真实位置。
/// 拖放落位与桌面图标增删（回收站 / 新建 / 粘贴）引发的补位都要补间；
/// 启动接管、Explorer 原生排序、还原 / 重连等仍保持瞬移，避免与系统补间打架。
pub(super) fn should_slide(
    initial: bool,
    from_drop: bool,
    from_desk_change: bool,
    external_sort: bool,
    hook_ready: bool,
) -> bool {
    !initial && !external_sort && (from_drop || from_desk_change) && hook_ready
}
