//! 多桌面页（Pages）纯数据逻辑：页存在性、新建 / 重命名 / 删除、围栏分页、当前页可见性判定。
//! 只有 `f.page == cfg.active_page` 的围栏属于当前页；其它页的围栏完全不显示、不响应。
//! 这里只改配置数据并落盘，窗口显隐 / 裁剪 / 重绘由平台层 `switch_active_page` 完成。

use super::*;
use crate::config::PageConfig;

/// 纯函数：所在页 `page` 是否为当前活动页 `active_page`（只有当前页围栏可见、可交互）。
pub fn page_visible(page: u32, active_page: u32) -> bool {
    page == active_page
}

/// 自定义页数量上限（默认页 + 自定义页合计不超过 16 页，与菜单命令槽位一一对应）
pub const MAX_PAGES: usize = 16;
/// 页名称最大字符数（与 `Config::sanitize` 的截断保持一致）
pub const MAX_PAGE_NAME: usize = 64;

impl App {
    /// 该围栏是否因「不在当前桌面页」而整体隐藏。
    pub fn fence_page_hidden(&self, f: &FenceConfig) -> bool {
        !page_visible(f.page, self.cfg.active_page)
    }

    /// 页是否存在：默认页 id 0 恒存在，其余查 `cfg.pages`。
    pub fn page_exists(&self, id: u32) -> bool {
        id == 0 || self.cfg.pages.iter().any(|p| p.id == id)
    }

    /// 页的显示名称（默认页取 `default_page_name`，为空时用「默认页面」）。
    pub fn page_name(&self, id: u32) -> String {
        if id == 0 {
            let n = self.cfg.default_page_name.trim();
            if n.is_empty() { "默认页面".to_string() } else { n.to_string() }
        } else {
            self.cfg
                .pages
                .iter()
                .find(|p| p.id == id)
                .map(|p| {
                    let n = p.name.trim();
                    if n.is_empty() { format!("页面 {id}") } else { n.to_string() }
                })
                .unwrap_or_else(|| format!("页面 {id}"))
        }
    }

    /// 全部页（默认页在前 + 自定义页按配置顺序）：`(id, 名称)`。菜单 / 设置页共用这一份顺序。
    pub fn page_list(&self) -> Vec<(u32, String)> {
        let mut out = Vec::with_capacity(self.cfg.pages.len() + 1);
        out.push((0, self.page_name(0)));
        for p in &self.cfg.pages {
            out.push((p.id, self.page_name(p.id)));
        }
        out
    }

    /// 新建一个桌面页：生成不冲突的页 id、默认名「桌面 N」，返回新页 id；
    /// 页数达到上限时返回 0（不修改配置）。
    pub fn add_page(&mut self) -> u32 {
        if self.page_list().len() >= MAX_PAGES {
            return 0;
        }
        let mut id = self.cfg.pages.iter().map(|p| p.id).max().unwrap_or(0).saturating_add(1).max(1);
        while id == 0 || self.page_exists(id) || id > 100_000 {
            id = id.saturating_add(1);
            if id > 100_000 {
                return 0;
            }
        }
        // 默认名「桌面 N」：从 2 开始找第一个未被占用的编号（1 留给默认页）
        let used: Vec<String> = self.page_list().into_iter().map(|(_, n)| n).collect();
        let mut n = 2usize;
        loop {
            let name = format!("桌面 {n}");
            if !used.iter().any(|u| u == &name) {
                self.cfg.pages.push(PageConfig { id, name });
                break;
            }
            n += 1;
        }
        self.cfg.sanitize();
        self.save();
        id
    }

    /// 重命名指定页：空名忽略并返回 false；默认页写入 `default_page_name`，自定义页写 `pages[i].name`。
    pub fn rename_page(&mut self, id: u32, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > MAX_PAGE_NAME {
            return false;
        }
        if id == 0 {
            if self.cfg.default_page_name == name {
                return false;
            }
            self.cfg.default_page_name = name.to_string();
            self.save();
            return true;
        }
        let Some(p) = self.cfg.pages.iter_mut().find(|p| p.id == id) else {
            return false;
        };
        if p.name == name {
            return false;
        }
        p.name = name.to_string();
        self.save();
        true
    }

    /// 删除指定页：默认页（id 0）与不存在的页不可删（返回 false）。
    /// 删除后该页上的围栏全部迁回默认页（`page = 0`）；若删的是当前页则切回默认页。全部落盘。
    pub fn delete_page(&mut self, id: u32) -> bool {
        if id == 0 || !self.page_exists(id) {
            return false;
        }
        self.cfg.pages.retain(|p| p.id != id);
        for f in &mut self.cfg.fences {
            if f.page == id {
                f.page = 0;
            }
        }
        if self.cfg.active_page == id {
            self.cfg.active_page = 0;
        }
        self.cfg.sanitize();
        self.normalize_tab_groups();
        self.save();
        true
    }

    /// 把某个围栏分配到指定页（目标页必须存在）。成功修改返回 true 并落盘。
    pub fn assign_fence_page(&mut self, fence_id: u32, page: u32) -> bool {
        if !self.page_exists(page) {
            return false;
        }
        let group = {
            let Some(f) = self.fence_mut(fence_id) else {
                return false;
            };
            if f.page == page {
                return false;
            }
            f.page = page;
            f.tab_group
        };
        // Tab 组同组必须同页：移页导致成员跨页时整组拆掉（所有成员 tab_group = 0）
        if group != 0 {
            let mut split = false;
            let mut first_page: Option<u32> = None;
            for g in self.cfg.fences.iter().filter(|g| g.tab_group == group) {
                match first_page {
                    None => first_page = Some(g.page),
                    Some(p) if p != g.page => {
                        split = true;
                        break;
                    }
                    _ => {}
                }
            }
            if split {
                // 拆组前对齐共享折叠态，避免非激活成员带着过期折叠态变成独立围栏
                self.sync_group_collapsed_from_active(group);
                for g in &mut self.cfg.fences {
                    if g.tab_group == group {
                        g.tab_group = 0;
                    }
                }
                self.prune_tab_active();
            }
        }
        self.save();
        true
    }

    /// 切换当前活动页（纯数据：校验页存在、写配置并落盘）。返回是否真的发生变化。
    pub fn set_active_page(&mut self, id: u32) -> bool {
        if !self.page_exists(id) {
            return false;
        }
        if self.cfg.active_page == id {
            return false;
        }
        self.cfg.active_page = id;
        self.cfg.sanitize();
        self.save();
        true
    }
}

#[cfg(test)]
mod tests;
