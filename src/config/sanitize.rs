use super::*;
use std::collections::{HashMap, HashSet};

impl Config {
    /// 把从磁盘读入（可能被手改/损坏/来自旧版本）的配置整理到安全范围：
    /// 尺寸/坐标/透明度钳制、ID 去重、归属图标去重，防止异常值导致超大分配或绘制异常
    pub fn sanitize(&mut self) {
        self.version = 5;
        self.settings.rollup_hover_pad = self.settings.rollup_hover_pad.clamp(0, 40);
        self.settings.default_color = self.settings.default_color.min(PALETTE.len() - 1);
        if !self.settings.default_opacity.is_finite() {
            self.settings.default_opacity = DEFAULT_OPACITY;
        }
        self.settings.default_opacity = self.settings.default_opacity.clamp(0.25, 1.0);
        self.settings.update_url = self.settings.update_url.trim().to_string();
        // 旧配置里 update_url 为空（老默认值）时自动指向项目仓库
        if self.settings.update_url.is_empty() {
            self.settings.update_url = DEFAULT_UPDATE_URL.to_string();
        }
        self.settings.github_token = self.settings.github_token.trim().chars().take(512).collect();
        if self.desktop_folder_flags == Some(0) {
            self.desktop_folder_flags = None;
        }
        // 夹到合理范围：单块围栏最大 4096 见方，最多 256 个围栏，防止损坏配置撑爆内存/CPU
        self.fences.truncate(256);
        let mut used_ids: HashSet<u32> = HashSet::new();
        let mut next_id = 1u32;
        let mut seen_icons: HashSet<String> = HashSet::new();
        for f in &mut self.fences {
            if f.id == 0 || f.id > 1_000_000 || !used_ids.insert(f.id) {
                while used_ids.contains(&next_id) || next_id == 0 {
                    next_id = next_id.saturating_add(1);
                }
                f.id = next_id;
                used_ids.insert(f.id);
                next_id = next_id.saturating_add(1);
            }
            f.w = f.w.clamp(MIN_W, 4096);
            f.h = f.h.clamp(MIN_H, 4096);
            f.x = f.x.clamp(-4096, 32768);
            f.y = f.y.clamp(-4096, 32768);
            if !f.opacity.is_finite() {
                f.opacity = DEFAULT_OPACITY;
            }
            f.opacity = f.opacity.clamp(0.25, 1.0);
            f.color = f.color.min(PALETTE.len() - 1);
            if f.title.chars().count() > 256 {
                f.title = f.title.chars().take(256).collect();
            }
            // 同一图标只能属于一个围栏，重复归属按先出现者为准
            f.icons.retain(|n| !n.is_empty() && seen_icons.insert(n.clone()));
        }
        self.rules.retain(|r| !r.pattern.trim().is_empty() && used_ids.contains(&r.fence_id));
        // ---- 新功能字段钳制 ----
        if self.default_page_name.chars().count() > 64 {
            self.default_page_name = self.default_page_name.chars().take(64).collect();
        }
        self.default_page_name = self.default_page_name.trim().to_string();
        self.pages.truncate(16);
        let mut used_pages: HashSet<u32> = HashSet::new();
        used_pages.insert(0);
        self.pages.retain_mut(|p| {
            if p.name.chars().count() > 64 {
                p.name = p.name.chars().take(64).collect();
            }
            !(p.id == 0 || p.id > 100_000 || !used_pages.insert(p.id))
        });
        let mut custom_pages = used_pages.clone();
        let mut missing_pages: Vec<u32> = Vec::new();
        for f in &self.fences {
            if f.page != 0 && f.page <= 100_000 && !custom_pages.contains(&f.page) {
                custom_pages.insert(f.page);
                missing_pages.push(f.page);
            }
        }
        missing_pages.sort_unstable();
        for id in missing_pages.into_iter().take(16usize.saturating_sub(self.pages.len())) {
            self.pages.push(PageConfig { id, name: format!("页面 {id}") });
        }
        let mut final_pages: HashSet<u32> = HashSet::new();
        final_pages.insert(0);
        for p in &self.pages {
            final_pages.insert(p.id);
        }
        if self.active_page != 0 && !final_pages.contains(&self.active_page) {
            self.active_page = 0;
        }
        for f in &mut self.fences {
            if f.spacing_scale == 0.0 || !f.spacing_scale.is_finite() {
                f.spacing_scale = 1.0;
            }
            f.spacing_scale = f.spacing_scale.clamp(0.6, 1.8);
            if !f.hue_shift.is_finite() {
                f.hue_shift = 0.0;
            }
            f.hue_shift = f.hue_shift.clamp(-180.0, 180.0);
            if !f.saturation.is_finite() || f.saturation <= 0.0 {
                f.saturation = 1.0;
            }
            f.saturation = f.saturation.clamp(0.0, 2.0);
            if f.brightness <= 0.0 || !f.brightness.is_finite() {
                f.brightness = 1.0;
            }
            f.brightness = f.brightness.clamp(0.0, 2.0);
            f.scroll_row = f.scroll_row.clamp(0, 10_000);
            f.portal_path = f.portal_path.take().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
            if f.page != 0 && !final_pages.contains(&f.page) {
                // 页 id 非法 / 超过页数上限 → 归回默认页
                f.page = 0;
            }
            // 非法标签组 id（过大 / 负数位模式）先归零；成员数 / 同页校验在循环后统一做
            if f.tab_group > 1_000_000 {
                f.tab_group = 0;
            }
        }
        // 标签组一致性：少于 2 个成员、或同组成员不在同一页的组，整组退回普通围栏（tab_group = 0）
        {
            let mut group_pages: HashMap<u32, (usize, u32)> = HashMap::new();
            let mut bad_groups: HashSet<u32> = HashSet::new();
            for f in &self.fences {
                if f.tab_group != 0 {
                    let e = group_pages.entry(f.tab_group).or_insert((0, f.page));
                    e.0 += 1;
                    if e.1 != f.page {
                        bad_groups.insert(f.tab_group);
                    }
                }
            }
            for (g, (cnt, _)) in &group_pages {
                if *cnt < 2 {
                    bad_groups.insert(*g);
                }
            }
            if !bad_groups.is_empty() {
                for f in &mut self.fences {
                    if bad_groups.contains(&f.tab_group) {
                        f.tab_group = 0;
                    }
                }
            }
        }
        self.layouts.truncate(32);
        for l in &mut self.layouts {
            if l.name.chars().count() > 64 {
                l.name = l.name.chars().take(64).collect();
            }
            // 布局里保存的围栏快照也要整理：手改配置 / 旧版本 / 异常导入可能把越界几何、
            // 超大数组留在 layouts 里；复用同一套 sanitize 规则（临时 Config 的 layouts 为空，不会递归）
            if !l.fences.is_empty() {
                l.fences = Self::sanitize_layout_fences(std::mem::take(&mut l.fences));
            }
        }
        if self.open_counts.len() > 2048 {
            let keep: HashSet<String> = self.fences.iter().flat_map(|f| f.icons.iter().cloned()).collect();
            self.open_counts.retain(|k, _| keep.contains(k));
            if self.open_counts.len() > 2048 {
                let mut keys: Vec<String> = self.open_counts.keys().cloned().collect();
                keys.sort_unstable();
                for k in keys.into_iter().take(self.open_counts.len() - 2048) {
                    self.open_counts.remove(&k);
                }
            }
        }
        if let Some(backup) = self.desktop_backup.as_mut() {
            backup.truncate(4096);
            for b in backup.iter_mut() {
                b.x = b.x.clamp(-32768, 32768);
                b.y = b.y.clamp(-32768, 32768);
                if b.name.len() > 1024 {
                    b.name = b.name.chars().take(1024).collect();
                }
            }
        }
    }

    /// 用同一套 `sanitize` 规则整理一段围栏列表（布局快照里的 fences、配置里的 layouts），
    /// 保证这些「暂存数据」在应用前也不会夹带越界几何 / 重复 id / 超量数组。
    pub fn sanitize_layout_fences(fences: Vec<FenceConfig>) -> Vec<FenceConfig> {
        let mut tmp = Config { fences, ..Config::default() };
        tmp.sanitize();
        tmp.fences
    }
}
