//! 围栏内图标被 Explorer 原地改名（F2）的识别与归属接管。

use super::*;

/// 识别「围栏内图标被 Explorer 原地改名」：某个归属图标名从桌面消失，同时出现一个
/// 之前不在预期名单里的新名字，且它仍是同一个 ListView 项（索引一致）、屏幕位置仍在
/// 旧名期望格附近（±4px）。返回 (旧名, 新名) 对。
/// 只在普通同步（非拖放落位 / 非预认领）调用，拖放改归属按原逻辑处理。
pub(super) fn detect_owned_renames(
    fences: &[FenceConfig],
    old_indices: &HashMap<String, i32>,
    expected: &HashMap<String, (i32, i32)>,
    actual: &[(i32, String, i32, i32)],
) -> Vec<(String, String)> {
    let present: HashSet<&str> = actual.iter().map(|(_, n, _, _)| n.as_str()).collect();
    let owned: HashSet<&str> =
        fences.iter().flat_map(|f| f.icons.iter().map(String::as_str)).collect();
    // 候选：桌面上新出现的未归属名字（上一拍 expected 里没有它，排除原本就存在的自由图标）
    let mut candidates: Vec<(i32, &str, i32, i32)> = actual
        .iter()
        .filter(|(_, n, _, _)| !owned.contains(n.as_str()) && !expected.contains_key(n.as_str()))
        .map(|(idx, n, x, y)| (*idx, n.as_str(), *x, *y))
        .collect();
    let mut out = Vec::new();
    for old in owned {
        if present.contains(old) {
            continue;
        }
        let Some(&old_idx) = old_indices.get(old) else { continue };
        let Some(&(ex, ey)) = expected.get(old) else { continue };
        if let Some(pos) = candidates.iter().position(|(idx, _, x, y)| {
            *idx == old_idx && (*x - ex).abs() <= 4 && (*y - ey).abs() <= 4
        }) {
            let (_, new_name, _, _) = candidates.remove(pos);
            out.push((old.to_string(), new_name.to_string()));
        }
    }
    out
}

impl App {
    /// 围栏内图标被 Explorer 原地改名（F2）：名字变了但仍是同一个 ListView 项、仍在同一格。
    /// 必须在清理缺失图标之前把归属改名接过来，否则旧名两拍后被当成删除、
    /// 新名被当成新自由图标，图标会被踢出围栏。
    pub(super) fn absorb_owned_renames(&mut self, actual: &[(i32, String, i32, i32)]) -> bool {
        let renames = detect_owned_renames(
            &self.cfg.fences,
            &self.icon_indices,
            &self.expected,
            actual,
        );
        if renames.is_empty() {
            return false;
        }
        for (old, new) in &renames {
            for f in self.cfg.fences.iter_mut() {
                for name in f.icons.iter_mut() {
                    if name == old {
                        *name = new.clone();
                    }
                }
            }
            self.ownership_missing.remove(old);
            if let Some(v) = self.drawn_local.remove(old) {
                self.drawn_local.insert(new.clone(), v);
            }
            if let Some(v) = self.move_pending.remove(old) {
                self.move_pending.insert(new.clone(), v);
            }
        }
        true
    }
}
