//! 布局管理（保存 / 应用 / 应用前备份 / 导入导出）的纯数据操作，可单测。
//!
//! 布局快照 = 全部围栏的完整配置（几何 / 标题 / 颜色 / 不透明度 / 图标归属 / 排序 / 页等），
//! 应用布局替换 `cfg.fences` 后走 `Config::sanitize` 做一遍安全整理（ID 去重、范围钳制、
//! 图标归属去重、失效规则清理）。窗口级的销毁 / 重建由平台层负责（见 settings/actions.rs）。

use super::*;
use crate::config::LayoutProfile;

/// 应用布局前自动保存的备份名（全局最多保留 1 条）
pub const BACKUP_NAME: &str = "应用前备份";
/// 布局数量上限（与 `Config::sanitize` 的截断上限一致）
pub const MAX_LAYOUTS: usize = 32;

/// 自动命名：取第一个未被占用的「布局 N」
pub fn next_layout_name(cfg: &Config) -> String {
    let mut n = 1u32;
    loop {
        let name = format!("布局 {n}");
        if !cfg.layouts.iter().any(|l| l.name == name) {
            return name;
        }
        n += 1;
    }
}

/// 把当前全部围栏做成一份布局快照
pub fn snapshot_fences(cfg: &Config, name: String, saved_at: u64) -> LayoutProfile {
    LayoutProfile { name, saved_at, fences: cfg.fences.clone() }
}

/// 超出上限时挤掉一条：优先挤掉最旧的非备份项，只剩备份时挤掉第一条
fn make_room(cfg: &mut Config) {
    while cfg.layouts.len() >= MAX_LAYOUTS {
        if let Some(pos) = cfg.layouts.iter().position(|l| l.name != BACKUP_NAME) {
            cfg.layouts.remove(pos);
        } else {
            cfg.layouts.remove(0);
        }
    }
}

/// 保存当前布局：自动命名「布局 N」追加到末尾，返回新布局在 `cfg.layouts` 中的下标
pub fn save_current_layout(cfg: &mut Config, now: u64) -> usize {
    let name = next_layout_name(cfg);
    let profile = snapshot_fences(cfg, name, now);
    make_room(cfg);
    cfg.layouts.push(profile);
    cfg.layouts.len() - 1
}

/// 应用布局前自动备份当前围栏：替换旧的「应用前备份」（上限 1 条），保证备份始终最新
pub fn backup_before_apply(cfg: &mut Config, now: u64) {
    let profile = snapshot_fences(cfg, BACKUP_NAME.to_string(), now);
    cfg.layouts.retain(|l| l.name != BACKUP_NAME);
    make_room(cfg);
    cfg.layouts.push(profile);
}

/// 把布局快照写进配置：替换 `fences` 并 sanitize（不负责平台窗口）
pub fn apply_layout_data(cfg: &mut Config, profile: &LayoutProfile) {
    cfg.fences = profile.fences.clone();
    cfg.sanitize();
}

/// 删除一条布局（越界忽略）；返回是否删除
pub fn delete_layout(cfg: &mut Config, idx: usize) -> bool {
    if idx < cfg.layouts.len() {
        cfg.layouts.remove(idx);
        true
    } else {
        false
    }
}

/// 解析导入文件：接受布局数组 `[...]` 或配置对象 `{"layouts": [...]}`
pub fn parse_imported_layouts(text: &str) -> Result<Vec<LayoutProfile>, String> {
    let v: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("不是有效的 JSON：{e}"))?;
    let arr = match &v {
        serde_json::Value::Array(_) => &v,
        serde_json::Value::Object(o) => o.get("layouts").ok_or_else(|| "文件里没有 layouts 字段".to_string())?,
        _ => return Err("文件格式不支持（需要布局数组或含有 layouts 的对象）".to_string()),
    };
    let mut list: Vec<LayoutProfile> = serde_json::from_value(arr.clone()).map_err(|e| format!("布局格式不正确：{e}"))?;
    // 导入文件的条数上限：合并时本就只保留 32 条，先截断避免巨大数组占内存 / 卡界面
    if list.len() > 64 {
        list.truncate(64);
    }
    for l in &mut list {
        if l.name.trim().is_empty() {
            l.name = "导入的布局".to_string();
        }
        l.name = l.name.trim().chars().take(64).collect();
    }
    Ok(list)
}

/// 用 `Config::sanitize` 的同一套规则整理单条布局里的围栏快照
/// （几何钳制、id 去重、页 / Tab 组一致性、每仓至多 256 个围栏等），
/// 防止导入文件或手改配置里的异常布局在应用前一直原样躺在 config.json 里。
fn sanitize_layout(l: &mut LayoutProfile) {
    if !l.fences.is_empty() {
        l.fences = Config::sanitize_layout_fences(std::mem::take(&mut l.fences));
    }
}

/// 合并导入的布局：同名布局覆盖内容，不同名追加；超上限挤掉最旧的。返回实际导入条数。
pub fn merge_imported_layouts(cfg: &mut Config, incoming: Vec<LayoutProfile>) -> usize {
    let mut n = 0usize;
    for mut l in incoming {
        if l.name == BACKUP_NAME {
            // 备份名保留给自动备份，不覆盖
            continue;
        }
        sanitize_layout(&mut l);
        if let Some(old) = cfg.layouts.iter_mut().find(|x| x.name == l.name) {
            *old = l;
        } else {
            make_room(cfg);
            cfg.layouts.push(l);
        }
        n += 1;
    }
    cfg.layouts.truncate(MAX_LAYOUTS);
    n
}

#[cfg(test)]
mod tests;
