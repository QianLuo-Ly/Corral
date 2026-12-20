//! Tab 组（对标 Fences 7 Tabbed Fences）：纯数据逻辑 + App 方法。
//!
//! - 合并判定：把一个围栏拖到/大幅重叠另一个同页、可见、未锁定围栏上时合并为标签组；
//! - 组内只有当前激活成员可见、可交互：激活状态只存运行时 `App::tab_active`（不写盘）；
//! - 非激活成员的归属图标真实位置停放到虚拟屏外（ListView 不在窗口客户区外绘制），
//!   不依赖 DLL 的整块 hidden 矩形（组内成员共享同一矩形，整块隐藏会误裁激活成员图标）；
//! - 标签条布局 `layout_tabs` 为纯函数，绘制（`paint::draw_tab_strip`）与命中测试共用。

use super::*;

/// 标签条左右让出的悬停控件区（≡ / × 控件占 `TITLE_CTRL_W`）加少量间距
pub const TAB_SIDE_PAD: i32 = TITLE_CTRL_W + 4;
/// 标签左右内边距
pub const TAB_PAD_X: i32 = 8;
/// 相邻标签间距
pub const TAB_GAP: i32 = 2;
/// 标签最小宽度（再多标签也确保每个都还能点中）
pub const TAB_MIN_W: i32 = 8;
/// 单个标签文本最大测量宽度（超长标题先截到该宽度以内，再按可用宽度截断）
pub const TAB_MAX_TEXT_PX: f32 = 132.0;

/// 标签条上的一个标签矩形（围栏局部坐标 x/w 与截断后的显示文本）
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabRect {
    /// 该标签对应的成员围栏 id
    pub id: u32,
    /// 标签左缘（相对围栏左缘，含标题栏阴影偏移前的内容坐标）
    pub x: i32,
    /// 标签宽度
    pub w: i32,
    /// 截断后的显示文本（可能带省略号）
    pub label: String,
}

/// 标签条输入项：(成员 id, 原始标题文本)
pub type TabLabel = (u32, String);

// ---------------------------------------------------------------- 纯函数：组一致性

/// 纯函数：组内成员下标（按配置顺序，越靠后越上层）
pub fn member_indices(group: u32, fences: &[FenceConfig]) -> Vec<usize> {
    if group == 0 {
        return Vec::new();
    }
    fences
        .iter()
        .enumerate()
        .filter(|(_, f)| f.tab_group == group)
        .map(|(i, _)| i)
        .collect()
}

/// 纯函数：group 是否是有效标签组（非 0 且至少 2 个成员）
pub fn tab_group_valid(group: u32, fences: &[FenceConfig]) -> bool {
    group != 0 && member_indices(group, fences).len() >= 2
}

/// 纯函数：组内当前激活成员 id。`active` 表中记录仍属该组则采用，否则回退配置顺序首个成员（稳定）。
pub fn resolve_active(group: u32, fences: &[FenceConfig], active: &HashMap<u32, u32>) -> u32 {
    let members = member_indices(group, fences);
    let Some(&first) = members.first() else {
        return 0;
    };
    if let Some(&aid) = active.get(&group)
        && members.iter().any(|&i| fences[i].id == aid) {
            return aid;
        }
    fences[first].id
}

/// 纯函数：围栏是否因「不是所在标签组的激活成员」而整体隐藏（非激活成员）。
pub fn is_hidden_member(f: &FenceConfig, fences: &[FenceConfig], active: &HashMap<u32, u32>) -> bool {
    if f.tab_group == 0 || !tab_group_valid(f.tab_group, fences) {
        return false;
    }
    resolve_active(f.tab_group, fences, active) != f.id
}

/// 纯函数：下一个可用的新标签组 id（>0，且大于现有最大组 id）
pub fn next_group_id(fences: &[FenceConfig]) -> u32 {
    let max = fences.iter().map(|f| f.tab_group).max().unwrap_or(0).min(1_000_000);
    let mut id = max.saturating_add(1).max(1);
    while id <= 1_000_000 && fences.iter().any(|f| f.tab_group == id) {
        id += 1;
    }
    if id > 1_000_000 { 0 } else { id }
}

/// 纯函数：清理不一致的标签组——成员少于 2 个，或同组成员不在同一页的组整组退回普通围栏。
/// 返回是否有围栏的 `tab_group` 被改动。
pub fn normalize_groups(fences: &mut [FenceConfig]) -> bool {
    let mut groups: HashMap<u32, Vec<usize>> = HashMap::new();
    for (i, f) in fences.iter().enumerate() {
        if f.tab_group != 0 {
            groups.entry(f.tab_group).or_default().push(i);
        }
    }
    let mut bad: HashSet<u32> = HashSet::new();
    for (g, idxs) in &groups {
        let page0 = fences[idxs[0]].page;
        if idxs.len() < 2 || idxs.iter().any(|&i| fences[i].page != page0) {
            bad.insert(*g);
        }
    }
    if bad.is_empty() {
        return false;
    }
    for f in fences.iter_mut() {
        if bad.contains(&f.tab_group) {
            f.tab_group = 0;
        }
    }
    true
}

// ---------------------------------------------------------------- 纯函数：合并判定 / 合并 / 拆组

/// 两矩形交叠面积（入参为 `(x, y, w, h)`，无交叠为 0）
pub fn overlap_area_xywh(a: (i32, i32, i32, i32), b: (i32, i32, i32, i32)) -> i64 {
    let iw = (a.0 + a.2).min(b.0 + b.2) - a.0.max(b.0);
    let ih = (a.1 + a.3).min(b.1 + b.3) - a.1.max(b.1);
    if iw > 0 && ih > 0 { iw as i64 * ih as i64 } else { 0 }
}

/// 纯函数：松手合并目标判定。从围栏列表里挑出被拖动围栏 `source` 落到或大幅重叠的合并目标：
/// - 排除自身、锁定、不同页、同组（已在同组无意义）、`eligible` 过滤掉的（隐藏 / 非激活成员）；
/// - 命中条件：光标点 `pt` 落在目标可见区域（按 `display_h()`：折叠只剩标题条），
///   或交叠面积 ≥ 两者较小面积的一半；
/// - 多个候选时：光标落内的优先，其次交叠面积大者优先，再按上层（列表靠后）优先。
pub fn pick_merge_target(
    fences: &[FenceConfig],
    source: &FenceConfig,
    pt: (i32, i32),
    eligible: impl Fn(&FenceConfig) -> bool,
) -> Option<u32> {
    let src_rect = (source.x, source.y, source.w, source.h);
    let src_area = (source.w as i64).max(0) * (source.h as i64).max(0);
    let mut best: Option<(bool, i64, usize, u32)> = None;
    for (i, f) in fences.iter().enumerate() {
        if f.id == source.id || f.locked || f.page != source.page {
            continue;
        }
        if f.tab_group != 0 && f.tab_group == source.tab_group {
            continue;
        }
        if !eligible(f) {
            continue;
        }
        let inter = overlap_area_xywh(src_rect, (f.x, f.y, f.w, f.h));
        let area = (f.w as i64).max(0) * (f.h as i64).max(0);
        let min_area = src_area.min(area).max(1);
        let inside = pt.0 >= f.x
            && pt.0 < f.x + f.w
            && pt.1 >= f.y
            && pt.1 < f.y + f.display_h();
        let big_overlap = inter * 2 >= min_area;
        if !inside && !big_overlap {
            continue;
        }
        let better = match best {
            None => true,
            Some((b_inside, b_inter, b_idx, _)) => {
                (inside, inter, i) > (b_inside, b_inter, b_idx)
            }
        };
        if better {
            best = Some((inside, inter, i, f.id));
        }
    }
    best.map(|b| b.3)
}

/// 纯函数：合并 `source_id` 所在组与 `target_id` 所在组：
/// - 目标已有有效标签组 → 并入目标组；否则源已有有效标签组 → 沿用源组 id；两边都未成组 → 用 `new_group`；
/// - 合并后所有成员 `tab_group` 相同，几何 (x, y, w, h) 与折叠态取 `shared`（被拖动围栏松手后的状态）；
/// - 至少要把 source 与 target 两个围栏纳入（成员数 < 2 或跨页 / 锁定 / 同组无变化返回 None）。
///
/// 返回 `(最终 group id, 成员 id 列表)`；成员的 `tab_active` 由调用方维护。
pub fn merge_groups(
    fences: &mut [FenceConfig],
    source_id: u32,
    target_id: u32,
    new_group: u32,
    shared: (i32, i32, i32, i32),
    shared_collapsed: bool,
) -> Option<(u32, Vec<u32>)> {
    if source_id == target_id || new_group > 1_000_000 {
        return None;
    }
    let sp = fences.iter().position(|f| f.id == source_id)?;
    let tp = fences.iter().position(|f| f.id == target_id)?;
    if fences[sp].page != fences[tp].page || fences[sp].locked || fences[tp].locked {
        return None;
    }
    let sg = fences[sp].tab_group;
    let tg = fences[tp].tab_group;
    let sg_valid = tab_group_valid(sg, fences);
    let tg_valid = tab_group_valid(tg, fences);
    if sg_valid && sg == tg {
        return None;
    }
    let group = if tg_valid {
        tg
    } else if sg_valid {
        sg
    } else if new_group != 0 {
        new_group
    } else {
        return None;
    };
    let mut members: Vec<u32> = Vec::new();
    for f in fences.iter_mut() {
        let in_src = sg_valid && sg != 0 && f.tab_group == sg;
        let in_dst = tg_valid && tg != 0 && f.tab_group == tg;
        if in_src || in_dst || f.id == source_id || f.id == target_id {
            f.tab_group = group;
            f.x = shared.0;
            f.y = shared.1;
            f.w = shared.2;
            f.h = shared.3;
            f.collapsed = shared_collapsed;
            members.push(f.id);
        }
    }
    if members.len() < 2 {
        return None;
    }
    Some((group, members))
}

/// 纯函数：把 group 的全部成员退回普通围栏（`tab_group = 0`），几何保持不变；返回成员 id 列表。
pub fn ungroup(fences: &mut [FenceConfig], group: u32) -> Vec<u32> {
    if group == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for f in fences.iter_mut() {
        if f.tab_group == group {
            f.tab_group = 0;
            out.push(f.id);
        }
    }
    out
}

// ---------------------------------------------------------------- 纯函数：标签条布局

/// 按像素宽度截断文本：能放下原样返回；否则逐字符收缩并追加省略号；连省略号都放不下返回空串。
pub fn fit_label(text: &str, max_px: f32, measure: &dyn Fn(&str) -> f32) -> String {
    let text = text.trim();
    if text.is_empty() || max_px <= 0.0 {
        return String::new();
    }
    if measure(text) <= max_px {
        return text.to_string();
    }
    let ell = "…";
    if measure(ell) > max_px {
        return String::new();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut n = chars.len();
    while n > 0 {
        let mut s: String = chars[..n].iter().collect();
        s.push_str(ell);
        if measure(&s) <= max_px {
            return s;
        }
        n -= 1;
    }
    String::new()
}

/// 纯函数：标题带内标签页签布局（围栏局部坐标 x / w，不区分标题栏在顶部还是底部——纵向位置由绘制 /
/// 命中按标题带 y 决定）。
/// - 左右各让出 `TAB_SIDE_PAD`（悬停控件区）；
/// - 标签文本先各自按 `TAB_MAX_TEXT_PX` 截断自然宽度 = 文本宽 + 两侧 `TAB_PAD_X`（下限 `TAB_MIN_W`）；
/// - 总宽（含间距）不超过可用宽度时整排水平居中；
/// - 超出时所有标签等宽收缩分摊（成员很多时先压缩间距再压宽度，保证标签条整体不越出围栏），文本按各自宽度截断加省略号。
pub fn layout_tabs(w: i32, labels: &[(u32, String)], measure: &dyn Fn(&str) -> f32) -> Vec<TabRect> {
    let n = labels.len();
    if n == 0 {
        return Vec::new();
    }
    let avail = (w - 2 * TAB_SIDE_PAD).max(0);
    if avail < TAB_MIN_W {
        return Vec::new();
    }
    // 自然宽度（文本先限到 TAB_MAX_TEXT_PX）
    let mut want: Vec<i32> = Vec::with_capacity(n);
    for (_, title) in labels {
        let t = title.trim();
        let natural_text = measure(t).clamp(0.0, TAB_MAX_TEXT_PX);
        let w = (natural_text.ceil() as i32) + 2 * TAB_PAD_X;
        want.push(w.max(TAB_MIN_W));
    }
    let gaps = (n as i32 - 1).max(0) * TAB_GAP;
    let total: i32 = want.iter().sum::<i32>() + gaps;
    let (start, widths, gap, shrunk): (i32, Vec<i32>, i32, bool) = if total <= avail {
        (TAB_SIDE_PAD + (avail - total) / 2, want, TAB_GAP, false)
    } else {
        // 等宽收缩分摊可用宽度：所有标签都保留（保证任意成员标签都能点到），文本按各自宽度截断。
        // 可用宽度连「1px 标签 + 间距」都放不下（成员极多）时先把标签间距压到 0 再算宽度，
        // 保证标签条整体不越出围栏矩形（越出的标签既画不出来也点不到）。
        let mut gap = TAB_GAP;
        let mut each = ((avail - gaps) / n as i32).max(1);
        if each * n as i32 + gaps > avail {
            gap = 0;
            each = (avail / n as i32).max(1);
        }
        (TAB_SIDE_PAD, vec![each; n], gap, true)
    };
    let mut out = Vec::with_capacity(n);
    let mut x = start;
    for (i, (id, title)) in labels.iter().enumerate() {
        let tw = widths[i];
        let max_text_px = if shrunk {
            ((tw - 2 * TAB_PAD_X) as f32).max(0.0)
        } else {
            TAB_MAX_TEXT_PX
        };
        let label = fit_label(title, max_text_px, measure);
        out.push(TabRect {
            id: *id,
            x,
            w: tw,
            label,
        });
        x += tw + gap;
    }
    out
}

// ---------------------------------------------------------------- App 方法

impl App {
    /// 组内当前激活成员 id：`tab_active` 记录有效则用它，否则取配置顺序首个成员（稳定）。
    pub fn tab_active_id(&self, group: u32, fences: &[FenceConfig]) -> u32 {
        resolve_active(group, fences, &self.tab_active)
    }

    /// 该围栏是否因「不是所在标签组的激活成员」而隐藏（非激活成员）。
    pub fn fence_tab_hidden(&self, f: &FenceConfig) -> bool {
        is_hidden_member(f, &self.cfg.fences, &self.tab_active)
    }

    /// 清理 `tab_active` 里已失效的组 / 成员记录
    pub fn prune_tab_active(&mut self) {
        let fences = &self.cfg.fences;
        self.tab_active.retain(|g, m| {
            tab_group_valid(*g, fences) && fences.iter().any(|f| f.tab_group == *g && f.id == *m)
        });
    }

    /// 重新校验标签组一致性（成员 <2 / 跨页拆组）并清理失效激活记录；返回是否有围栏 `tab_group` 变化。
    pub fn normalize_tab_groups(&mut self) -> bool {
        // 拆组（成员 <2 / 跨页）前先把各组激活成员的折叠态同步给全组，
        // 被拆成独立围栏的成员才不会带着过期的折叠态突然展开 / 收起
        let groups: Vec<u32> = {
            let mut seen = HashSet::new();
            self.cfg.fences.iter().map(|f| f.tab_group).filter(|g| *g != 0 && seen.insert(*g)).collect()
        };
        for g in groups {
            self.sync_group_collapsed_from_active(g);
        }
        let changed = normalize_groups(&mut self.cfg.fences);
        self.prune_tab_active();
        changed
    }

    /// 切换组内激活成员（纯数据，不渲染）：校验成员合法性；共享面板的折叠态沿用切换前激活成员；
    /// 返回是否真的发生了变化（已是该成员或参数非法返回 false）。
    pub fn set_tab_active(&mut self, group: u32, member_id: u32) -> bool {
        if !tab_group_valid(group, &self.cfg.fences) {
            return false;
        }
        if !self.cfg.fences.iter().any(|f| f.id == member_id && f.tab_group == group) {
            return false;
        }
        let old = self.tab_active_id(group, &self.cfg.fences);
        if old == member_id {
            return false;
        }
        let old_collapsed = self
            .cfg
            .fences
            .iter()
            .find(|f| f.id == old)
            .map(|f| f.collapsed)
            .unwrap_or(false);
        // 共享面板同一份折叠态：全组成员一起对齐到切换前激活成员的状态，
        // 非激活成员不能残留旧值（否则之后拆组 / 删掉激活成员时显隐会跳变）
        for f in &mut self.cfg.fences {
            if f.tab_group == group {
                f.collapsed = old_collapsed;
            }
        }
        self.tab_active.insert(group, member_id);
        true
    }

    /// 把指定围栏所在标签组拆组（所有成员 `tab_group = 0`、重置激活状态、几何保留）；返回成员 id 列表。
    pub fn ungroup_tabs(&mut self, fence_id: u32) -> Vec<u32> {
        let Some(group) = self.fence(fence_id).map(|f| f.tab_group) else {
            return Vec::new();
        };
        if group == 0 {
            return Vec::new();
        }
        // 拆组前把激活成员的折叠态同步给同组全部成员：非激活成员平时不参与卷折，
        // 折叠态可能过期，拆组后各自独立显示，必须沿用同一份共享折叠态
        self.sync_group_collapsed_from_active(group);
        let members = ungroup(&mut self.cfg.fences, group);
        self.tab_active.remove(&group);
        self.prune_tab_active();
        if !members.is_empty() {
            self.save();
        }
        members
    }

    /// 把标签组激活成员的折叠态同步给同组所有成员（组无效或无成员时无操作）。
    /// 共享面板只有一份折叠态：非激活成员跳过悬停卷折，容易残留旧值，
    /// 切换激活成员 / 拆组 / 删除成员 / 规范化之前都要靠它对齐。
    pub fn sync_group_collapsed_from_active(&mut self, group: u32) {
        if group == 0 || !tab_group_valid(group, &self.cfg.fences) {
            return;
        }
        let active = resolve_active(group, &self.cfg.fences, &self.tab_active);
        let Some(collapsed) = self.cfg.fences.iter().find(|f| f.id == active).map(|f| f.collapsed) else {
            return;
        };
        for f in &mut self.cfg.fences {
            if f.tab_group == group {
                f.collapsed = collapsed;
            }
        }
    }

    /// 把 (x, y, w, h, collapsed) 从 `source_id` 同步给同组全部成员（几何联动；非有效组只动自己）。
    pub fn sync_tab_group_geometry(&mut self, source_id: u32) -> bool {
        let Some(src) = self.fence(source_id).cloned() else {
            return false;
        };
        let group = src.tab_group;
        if group == 0 || !tab_group_valid(group, &self.cfg.fences) {
            return false;
        }
        let mut changed = false;
        for f in &mut self.cfg.fences {
            if f.tab_group == group
                && (f.x, f.y, f.w, f.h, f.collapsed) != (src.x, src.y, src.w, src.h, src.collapsed)
            {
                f.x = src.x;
                f.y = src.y;
                f.w = src.w;
                f.h = src.h;
                f.collapsed = src.collapsed;
                changed = true;
            }
        }
        changed
    }

    /// 按组内成员（`only_member = Some(id)` 时只看该成员）各自图标行数所需的围栏高度，
    /// 把共享几何高度长高到足够并同步全组（只增不减；受所在显示器工作区底边钳制，必要时整体上移）。
    /// 返回共享几何是否发生变化。
    pub fn ensure_tab_group_fits(&mut self, group: u32, only_member: Option<u32>) -> bool {
        let idxs = member_indices(group, &self.cfg.fences);
        if idxs.len() < 2 {
            return false;
        }
        let base = self.cfg.fences[idxs[0]].clone();
        let (x, y, w, h0) = (base.x, base.y, base.w, base.h);
        let mut need_max = h0;
        for &i in &idxs {
            let f = &self.cfg.fences[i];
            if let Some(m) = only_member
                && f.id != m {
                    continue;
                }
            let (cw, ch) = self.cell_for(f);
            let (cw, ch) = (cw.max(1), ch.max(1));
            let cols = ((w - 2 * CELL_PAD_X) / cw).max(1);
            let n = f.icons.len() as i32;
            let rows = if n == 0 { 0 } else { (n + cols - 1) / cols };
            let need = TITLE_H + CELL_PAD_TOP + rows * ch + CELL_PAD_BOTTOM;
            if need > need_max {
                need_max = need;
            }
        }
        if need_max <= h0 {
            return false;
        }
        let (_, wt, _, wb) = self.work_for_rect_xywh(x, y, w, need_max);
        let max_h = (wb - wt).max(MIN_H);
        let new_h = need_max.min(max_h);
        let mut new_y = y;
        if new_y + new_h > wb {
            new_y = (wb - new_h).max(wt);
        }
        for &i in &idxs {
            let f = &mut self.cfg.fences[i];
            f.y = new_y;
            f.h = new_h;
        }
        true
    }

    /// 松手合并：被拖动围栏 `source_id` 松手在 `pt`，若落到或大幅重叠另一个同页、可见、未锁定围栏，
    /// 则合并成标签组（目标已有组则并入）。共享几何采用被拖动围栏当前几何，并把高度长高到能容纳
    /// 组内所有成员的图标行；合并后激活成员 = 被拖动围栏。返回 `(group, 成员 id 列表)`。
    pub fn try_merge_tabs_on_drop(&mut self, source_id: u32, pt: (i32, i32)) -> Option<(u32, Vec<u32>)> {
        let source = self.fence(source_id)?.clone();
        if source.locked {
            return None;
        }
        let target_id = {
            let fences = &self.cfg.fences;
            let active = &self.tab_active;
            pick_merge_target(fences, &source, pt, |f| {
                !self.fence_quick_hidden(f)
                    && !self.fence_page_hidden(f)
                    && !is_hidden_member(f, fences, active)
            })?
        };
        let target_group = self.fence(target_id).map(|f| f.tab_group).unwrap_or(0);
        let shared = (source.x, source.y, source.w, source.h);
        let new_group = next_group_id(&self.cfg.fences);
        let (group, members) = merge_groups(
            &mut self.cfg.fences,
            source_id,
            target_id,
            new_group,
            shared,
            source.collapsed,
        )?;
        // 只作废参与合并的旧组激活记录，其他无关标签组的激活成员保持不变
        if source.tab_group != 0 {
            self.tab_active.remove(&source.tab_group);
        }
        if target_group != 0 && target_group != source.tab_group {
            self.tab_active.remove(&target_group);
        }
        self.tab_active.insert(group, source_id);
        self.prune_tab_active();
        // 共享矩形长高到容纳组内全部成员图标，保持全组几何一致
        self.ensure_tab_group_fits(group, None);
        self.save();
        Some((group, members))
    }

    /// 非激活成员图标在屏幕外的停放原点（虚拟桌面右下角之外足够远处，避免被 ListView 绘制）
    pub fn tab_park_origin(&self) -> (i32, i32) {
        let (vx, vy, vw, vh) = self.desktop_bounds();
        (vx.saturating_add(vw).saturating_add(2048), vy.saturating_add(vh).saturating_add(2048))
    }

    /// 非激活成员（tab-hidden）图标的屏幕外停放位置：按该围栏列数排成网格，
    /// 全部位于虚拟桌面之外；顺序与 `f.icons` 一一对应。
    pub fn tab_park_positions(&self, f: &FenceConfig) -> Vec<(i32, i32)> {
        let (ox, oy) = self.tab_park_origin();
        let cols = self.cols_for(f).max(1);
        let (cw, ch) = self.cell_for(f);
        let (cw, ch) = (cw.max(1), ch.max(1));
        f.icons
            .iter()
            .enumerate()
            .map(|(k, _)| {
                let k = k as i32;
                (ox + (k % cols) * cw, oy + (k / cols) * ch)
            })
            .collect()
    }

    /// 激活成员标签条输入：(每个标签的矩形与截断文本, 激活成员 id)；
    /// 非激活成员 / 非标签组 / 空标题组返回空。
    pub fn tab_strip(&self, f: &FenceConfig) -> (Vec<TabRect>, u32) {
        let group = f.tab_group;
        if group == 0 || !tab_group_valid(group, &self.cfg.fences) {
            return (Vec::new(), 0);
        }
        let active = resolve_active(group, &self.cfg.fences, &self.tab_active);
        if active != f.id {
            return (Vec::new(), 0);
        }
        let labels: Vec<TabLabel> = self
            .cfg
            .fences
            .iter()
            .filter(|g| g.tab_group == group)
            .map(|g| {
                let title = crate::paint::drawn_title(&g.title).unwrap_or(crate::paint::TITLE_PLACEHOLDER);
                (g.id, title.to_string())
            })
            .collect();
        let tabs = layout_tabs(f.w, &labels, &|s| crate::paint::title_text_width(s));
        (tabs, active)
    }
}

/// 测试辅助：取围栏的标签组 id（仅测试使用）
#[cfg(test)]
impl Config {
    fn fence_group(&self, id: u32) -> u32 {
        self.fences.iter().find(|f| f.id == id).map(|f| f.tab_group).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, PageConfig};

    fn fence(id: u32, x: i32, y: i32, w: i32, h: i32, n: usize) -> FenceConfig {
        FenceConfig {
            id,
            title: format!("Tab{id}"),
            x,
            y,
            w,
            h,
            icons: (0..n).map(|i| format!("n{id}_{i}")).collect(),
            ..Default::default()
        }
    }

    fn app_with(fences: Vec<FenceConfig>) -> App {
        crate::app::test_util::app_with_env(fences, true)
    }

    fn grouped_app() -> App {
        let mut a = fence(1, 100, 120, 400, 300, 3);
        a.title = "工作".into();
        a.tab_group = 9;
        let mut b = fence(2, 100, 120, 400, 300, 2);
        b.title = "游戏".into();
        b.tab_group = 9;
        app_with(vec![a, b])
    }

    #[test]
    fn active_defaults_to_first_config_member_and_override_switches_hidden() {
        let mut app = grouped_app();
        let f1 = app.fence(1).unwrap().clone();
        let f2 = app.fence(2).unwrap().clone();
        // 未记录激活成员 → 取配置顺序首个成员（id 1），另一个隐藏
        assert_eq!(app.tab_active_id(9, &app.cfg.fences), 1);
        assert!(!app.fence_tab_hidden(&f1));
        assert!(app.fence_tab_hidden(&f2));
        // 切换到成员 2
        assert!(app.set_tab_active(9, 2));
        assert_eq!(app.tab_active_id(9, &app.cfg.fences), 2);
        assert!(app.fence_tab_hidden(&f1));
        assert!(!app.fence_tab_hidden(&f2));
        // 已经是激活成员 / 非法成员 / 非法组 → 不改
        assert!(!app.set_tab_active(9, 2));
        assert!(!app.set_tab_active(9, 77));
        assert!(!app.set_tab_active(123, 1));
        // tab_active 指向已不存在的成员 → 回退配置顺序首个
        app.tab_active.insert(9, 999);
        assert_eq!(app.tab_active_id(9, &app.cfg.fences), 1);
        // 普通围栏永不隐藏
        let mut plain = fence(5, 600, 120, 300, 300, 1);
        plain.tab_group = 0;
        assert!(!app.fence_tab_hidden(&plain));
    }

    #[test]
    fn pick_merge_target_checks_overlap_cursor_page_lock_and_hidden() {
        let mut src = fence(1, 100, 100, 300, 300, 1);
        src.title = "src".into();
        // 2: 同页大幅重叠（交叠 > 50% 较小面积）；3: 异页重叠；4: 锁定重叠；5: 只沾一点边且光标不在内
        let mut d2 = fence(2, 130, 130, 300, 300, 1);
        d2.title = "dst".into();
        let mut d3 = fence(3, 100, 100, 300, 300, 1);
        d3.page = 2;
        let mut d4 = fence(4, 100, 100, 300, 300, 1);
        d4.locked = true;
        let d5 = fence(5, 380, 100, 300, 300, 1); // 交叠宽 20、高 300 = 6000 < 半面积 45000
        let fences = vec![d2, d3, d4, d5.clone()];
        let all = |_: &FenceConfig| true;
        // 光标在交叠区外但大幅重叠仍命中 2
        assert_eq!(pick_merge_target(&fences, &src, (150, 150), all), Some(2));
        // 排除 2 后：3 异页 / 4 锁定 / 5 交叠不足且光标不在内 → None
        let no2 = |f: &FenceConfig| f.id != 2;
        assert_eq!(pick_merge_target(&fences, &src, (150, 150), no2), None);
        // 光标落在 5 的可见区域内 → 即使交叠很小也命中 5（折叠态只认标题条：y=100 在标题条内）
        let no234 = |f: &FenceConfig| f.id == 5;
        assert_eq!(pick_merge_target(&fences, &src, (450, 110), no234), Some(5));
        let mut d5c = d5.clone();
        d5c.collapsed = true;
        let only5 = [d5c];
        // 折叠目标：y=110 落在标题条(高 36)内命中；y=250 在其不可见下半区不命中
        assert_eq!(pick_merge_target(&only5, &src, (450, 110), all), Some(5));
        assert_eq!(pick_merge_target(&only5, &src, (450, 250), all), None);
        // 自身永不作为目标
        let only_self = [src.clone()];
        assert_eq!(pick_merge_target(&only_self, &src, (200, 200), all), None);
    }

    #[test]
    fn merge_creates_new_group_and_shares_dragged_geometry() {
        let mut fences = vec![fence(1, 100, 100, 300, 300, 1), fence(2, 140, 120, 320, 280, 2)];
        let shared = (fences[0].x, fences[0].y, fences[0].w, fences[0].h);
        let (group, members) = merge_groups(&mut fences, 1, 2, 5, shared, false).unwrap();
        assert_eq!(group, 5);
        assert_eq!(members, vec![1, 2]);
        for f in &fences {
            assert_eq!(f.tab_group, 5);
            assert_eq!((f.x, f.y, f.w, f.h), shared);
        }
        // 已是同组再加合并 → 无变化
        assert!(merge_groups(&mut fences, 1, 2, 6, shared, false).is_none());
        // 不同页 / 锁定拒绝
        let mut cross = vec![fence(1, 100, 100, 300, 300, 1), {
            let mut f = fence(2, 100, 100, 300, 300, 1);
            f.page = 3;
            f
        }];
        assert!(merge_groups(&mut cross, 1, 2, 5, shared, false).is_none());
        let mut locked = vec![fence(1, 100, 100, 300, 300, 1), {
            let mut f = fence(2, 100, 100, 300, 300, 1);
            f.locked = true;
            f
        }];
        assert!(merge_groups(&mut locked, 1, 2, 5, shared, false).is_none());
    }

    #[test]
    fn merge_into_existing_group_absorbs_whole_source_group() {
        // 源组 {1,2}，目标组 {3,4}：拖 1 到 3 → 全部并入目标组 7，几何取源（1）松手后的矩形
        let mut fences = vec![
            { let mut f = fence(1, 100, 100, 300, 300, 1); f.tab_group = 5; f },
            { let mut f = fence(2, 100, 100, 300, 300, 1); f.tab_group = 5; f },
            { let mut f = fence(3, 500, 100, 340, 300, 1); f.tab_group = 7; f },
            { let mut f = fence(4, 500, 100, 340, 300, 1); f.tab_group = 7; f },
        ];
        let shared = (500, 100, 300, 300);
        let (group, members) = merge_groups(&mut fences, 1, 3, 99, shared, false).unwrap();
        assert_eq!(group, 7);
        assert_eq!(members, vec![1, 2, 3, 4]);
        assert!(fences.iter().all(|f| f.tab_group == 7 && (f.x, f.y, f.w, f.h) == shared));
    }

    #[test]
    fn sanitize_breaks_cross_page_and_single_member_tab_groups() {
        let mut cfg = Config::default();
        // 组 3：同页 0 两个成员 → 保留；组 4：成员跨页 0/2 → 整组拆掉；组 5：只有 1 个成员 → 拆掉
        let mk = |id: u32, page: u32, group: u32| {
            let mut f = fence(id, 100 * id as i32, 100, 300, 300, 1);
            f.page = page;
            f.tab_group = group;
            f
        };
        cfg.fences = vec![mk(1, 0, 3), mk(2, 0, 3), mk(3, 0, 4), mk(4, 2, 4), mk(5, 0, 5)];
        cfg.pages.push(PageConfig { id: 2, name: "桌面 2".into() });
        cfg.sanitize();
        assert_eq!(cfg.fence_group(1), 3);
        assert_eq!(cfg.fence_group(2), 3);
        assert_eq!(cfg.fence_group(3), 0);
        assert_eq!(cfg.fence_group(4), 0);
        assert_eq!(cfg.fence_group(5), 0);
    }

    #[test]
    fn assign_fence_page_splits_group_and_clears_active() {
        let mut app = grouped_app();
        let pid = app.add_page();
        app.tab_active.insert(9, 1);
        assert!(app.assign_fence_page(2, pid));
        // 移页导致同组跨页 → 整组拆掉
        assert!(app.cfg.fences.iter().all(|f| f.tab_group == 0));
        assert!(app.tab_active.is_empty());
        assert!(!app.fence_tab_hidden(&app.fence(1).unwrap().clone()));
        assert!(!app.fence_tab_hidden(&app.fence(2).unwrap().clone()));
        assert_eq!(app.fence(2).unwrap().page, pid);
    }

    #[test]
    fn layout_tabs_centers_truncates_and_keeps_all_tabs_clickable() {
        // 每字符 10px 的假字体
        let measure = |s: &str| s.chars().count() as f32 * 10.0;
        // 宽 600：两侧各让 32 → 可用 536；两个短标题居中
        let labels = vec![(1u32, "工作".to_string()), (2, "abcd".to_string())];
        let rects = layout_tabs(600, &labels, &measure);
        assert_eq!(rects.len(), 2);
        assert!(rects[0].x >= TAB_SIDE_PAD && rects[1].x + rects[1].w <= 600 - TAB_SIDE_PAD);
        assert!(rects[0].x + rects[0].w + TAB_GAP <= rects[1].x);
        // 居中：左右留白相等（±1px）
        let left_gap = rects[0].x - TAB_SIDE_PAD;
        let right_gap = (600 - TAB_SIDE_PAD) - (rects[1].x + rects[1].w);
        assert!((left_gap - right_gap).abs() <= 1);
        // 短标题不截断
        assert_eq!(rects[0].label, "工作");
        assert_eq!(rects[1].label, "abcd");
        // 超长标题：单个标签受 TAB_MAX_TEXT_PX 限制截断并带省略号
        let long = "这是一个非常非常非常非常非常非常长的标签标题";
        let rects = layout_tabs(600, &[(1, long.to_string())], &measure);
        assert_eq!(rects.len(), 1);
        assert!(rects[0].label.ends_with('…'), "超长标题应截断: {}", rects[0].label);
        assert!(measure(&rects[0].label) <= TAB_MAX_TEXT_PX + 0.01);
        assert!(rects[0].x >= TAB_SIDE_PAD && rects[0].x + rects[0].w <= 600 - TAB_SIDE_PAD);
        // 很多标签窄围栏：等宽收缩，全部保留且都在可用区内、互不重叠
        let many: Vec<(u32, String)> = (0..7).map(|i| (i + 1, format!("标签{i}号"))).collect();
        let rects = layout_tabs(240, &many, &measure);
        assert_eq!(rects.len(), 7);
        let mut prev_end = 0;
        for (i, r) in rects.iter().enumerate() {
            assert!(r.w >= TAB_MIN_W, "标签宽度过小: {r:?}");
            assert!(r.x >= TAB_SIDE_PAD, "越出左侧留白: {r:?}");
            assert!(r.x + r.w <= 240 - TAB_SIDE_PAD, "越出右侧留白: {r:?}");
            if i > 0 {
                assert!(r.x >= prev_end + TAB_GAP - 1, "标签重叠: {r:?}");
            }
            prev_end = r.x + r.w;
        }
        // 过窄连一个最小标签都放不下 → 不产出标签
        assert!(layout_tabs(40, &many, &measure).is_empty());
    }

    #[test]
    fn icon_positions_park_hidden_member_offscreen_and_active_uses_shared_grid() {
        let app = grouped_app();
        let f1 = app.fence(1).unwrap().clone(); // 激活（默认首个）
        let f2 = app.fence(2).unwrap().clone(); // 隐藏
        let (vx, vy, vw, vh) = app.desktop_bounds();
        let (right, bottom) = (vx + vw, vy + vh);
        // 激活成员图标在围栏共享格子内
        let act = app.icon_cell_positions(&f1);
        assert_eq!(act.len(), 3);
        for (x, y) in &act {
            assert!(*x >= f1.x && *x < f1.x + f1.w, "激活图标应在围栏内: {x}");
            assert!(*y >= f1.y && *y < f1.y + f1.h, "激活图标应在围栏内: {y}");
        }
        // 非激活成员图标全部停放到虚拟桌面之外，且各不相同（按网格排开）
        let parked = app.icon_cell_positions(&f2);
        assert_eq!(parked.len(), 2);
        for (x, y) in &parked {
            assert!(*x >= right || *y >= bottom, "非激活图标应停放到屏幕外: ({x},{y})");
            assert!(*x < 0 || *x >= right || *y < 0 || *y >= bottom);
        }
        assert_ne!(parked[0], parked[1]);
        // 激活成员/非激活成员都不应在围栏共享矩形内（停放点绝不落在共享面板范围）
        assert!(parked.iter().all(|(x, y)| !(*x >= f2.x && *x < f2.x + f2.w && *y >= f2.y && *y < f2.y + f2.h)));
    }

    #[test]
    fn hit_test_returns_tab_for_inactive_and_titletext_for_active_label() {
        let mut app = grouped_app();
        // 加宽让两个标签都放得下
        for f in &mut app.cfg.fences {
            f.w = 460;
        }
        let active = app.fence(1).unwrap().clone();
        let hidden = app.fence(2).unwrap().clone();
        let (tabs, act) = app.tab_strip(&active);
        assert_eq!(act, 1);
        assert_eq!(tabs.len(), 2);
        let t1 = tabs.iter().find(|t| t.id == 1).unwrap().clone();
        let t2 = tabs.iter().find(|t| t.id == 2).unwrap().clone();
        let y = active.y + TITLE_H / 2;
        // 非激活标签 → Tab(目标成员 id)
        let h2 = app.hit_test((active.x + t2.x + t2.w / 2, y));
        assert_eq!(h2, Some((1, HitKind::Tab(2))));
        // 激活标签文字 → TitleText（单击改名候选，不拖动）
        let h1 = app.hit_test((active.x + t1.x + t1.w / 2, y));
        assert_eq!(h1, Some((1, HitKind::TitleText)));
        // 标签条两侧留白（悬停控件区）→ Title（可拖动的空白区）
        let blank = app.hit_test((active.x + TITLE_CTRL_W / 2, y));
        assert_eq!(blank, Some((1, HitKind::Title)));
        // 非激活成员自身矩形上的点：命中的是激活成员（隐藏成员不参与命中）
        assert_eq!(app.hit_test((hidden.x + hidden.w / 2, hidden.y + 150)).map(|(id, _)| id), Some(1));
        // 内容区 → Body
        assert_eq!(app.hit_test((active.x + 30, active.y + 150)).map(|(id, k)| (id, k == HitKind::Body)), Some((1, true)));
    }

    #[test]
    fn drag_and_resize_sync_shared_geometry_across_group() {
        let mut app = grouped_app();
        let f1 = app.fence(1).unwrap().clone();
        app.begin_drag(1, DragKind::Move, (f1.x + 20, f1.y + 10));
        app.apply_drag((f1.x + 120, f1.y + 70), false);
        let (a, b) = (app.fence(1).unwrap().clone(), app.fence(2).unwrap().clone());
        assert_eq!((a.x, a.y, a.w, a.h), (b.x, b.y, b.w, b.h));
        assert_ne!((a.x, a.y), (f1.x, f1.y));
        // 缩放同样同步给组内非激活成员（先把非激活成员挪远，避免防重叠把缩放边挡住）
        app.drag = None;
        app.cfg.fences[1].x = 1200;
        app.cfg.fences[1].y = 600;
        let a0 = app.fence(1).unwrap().clone();
        app.begin_drag(1, DragKind::Resize(crate::app::EDGE_R), (a0.x + a0.w, a0.y + 40));
        app.apply_drag((a0.x + a0.w + 100, a0.y + 40), false);
        let (a, b) = (app.fence(1).unwrap().clone(), app.fence(2).unwrap().clone());
        assert_eq!((a.x, a.y, a.w, a.h), (b.x, b.y, b.w, b.h));
        assert_ne!(a.w, a0.w);
    }

    #[test]
    fn switching_to_member_with_more_icons_grows_shared_geometry_for_whole_group() {
        // 两成员共享 2 列宽 214：成员 2 有 12 个图标（6 行），共享高度 200 放不下
        let mut a = fence(1, 100, 100, 206, 200, 2);
        a.tab_group = 3;
        let mut b = fence(2, 100, 100, 206, 200, 12);
        b.tab_group = 3;
        let mut app = app_with(vec![a, b]);
        assert!(app.set_tab_active(3, 2));
        assert!(app.ensure_tab_group_fits(3, Some(2)));
        let f1 = app.fence(1).unwrap().clone();
        let f2 = app.fence(2).unwrap().clone();
        let (cw, ch) = app.cell_for(&f2);
        let cols = ((206 - 2 * CELL_PAD_X) / cw).max(1);
        let rows = (12 + cols - 1) / cols;
        let need = TITLE_H + CELL_PAD_TOP + rows * ch + CELL_PAD_BOTTOM;
        assert_eq!(f1.h, need);
        assert_eq!((f1.x, f1.y, f1.w, f1.h), (f2.x, f2.y, f2.w, f2.h));
        // 已足够时不再变化
        assert!(!app.ensure_tab_group_fits(3, Some(2)));
    }

    #[test]
    fn drop_merge_on_app_merges_and_activates_dragged_fence() {
        // 拖动围栏 1 落到围栏 2 上：合并、共享几何为被拖动围栏松手后几何、激活 = 1
        let mut app = app_with(vec![
            fence(1, 100, 100, 300, 300, 2),
            fence(2, 150, 130, 360, 300, 2),
        ]);
        let (group, members) = app.try_merge_tabs_on_drop(1, (200, 200)).unwrap();
        assert_eq!(members, vec![1, 2]);
        assert!(group != 0);
        let f1 = app.fence(1).unwrap().clone();
        let f2 = app.fence(2).unwrap().clone();
        assert_eq!(f1.tab_group, group);
        assert_eq!(f2.tab_group, group);
        assert_eq!((f2.x, f2.y, f2.w, f2.h), (f1.x, f1.y, f1.w, f1.h));
        assert_eq!(app.tab_active_id(group, &app.cfg.fences), 1);
        assert!(app.fence_tab_hidden(&f2));
        assert!(!app.fence_tab_hidden(&f1));
        // 拆组：成员复位为普通围栏，激活表清空，几何保留
        let members = app.ungroup_tabs(2);
        assert_eq!(members.len(), 2);
        assert!(app.cfg.fences.iter().all(|f| f.tab_group == 0));
        assert!(app.tab_active.is_empty());
        assert_eq!((app.fence(1).unwrap().x, app.fence(1).unwrap().y), (f1.x, f1.y));
    }

    #[test]
    fn layout_tabs_many_labels_stay_inside_fence_when_gap_must_shrink() {
        let measure = |s: &str| s.chars().count() as f32 * 10.0;
        // 最小宽度围栏 200：可用 136px；60 个标签按「2px 间距 + 至少 1px 宽」会占 178px 越界
        let labels: Vec<(u32, String)> = (0..60).map(|i| (i + 1, format!("成员{i}"))).collect();
        let rects = layout_tabs(200, &labels, &measure);
        assert_eq!(rects.len(), 60);
        for (i, r) in rects.iter().enumerate() {
            assert!(r.w >= 1, "标签宽度至少 1px: {r:?}");
            assert!(r.x >= TAB_SIDE_PAD, "越出左侧留白: {r:?}");
            assert!(r.x + r.w <= 200 - TAB_SIDE_PAD, "越出右侧留白: {r:?}");
            if i > 0 {
                assert!(r.x >= rects[i - 1].x + rects[i - 1].w, "标签重叠: {r:?}");
            }
        }
        // 每个成员 id 都还在标签条上（可点击切换）
        assert!(labels.iter().all(|(id, _)| rects.iter().any(|r| r.id == *id)));
    }

    #[test]
    fn switching_or_ungrouping_syncs_shared_collapsed_to_all_members() {
        let mut app = grouped_app();
        app.tab_active.insert(9, 1);
        // 激活成员被卷起，非激活成员还留着旧折叠态
        app.cfg.fences[0].collapsed = true;
        app.cfg.fences[1].collapsed = false;
        assert!(app.set_tab_active(9, 2));
        assert!(app.cfg.fences.iter().all(|f| f.collapsed), "切标签后全组折叠态应一致");
        // 模拟展开后再次只保留一个成员的不同折叠态，再拆组
        app.cfg.fences[1].collapsed = false;
        let members = app.ungroup_tabs(1);
        assert_eq!(members.len(), 2);
        assert!(app.cfg.fences.iter().all(|f| !f.collapsed), "拆组后所有成员沿用激活成员折叠态");
        // 跨页拆组同样对齐
        let mut app = grouped_app();
        let pid = app.add_page();
        app.cfg.fences[0].collapsed = true;
        app.cfg.fences[1].collapsed = false;
        let g = app.cfg.fences[0].tab_group;
        app.tab_active.insert(g, 1);
        assert!(app.assign_fence_page(2, pid));
        assert!(app.cfg.fences.iter().all(|f| f.tab_group == 0));
        assert!(app.cfg.fences.iter().all(|f| f.collapsed), "跨页拆组后折叠态也应一致");
    }

    #[test]
    fn refresh_rollup_keeps_group_members_collapsed_in_sync() {
        use crate::config::set_edge_tops;
        let mut app = grouped_app();
        for f in &mut app.cfg.fences {
            f.y = 0;
        }
        set_edge_tops(vec![0]);
        app.cfg.settings.rollup_enabled = true;
        // 悬停激活成员 → 展开，非激活成员也同步成展开
        app.refresh_rollup(1);
        assert!(app.cfg.fences.iter().all(|f| !f.collapsed));
        assert!(app.cfg.fences.iter().all(|f| f.collapsed == app.cfg.fences[0].collapsed));
        // 移开悬停 → 卷起，全组一致
        app.rollup_anims.clear();
        app.refresh_rollup(0);
        assert!(app.cfg.fences.iter().all(|f| f.collapsed));
    }

    #[test]
    fn switching_tabs_takes_collapsed_from_previous_active_and_rejects_foreign_member() {
        let mut app = grouped_app();
        // 第三个围栏在别的组里：不能把它设进 9 号组
        let mut other = fence(3, 800, 100, 300, 200, 1);
        other.tab_group = 12;
        let mut other2 = fence(4, 800, 100, 300, 200, 1);
        other2.tab_group = 12;
        app.cfg.fences.push(other);
        app.cfg.fences.push(other2);
        app.tab_active.insert(9, 1);
        app.cfg.fences[0].collapsed = true; // 当前激活成员 1 已折叠
        app.cfg.fences[1].collapsed = false; // 非激活成员残留旧值
        assert!(!app.set_tab_active(9, 3), "别组成员不能设为激活");
        assert!(!app.set_tab_active(9, 0));
        assert!(!app.set_tab_active(10, 1), "无效组不能切换");
        // 切到 2：沿用切换前激活成员 1 的折叠态 true 给全组（其余无关组不受影响）
        assert!(app.set_tab_active(9, 2));
        assert!(app.cfg.fences[..2].iter().all(|f| f.collapsed));
        assert!(app.cfg.fences[2..].iter().all(|f| !f.collapsed));
        // 激活成员 2 展开后切回 1：全组跟随展开
        app.cfg.fences[1].collapsed = false;
        assert!(app.set_tab_active(9, 1));
        assert!(app.cfg.fences[..2].iter().all(|f| !f.collapsed));
    }

    #[test]
    fn normalize_and_next_group_id_boundaries() {
        let mut fences = vec![
            FenceConfig { id: 1, tab_group: 4, ..Default::default() },
            FenceConfig { id: 2, tab_group: 4, ..Default::default() },
        ];
        assert_eq!(next_group_id(&fences), 5);
        // 中间有空号也取最大值 +1，保证不会与现有组冲突
        fences[1].tab_group = 9;
        assert_eq!(next_group_id(&fences), 10);
        // 达到上限 1_000_000 后再无可用组 id → 0（调用方拒绝新建组）
        let capped = vec![FenceConfig { id: 1, tab_group: 1_000_000, ..Default::default() }];
        assert_eq!(next_group_id(&capped), 0);
        // normalize_groups：跨页 / 单成员清理，返回是否有变化；幂等
        let mut mixed = vec![
            FenceConfig { id: 1, tab_group: 3, page: 0, ..Default::default() },
            FenceConfig { id: 2, tab_group: 3, page: 0, ..Default::default() },
            FenceConfig { id: 3, tab_group: 3, page: 1, ..Default::default() },
            FenceConfig { id: 4, tab_group: 8, page: 0, ..Default::default() },
        ];
        assert!(normalize_groups(&mut mixed));
        assert!(mixed.iter().all(|f| f.tab_group == 0));
        assert!(!normalize_groups(&mut mixed));
    }

    #[test]
    fn ensure_tab_group_fits_moves_group_up_inside_work_and_caps_to_work_height() {
        // 围栏放在工作区底部：长高后底边超出 1080 → 整组上移，仍完整留在工作区
        let mut a = fence(1, 100, 900, 206, 120, 2);
        a.tab_group = 3;
        let mut b = fence(2, 100, 900, 206, 120, 20);
        b.tab_group = 3;
        let mut app = app_with(vec![a, b]);
        assert!(app.ensure_tab_group_fits(3, None));
        let f1 = app.fence(1).unwrap().clone();
        let f2 = app.fence(2).unwrap().clone();
        assert_eq!((f1.x, f1.y, f1.w, f1.h), (f2.x, f2.y, f2.w, f2.h));
        assert!(f1.y >= 0 && f1.y + f1.h <= 1080, "长高后必须完整在工作区内: {f1:?}");
        // 图标极多需要的理想高度超过工作区高度：高度封顶在工作区高度，不越界
        let mut c = fence(1, 100, 900, 206, 120, 2);
        c.tab_group = 3;
        let mut d = fence(2, 100, 900, 206, 120, 500);
        d.tab_group = 3;
        let mut app = app_with(vec![c, d]);
        let _ = app.ensure_tab_group_fits(3, Some(2));
        let f = app.fence(1).unwrap().clone();
        assert_eq!(f.h, 1080);
        assert_eq!(f.y, 0);
    }
}
