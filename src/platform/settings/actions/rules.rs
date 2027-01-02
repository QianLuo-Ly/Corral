//! 自动归类规则：删除 / 从编辑框新增 / 立即把未归属且命中的图标归入围栏。

use super::*;
use crate::config::Rule;

pub(in crate::platform::settings) fn delete_rule(_st: &mut SettingsState, idx: usize) {
    let mut a = app::app().borrow_mut();
    if idx < a.cfg.rules.len() {
        a.cfg.rules.remove(idx);
        a.save();
    }
}

pub(in crate::platform::settings) fn add_rule_from_edit(hwnd: HWND, st: &mut SettingsState) {
    if st.rule_edit == 0 {
        return;
    }
    let text = unsafe { read_edit_text(hwnd_from(st.rule_edit)) };
    add_rule(hwnd, st, &text);
}

pub(in crate::platform::settings) fn add_rule(hwnd: HWND, st: &mut SettingsState, pattern: &str) {
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return;
    }
    let Some(fence_id) = st.rule_fence.or_else(|| app::app().try_borrow().ok().and_then(|a| a.cfg.fences.first().map(|f| f.id))) else {
        return;
    };
    let mut added = false;
    {
        let mut a = app::app().borrow_mut();
        if a.fence(fence_id).is_none() {
            return;
        }
        let exists = a
            .cfg
            .rules
            .iter()
            .any(|r| r.fence_id == fence_id && r.pattern.eq_ignore_ascii_case(pattern));
        if !exists {
            a.cfg.rules.push(Rule { fence_id, pattern: pattern.to_string() });
            added = true;
        }
        // 立即把当前未归属、且命中规则的图标归入对应围栏（整批复用同一个 RuleCtx，桌面元数据只扫一次）
        let names: Vec<String> = a.icon_screen.iter().map(|(n, _, _)| n.clone()).collect();
        let mut ctx = crate::app::rules::RuleCtx::new();
        let mut assignments: Vec<(usize, String)> = Vec::new();
        for name in names {
            let owned = a.cfg.fences.iter().any(|f| f.icons.iter().any(|n| n == &name));
            if owned {
                continue;
            }
            if let Some(idx) = a.rule_target_ctx(&name, &mut ctx) {
                assignments.push((idx, name));
            }
        }
        let mut changed = added;
        for (idx, name) in assignments {
            if let Some(f) = a.cfg.fences.get_mut(idx)
                && !f.icons.iter().any(|n| n == &name) {
                    f.icons.push(name);
                    changed = true;
                }
        }
        if changed {
            a.save();
        }
    }
    if st.rule_edit != 0 {
        unsafe { write_edit_text(hwnd_from(st.rule_edit), "") };
    }
    unsafe {
        sync_and_redraw(false, None);
        refresh_all();
        let _ = SetFocus(Some(hwnd_from(st.rule_edit)));
        let _ = hwnd;
    }
}
