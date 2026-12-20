//! 可见性纯判定（速隐 / 桌面页 / Tab 组）：不依赖 Win32，供 App 与平台渲染层共用。
//!
//! 速隐、Peek 浮空预览与多页 / Tab 组的实际显隐执行在平台层，这里只放纯决策函数，便于单测。

use crate::config::FenceConfig;

/// 速隐期间需要隐藏的围栏 id：除 `exclude_quick_hide` 排除项之外的全部围栏。
pub fn quick_hide_hidden_ids(fences: &[FenceConfig]) -> Vec<u32> {
    fences.iter().filter(|f| !f.exclude_quick_hide).map(|f| f.id).collect()
}

/// 该围栏在当前速隐状态下是否应被隐藏（速隐未激活时一律不隐藏；排除项永不隐藏）。
pub fn fence_hidden_by_quick_hide(f: &FenceConfig, quick_hidden: bool) -> bool {
    quick_hidden && !f.exclude_quick_hide
}

/// 该围栏在平台层当前显示状态下是否应被隐藏（综合速隐隐藏集合、非当前页、Tab 非激活成员）。
/// `quick_hidden_ids` 为当前速隐遮盖需隐藏的围栏 id（速隐未激活或 Peek 浮空预览时为 None/空集合，
/// 全部围栏按正常态显示）；非当前页围栏与 Tab 非激活成员无论是否排除都保持隐藏。
pub fn fence_display_hidden(
    f: &FenceConfig,
    quick_hidden_ids: &[u32],
    active_page: u32,
    tab_hidden: bool,
) -> bool {
    quick_hidden_ids.contains(&f.id) || f.page != active_page || tab_hidden
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fence(id: u32, exclude: bool) -> FenceConfig {
        FenceConfig { id, exclude_quick_hide: exclude, ..Default::default() }
    }

    #[test]
    fn hidden_ids_are_all_fences_except_excluded() {
        let fences = vec![fence(1, false), fence(2, true), fence(3, false)];
        assert_eq!(quick_hide_hidden_ids(&fences), vec![1, 3]);
    }

    #[test]
    fn excluded_fence_stays_visible_when_quick_hidden() {
        let f = fence(7, true);
        assert!(!fence_hidden_by_quick_hide(&f, true));
        assert!(!fence_hidden_by_quick_hide(&f, false));
    }

    #[test]
    fn normal_fence_hidden_only_while_quick_hidden() {
        let f = fence(8, false);
        assert!(fence_hidden_by_quick_hide(&f, true));
        // 退出速隐后全部围栏恢复显示
        assert!(!fence_hidden_by_quick_hide(&f, false));
    }

    #[test]
    fn all_excluded_means_no_fence_hidden() {
        let fences = vec![fence(1, true), fence(2, true)];
        assert!(quick_hide_hidden_ids(&fences).is_empty());
    }

    #[test]
    fn peek_preview_shows_every_fence_while_quick_covering_hides_unexcluded() {
        let normal = fence(11, false);
        let excluded = fence(12, true);
        let fences = vec![normal.clone(), excluded.clone()];
        // 速隐遮盖（非预览）：未排除项隐藏、排除项保持可见
        let covering = quick_hide_hidden_ids(&fences);
        assert_eq!(covering, vec![11]);
        assert!(fence_display_hidden(&normal, &covering, 0, false));
        assert!(!fence_display_hidden(&excluded, &covering, 0, false));
        // Peek 浮空预览（不遮盖任何围栏）：全部围栏显示（含非排除项与排除项）
        let preview: Vec<u32> = Vec::new();
        assert!(!fence_display_hidden(&normal, &preview, 0, false));
        assert!(!fence_display_hidden(&excluded, &preview, 0, false));
        // 非当前页 / Tab 非激活成员：即使预览中或速隐排除项也保持隐藏
        assert!(fence_display_hidden(&excluded, &preview, 1, false));
        assert!(fence_display_hidden(&normal, &preview, 0, true));
        assert!(fence_display_hidden(&normal, &covering, 0, true));
    }
}
