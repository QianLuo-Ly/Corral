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
            let Some(f) = self.cfg.fences.iter_mut().find(|f| f.id == fence_id) else {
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
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fence(id: u32, x: i32, y: i32, w: i32, h: i32, icons: &[&str], page: u32) -> FenceConfig {
        FenceConfig {
            id,
            title: format!("f{id}"),
            x,
            y,
            w,
            h,
            icons: icons.iter().map(|s| s.to_string()).collect(),
            page,
            ..Default::default()
        }
    }

    /// 每个测试 App 用独立的临时配置路径：save 能成功落盘，不会触发 log_error 去初始化全局日志目录
    /// （那会让 log 模块的 panic 钩子自检用例受并行执行影响）
    fn tmp_cfg_path() -> PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("corral-pages-test-{}-{n}.json", std::process::id()))
    }

    fn app_with(fences: Vec<FenceConfig>) -> App {
        let mut cfg = Config::default();
        cfg.fences = fences;
        let mut app = App::new(cfg, tmp_cfg_path(), None, None);
        app.monitors = vec![crate::platform::MonitorInfo {
            rect: (0, 0, 1920, 1080),
            work: (0, 0, 1920, 1080),
            primary: true,
            dpi: 96,
        }];
        app.screen = (1920, 1080);
        app.work_area = (0, 0, 1920, 1080);
        app.cell_w = 75;
        app.cell_h = 103;
        app.fence_cell_w = 91;
        app.fence_cell_h = 91;
        crate::config::set_edge_tops(vec![0]);
        app
    }

    #[test]
    fn page_visible_only_matches_active_page() {
        assert!(page_visible(0, 0));
        assert!(page_visible(3, 3));
        assert!(!page_visible(0, 3));
        assert!(!page_visible(3, 0));
        let mut app = app_with(vec![
            fence(1, 100, 100, 300, 300, &["a"], 0),
            fence(2, 500, 100, 300, 300, &["b"], 3),
        ]);
        app.cfg.pages.push(PageConfig { id: 3, name: "桌面 2".into() });
        app.cfg.active_page = 0;
        let f1 = app.fence(1).unwrap().clone();
        let f2 = app.fence(2).unwrap().clone();
        assert!(!app.fence_page_hidden(&f1));
        assert!(app.fence_page_hidden(&f2));
        app.cfg.active_page = 3;
        assert!(app.fence_page_hidden(&f1));
        assert!(!app.fence_page_hidden(&f2));
    }

    #[test]
    fn page_exists_default_and_custom() {
        let mut app = app_with(vec![]);
        assert!(app.page_exists(0));
        assert!(!app.page_exists(1));
        let id = app.add_page();
        assert_eq!(id, 1);
        assert!(app.page_exists(1));
        assert!(!app.page_exists(2));
        assert_eq!(app.page_list().len(), 2);
        assert_eq!(app.page_name(0), "默认页面");
        assert_eq!(app.page_name(id), "桌面 2");
    }

    #[test]
    fn add_page_ids_never_collide_and_names_increment() {
        let mut app = app_with(vec![]);
        let mut ids = Vec::new();
        for _ in 0..5 {
            let id = app.add_page();
            assert_ne!(id, 0);
            assert!(!ids.contains(&id), "新页 id 不能与已有页冲突");
            ids.push(id);
        }
        // 中间删一页后再新建也不能复用已存在页的 id
        let removed = ids.remove(2);
        assert!(app.delete_page(removed));
        let again = app.add_page();
        assert!(!ids.contains(&again));
        assert_ne!(again, removed);
        // 名称不重复
        let names: Vec<String> = app.page_list().into_iter().map(|(_, n)| n).collect();
        let mut uniq = names.clone();
        uniq.sort();
        uniq.dedup();
        assert_eq!(uniq.len(), names.len());
        assert!(names.iter().any(|n| n == "桌面 2"));
    }

    #[test]
    fn rename_page_custom_and_default() {
        let mut app = app_with(vec![]);
        let id = app.add_page();
        assert!(app.rename_page(id, "  工作  "));
        assert_eq!(app.page_name(id), "工作");
        assert!(!app.rename_page(id, "   "));
        assert!(!app.rename_page(999, "x"));
        assert!(app.rename_page(0, "主桌面"));
        assert_eq!(app.page_name(0), "主桌面");
        assert!(!app.rename_page(0, "主桌面"));
    }

    #[test]
    fn delete_page_migrates_fences_and_resets_active() {
        let mut app = app_with(vec![
            fence(1, 100, 100, 300, 300, &["a"], 0),
            fence(2, 500, 100, 300, 300, &["b"], 0),
        ]);
        let id = app.add_page();
        assert!(app.assign_fence_page(2, id));
        assert!(app.set_active_page(id));
        assert_eq!(app.cfg.active_page, id);
        // 默认页不可删
        assert!(!app.delete_page(0));
        assert!(app.page_exists(0));
        // 不存在的页不可删
        assert!(!app.delete_page(999));
        // 删除当前页：围栏迁回默认页，active_page 归 0
        assert!(app.delete_page(id));
        assert!(!app.page_exists(id));
        assert_eq!(app.cfg.active_page, 0);
        assert_eq!(app.fence(2).unwrap().page, 0);
        assert_eq!(app.fence(1).unwrap().page, 0);
        assert!(!app.delete_page(id));
    }

    #[test]
    fn assign_fence_page_validates_target() {
        let mut app = app_with(vec![fence(1, 100, 100, 300, 300, &["a"], 0)]);
        let id = app.add_page();
        assert!(!app.assign_fence_page(1, 777));
        assert!(!app.assign_fence_page(42, id));
        assert!(!app.assign_fence_page(1, 0)); // 已在该页，无变化
        assert!(app.assign_fence_page(1, id));
        assert_eq!(app.fence(1).unwrap().page, id);
        assert!(app.assign_fence_page(1, 0));
        assert_eq!(app.fence(1).unwrap().page, 0);
    }

    #[test]
    fn page_hidden_fence_returns_whole_hidden_rect_while_active_page_is_normal() {
        let mut app = app_with(vec![
            fence(1, 100, 100, 300, 300, &["a", "b"], 0),
            fence(2, 500, 100, 300, 300, &["c"], 2),
        ]);
        app.cfg.pages.push(PageConfig { id: 2, name: "桌面 2".into() });
        app.cfg.active_page = 0;
        // 当前页、完全展开、无溢出：无隐藏矩形
        let f1 = app.fence(1).unwrap().clone();
        assert!(app.icon_hidden_rects(&f1).is_empty());
        // 非当前页：整块隐藏矩形覆盖整个围栏（图标格 + 标签都在其中）
        let f2 = app.fence(2).unwrap().clone();
        let rects = app.icon_hidden_rects(&f2);
        assert_eq!(rects.len(), 1);
        let (hx, hy, hw, hh) = rects[0];
        assert!(hx <= f2.x && hy <= f2.y);
        assert!(hx + hw >= f2.x + f2.w);
        assert!(hy + hh >= f2.y + f2.h);
        // 切到第 2 页后反转：f2 正常、f1 整块隐藏
        app.cfg.active_page = 2;
        assert!(app.icon_hidden_rects(&app.fence(2).unwrap().clone()).is_empty());
        let hidden = app.icon_hidden_rects(&app.fence(1).unwrap().clone());
        assert_eq!(hidden.len(), 1);
        assert!(hidden[0].0 <= f1.x && hidden[0].1 <= f1.y);
        assert!(hidden[0].0 + hidden[0].2 >= f1.x + f1.w);
        assert!(hidden[0].1 + hidden[0].3 >= f1.y + f1.h);
    }

    #[test]
    fn hidden_page_fence_is_skipped_by_hit_test_drop_and_scroll() {
        let mut app = app_with(vec![
            fence(1, 100, 100, 320, 300, &["a", "b", "c", "d"], 0),
            fence(2, 500, 100, 320, 300, &["x", "y", "z", "w"], 2),
        ]);
        app.cfg.pages.push(PageConfig { id: 2, name: "桌面 2".into() });
        app.cfg.active_page = 0;
        // 当前页围栏正常命中
        assert!(app.hit_test((110, 110)).is_some());
        // 非当前页围栏：标题、空白、边框全部不可命中
        assert!(app.hit_test((510, 110)).is_none());
        assert!(app.hit_test((700, 300)).is_none());
        assert!(app.drop_target_at(600, 200).is_none());
        assert!(app.drop_hover_at(600, 200).is_none());
        // 滚轮不作用于非当前页围栏（3 列 4 图标、高 120 → 2 行仅 1 行可见，可滚动）
        app.cfg.fences[1].scroll_row = 0;
        app.cfg.fences[1].h = 120;
        assert!(app.wheel_scroll_at((600, 150), -120).is_none());
        assert_eq!(app.cfg.fences[1].scroll_row, 0);
        // 切到第 2 页后反转
        app.cfg.active_page = 2;
        assert!(app.hit_test((110, 110)).is_none());
        assert!(app.hit_test((510, 110)).is_some());
        assert!(app.drop_hover_at(600, 150).is_some());
        assert_eq!(app.wheel_scroll_at((600, 150), -120), Some(2));
        assert_eq!(app.cfg.fences[1].scroll_row, 1);
    }

    #[test]
    fn icon_hit_cached_ignores_hidden_page_icons() {
        let mut app = app_with(vec![
            fence(1, 100, 100, 320, 300, &["a"], 0),
            fence(2, 500, 100, 320, 300, &["b"], 2),
        ]);
        app.cfg.pages.push(PageConfig { id: 2, name: "桌面 2".into() });
        app.cfg.active_page = 0;
        app.icon_screen = vec![("a".into(), 110, 110), ("b".into(), 510, 110)];
        app.rebuild_icon_screen_index();
        // 当前页归属图标：命中
        assert!(app.icon_hit_cached(130, 140));
        // 非当前页归属图标：不可见也不可命中
        assert!(!app.icon_hit_cached(530, 140));
        app.cfg.active_page = 2;
        assert!(!app.icon_hit_cached(130, 140));
        assert!(app.icon_hit_cached(530, 140));
    }

    #[test]
    fn refresh_rollup_skips_hidden_page_fences() {
        let mut app = app_with(vec![
            fence(1, 100, 0, 300, 300, &[], 0),
            fence(2, 600, 0, 300, 300, &[], 2),
        ]);
        app.cfg.pages.push(PageConfig { id: 2, name: "桌面 2".into() });
        app.cfg.active_page = 0;
        app.cfg.settings.rollup_enabled = true;
        // 非当前页贴顶围栏保持原状（不被卷起 / 展开）；当前页贴顶围栏从展开态按悬停规则收起
        app.cfg.fences[0].collapsed = false;
        app.cfg.fences[1].collapsed = false;
        let changed = app.refresh_rollup(0);
        assert!(changed.iter().all(|(id, _)| *id != 2));
        assert!(!app.cfg.fences[1].collapsed);
        // 当前页贴顶围栏按悬停规则收起
        assert!(changed.iter().any(|(id, expanding)| *id == 1 && !*expanding));
        assert!(app.cfg.fences[0].collapsed);
    }
}
