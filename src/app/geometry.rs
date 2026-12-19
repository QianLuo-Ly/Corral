use super::*;
use super::layout::{self, Rect};

/// 图标拖动时的落点高亮结果（屏幕坐标）：悬停围栏 id、目标格下标、目标格矩形、
/// 以及所在围栏的有效底色（平台层据此提亮渲染高亮卡片）。纯几何结果，不涉及窗口状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DropHover {
    pub fence_id: u32,
    /// 目标格在围栏 `icons` 列表里的下标（0-based，与围栏内拖拽排序的落点下标一致）
    pub index: i32,
    /// 目标格内高亮卡片的屏幕矩形 (x, y, w, h)（围绕图标可视盒居中），已与围栏可见内容区求交
    pub rect: (i32, i32, i32, i32),
    /// 所在围栏有效底色（custom_color / 预设色经色相/饱和度/亮度调整后的结果）
    pub color: [u8; 3],
}

/// 溢出滚动几何度量：返回 (列数, 总行数, 可见行数, 最大滚动行)。
///
/// - `cols`：按围栏宽度与有效格步进（含 spacing_scale）能放几列（至少 1）；
/// - `total_rows`：归属图标按 `cols` 排布的总行数；
/// - `vis_rows`：展开态高度 `f.h` 扣掉标题带与上下留白后能完整容纳的行数（至少 1）；
/// - `max_scroll`：可滚动的最大起始行（总行数不超过可见行数时为 0，即无需滚动）。
pub fn scroll_metrics(f: &FenceConfig, cell_w: i32, cell_h: i32) -> (i32, i32, i32, i32) {
    let cw = cell_w.max(1);
    let ch = cell_h.max(1);
    let cols = ((f.w - 2 * CELL_PAD_X) / cw).max(1);
    let n = f.icons.len() as i32;
    let total_rows = if n == 0 { 0 } else { (n + cols - 1) / cols };
    let body_h = (f.h - TITLE_H - CELL_PAD_TOP - CELL_PAD_BOTTOM).max(0);
    let vis_rows = (body_h / ch).max(1);
    let max_scroll = (total_rows - vis_rows).max(0);
    (cols, total_rows, vis_rows, max_scroll)
}

/// 滚动行钳制到 `[0, max(0, total_rows - vis_rows)]`（不越界、不把可见行滚空）
pub fn clamp_scroll_row(scroll: i32, total_rows: i32, vis_rows: i32) -> i32 {
    scroll.clamp(0, (total_rows - vis_rows.max(1)).max(0))
}

/// 滚轮增量 `delta`（WHEEL_DELTA=120 的倍数，正数向上）对应的新滚动行：
/// 每个滚轮刻格滚 1 行（高精度滚轮按 120 向上取整），向上滚减行、向下滚加行，结果仍夹紧。
pub fn scroll_for_wheel(scroll: i32, delta: i32, total_rows: i32, vis_rows: i32) -> i32 {
    if delta == 0 {
        return clamp_scroll_row(scroll, total_rows, vis_rows);
    }
    let notches = ((delta.abs() + 119) / 120).max(1);
    let next = if delta > 0 { scroll - notches } else { scroll + notches };
    clamp_scroll_row(next, total_rows, vis_rows)
}

/// 被滚出可见区（溢出隐藏）的归属图标统一停放的屏幕坐标：围栏左上角内侧。
/// 停在面板覆盖区域内，既不参与可见格子排布，也不会落到桌面上露出来。
pub fn icon_park_pos(f: &FenceConfig) -> (i32, i32) {
    (f.x + ICON_PARK_OFFSET.0, f.y + ICON_PARK_OFFSET.1)
}

/// 落点高亮卡片在目标格内的屏幕矩形（x, y, w, h）：尺寸对齐 Explorer 的项选框——
/// 宽 `min(vw+16, cw-2)`（实测 76px @100% DPI）、高 `ch-2`（盖住图标 + 两行标签）；
/// 水平以图标本体盒中心（`cell_x + icon_center_offset(vw)`，100% DPI 为 +24）居中，
/// 垂直以格中心居中。不能拿整格或按可视宽中点（+30）居中：列步进比 48px 图标盒宽得多，
/// 卡片会偏右 6px；高度 `ch-8` 还会切掉第二行标签。
pub fn drop_card_rect(cell_x: i32, cell_y: i32, cw: i32, ch: i32, vw: i32) -> (i32, i32, i32, i32) {
    let cw = cw.max(1);
    let ch = ch.max(1);
    let vw = vw.max(1);
    let pw = (vw + 16).min(cw.saturating_sub(2)).max(1);
    let ph = (ch - 2).max(1);
    let icon_cx = super::appearance::icon_center_offset(vw);
    (cell_x + icon_cx - pw / 2, cell_y + (ch - ph) / 2, pw, ph)
}

/// 按溢出滚动规划每颗归属图标的屏幕坐标（与 `icon_cell_positions` 同一套网格）：
/// - 当前可见行 `scroll..scroll+vis_rows` 映射到 `(row - scroll)` 对应的屏幕行（滚动后上移整行）；
/// - 其余行（滚出可见区）统一停放到 `icon_park_pos`，由裁剪 / keep 集合排除隐藏；
/// - 所有行都放得下（`max_scroll == 0`）时与旧版逐格布局完全一致（scroll 恒为 0，无停放点）。
pub fn plan_fence_layout(f: &FenceConfig, cell_w: i32, cell_h: i32, visual_w: i32) -> Vec<(i32, i32)> {
    let cw = cell_w.max(1);
    let ch = cell_h.max(1);
    let (cols, total_rows, vis_rows, _max_scroll) = scroll_metrics(f, cw, ch);
    let scroll = clamp_scroll_row(f.scroll_row, total_rows, vis_rows);
    let gx = f.x + super::appearance::grid_left_offset(f.w, cols, cw, visual_w);
    let top = f.y + f.content_top_offset() + CELL_PAD_TOP;
    let park = icon_park_pos(f);
    (0..f.icons.len())
        .map(|k| {
            let k = k as i32;
            let row = k / cols;
            if row < scroll || row >= scroll + vis_rows {
                park
            } else {
                (gx + (k % cols) * cw, top + (row - scroll) * ch)
            }
        })
        .collect()
}

impl App {
    // ---------------------------------------------------------------- 几何 / 布局

    /// 矩形 (x, y, w, h) 所在显示器的工作区 (left, top, right, bottom)；
    /// 没有显示器数据时退回主屏 `work_area`（兼容无显示器快照的旧路径与单测）。
    pub(crate) fn work_for_rect_xywh(&self, x: i32, y: i32, w: i32, h: i32) -> (i32, i32, i32, i32) {
        crate::platform::work_for_rect(&self.monitors, (x, y, x + w, y + h), self.work_area)
    }

    /// 虚拟桌面范围 (left, top, right, bottom)：所有显示器并集；无显示器数据时退回主屏 0..screen
    pub(crate) fn desktop_bounds(&self) -> (i32, i32, i32, i32) {
        if self.monitors.is_empty() {
            return (0, 0, self.screen.0, self.screen.1);
        }
        let (vx, vy, vw, vh) = crate::platform::virtual_screen_of(&self.monitors);
        (vx, vy, vx + vw, vy + vh)
    }

    /// 一个围栏当前能放几列图标（按该围栏的有效格子步进，含 spacing_scale 缩放）
    pub fn cols_for(&self, f: &FenceConfig) -> i32 {
        let (cw, _) = self.cell_for(f);
        ((f.w - 2 * CELL_PAD_X) / cw.max(1)).max(1)
    }

    /// 图标在桌面上实际绘制的可视宽度（与 `appearance::icon_visual_w` 同一套换算）
    fn icon_visual_w(&self) -> i32 {
        super::appearance::icon_visual_w(self.cell_w)
    }

    /// 图标网格的左边缘（第一颗图标的项左上角，也即其可视盒左边缘）：
    /// 按列数把整排图标的**实际可视范围**整体水平居中，左右留白相等。
    /// 实际可视范围以 `icon_center_offset` 为中心（100% DPI 项坐标 +24，不是可视宽 60 的中点 +30），
    /// 所以网格原点要按 `appearance::grid_left_offset` 补偿半宽差，不能直接取 `(w - span)/2`。
    pub fn grid_left(&self, f: &FenceConfig) -> i32 {
        let cols = self.cols_for(f);
        let (cw, _) = self.cell_for(f);
        f.x + super::appearance::grid_left_offset(f.w, cols, cw, self.icon_visual_w())
    }

    /// 围栏当前可见高度：折叠态只剩标题条，卷起/展开动画期间用动画实时高度
    pub fn visible_h(&self, f: &FenceConfig) -> i32 {
        self.rollup_anims
            .get(&f.id)
            .map(|anim| anim.current_h())
            .unwrap_or_else(|| f.display_h())
    }

    /// 点是否落在围栏**当前可见**区域（x, y, w, visible_h）内。
    /// 拖入归属必须用它而不是完整 f.h：否则贴顶/折叠围栏下方那块「尚未展开的隐形区域」
    /// 也会吞掉桌面上的拖放，图标会莫名消失进看不见的围栏。
    pub fn point_in_fence_visible(&self, f: &FenceConfig, px: i32, py: i32) -> bool {
        px >= f.x && px < f.x + f.w && py >= f.y && py < f.y + self.visible_h(f)
    }

    /// 拖放落点判定用的可见高度：与当前显示一致，又不因展开/收起动画中途漏判。
    /// - 展开态（collapsed=false）：按展开目标高度 f.h——动画只是过渡，拖进刚悬停展开的
    ///   围栏后可以直接落进还没长出来的下方格子；
    /// - 折叠态：静止时只剩标题条 TITLE_H；正在收起动画时按当前仍可见的实时高度判。
    fn drop_visible_h(&self, f: &FenceConfig) -> i32 {
        self.visible_h(f).max(f.display_h())
    }

    /// 点是否落在围栏的拖放命中区内（按 `drop_visible_h`）。
    fn point_in_fence_drop(&self, f: &FenceConfig, px: i32, py: i32) -> bool {
        px >= f.x && px < f.x + f.w && py >= f.y && py < f.y + self.drop_visible_h(f)
    }

    /// 松手点命中的目标围栏下标（按顶层优先从后往前找，与 hit_test 的层叠顺序一致）。
    /// 折叠静止的围栏只认那条标题条，不认底下看不见的展开区；展开态按目标高度判定。
    pub fn drop_target_at(&self, px: i32, py: i32) -> Option<usize> {
        self.cfg
            .fences
            .iter()
            .enumerate()
            .rev()
            .find(|(_, f)| {
                !self.fence_quick_hidden(f)
                    && !self.fence_page_hidden(f)
                    && !self.fence_tab_hidden(f)
                    && self.point_in_fence_drop(f, px, py)
            })
            .map(|(i, _)| i)
    }

    /// 解析一次拖放命中的目标围栏下标：优先用松手瞬间锁定的快照（围栏随后卷起/移开也
    /// 不影响延迟落位判定），否则按松手点实时解析。非桌面上下文（丢给别的程序窗口）返回 None。
    pub fn drop_target_index(&self, drop: &IconDrop) -> Option<usize> {
        if !drop.over_desktop {
            return None;
        }
        match drop.target {
            DropTarget::Snapshot(Some(id)) => self
                .cfg
                .fences
                .iter()
                .position(|f| f.id == id && !self.fence_page_hidden(f) && !self.fence_tab_hidden(f)),
            DropTarget::Snapshot(None) => None,
            DropTarget::Live => self.drop_target_at(drop.point.0, drop.point.1),
        }
    }

    /// 基于内存快照 `icon_screen` 判断屏幕点是否压在某个**可见**桌面图标上。
    /// 专供鼠标钩子回调使用：绝不能在这里做跨进程 SendMessage（钩子超时会被系统摘掉）。
    /// 已被面板盖住/裁剪掉的已归属图标不算命中，否则会挡住折叠标题条和桌面空白双击。
    pub fn icon_hit_cached(&self, px: i32, py: i32) -> bool {
        self.icon_cached_hit(px, py, false)
    }

    /// 图标命中核心：`tight=false` 按 Explorer 真实项框（宽 = 桌面列宽，以图标中心居中，
    /// 项坐标 -14..+62 @100% DPI）；`tight=true` 再收紧到实际可视宽 `vw`（项坐标 -6..+54）。
    fn icon_cached_hit(&self, px: i32, py: i32, tight: bool) -> bool {
        let free_w = self.cell_w.max(1);
        let free_h = self.cell_h.max(1);
        let vw = self.icon_visual_w();
        let cx_off = super::appearance::icon_center_offset(vw);
        // 垂直粗筛留出 spacing_scale 的放大上界（最大 1.8x）
        let probe_h = free_h.max(self.fence_cell_h.max(1).saturating_mul(2));
        for (name, x, y) in &self.icon_screen {
            let (hx0, hx1) = if tight {
                let left = *x + cx_off - vw / 2;
                (left, left + vw)
            } else {
                super::appearance::icon_item_x_range(*x, free_w, vw)
            };
            if px < hx0 || px >= hx1 || py < *y || py >= *y + probe_h {
                continue;
            }
            let owner = self
                .cfg
                .fences
                .iter()
                .find(|f| f.icons.iter().any(|n| n == name));
            // 纵向：归属图标按围栏行高（含 spacing_scale），自由图标按桌面行高
            let ch = match owner {
                Some(f) => self.cell_for(f).1,
                None => free_h,
            }
            .max(1);
            if tight {
                let mt = (ch / 14).max(2);
                let mb = (ch / 10).max(2);
                if py < *y + mt || py >= *y + ch - mb {
                    continue;
                }
            } else if py >= *y + ch {
                continue;
            }
            if let Some(f) = owner {
                // 非当前页围栏 / Tab 组非激活成员的归属图标整体隐藏，不参与命中
                if self.fence_page_hidden(f) || self.fence_tab_hidden(f) {
                    continue;
                }
                // 溢出滚动后滚出可见行的归属图标停在停放点，不参与命中（与绘制 keep 排除一致）
                if self.icon_scroll_hidden(f, name) {
                    continue;
                }
                // 落在围栏隐藏区里的归属图标不可见，不参与命中（与绘制裁剪同一套矩区）
                if let Some((hx, hy, hw, hh)) = self.icon_hidden_rect(f)
                    && px >= hx && px < hx + hw && py >= hy && py < hy + hh {
                        continue;
                    }
            }
            return true;
        }
        false
    }

    /// 屏幕点是否落在某个**可见**桌面图标的实际内容盒内（比整格小一圈）。
    /// 专供右键判定：图标格子里的透明边距不算图标（否则交给 Explorer 会弹成系统桌面菜单），
    /// 由调用方按围栏空白区弹围栏菜单。归属 / 隐藏 / 滚动裁剪规则与 `icon_hit_cached` 一致。
    pub fn icon_tight_hit(&self, px: i32, py: i32) -> bool {
        if self.quick_hide_covering() {
            return false;
        }
        self.icon_cached_hit(px, py, true)
    }

    /// 按 `icon_screen` 缓存命中屏幕点上的图标名（按 Explorer 真实项框，含归属与自由图标，
    /// 不做可见性过滤）。钩子按下时锁定「拖的是哪颗图标」的轻量兜底。
    pub fn icon_cached_at(&self, px: i32, py: i32) -> Option<&str> {
        let free_w = self.cell_w.max(1);
        let free_h = self.cell_h.max(1);
        let vw = self.icon_visual_w();
        let probe_h = free_h.max(self.fence_cell_h.max(1).saturating_mul(2));
        for (name, x, y) in &self.icon_screen {
            let (hx0, hx1) = super::appearance::icon_item_x_range(*x, free_w, vw);
            if px < hx0 || px >= hx1 || py < *y || py >= *y + probe_h {
                continue;
            }
            let owner = self
                .cfg
                .fences
                .iter()
                .find(|f| f.icons.iter().any(|n| n == name));
            let ch = match owner {
                Some(f) => self.cell_for(f).1,
                None => free_h,
            }
            .max(1);
            if py >= *y + ch {
                continue;
            }
            return Some(name.as_str());
        }
        None
    }

    /// 屏幕点命中的可见围栏 id（只看可见外框，不管是否落在标题栏 / 图标格 / 空白）。
    /// 右键专用：围栏内图标格边距等被 `hit_test` 放行的区域仍归属该围栏。
    pub fn visible_fence_at(&self, px: i32, py: i32) -> Option<u32> {
        for f in self.cfg.fences.iter().rev() {
            if self.fence_quick_hidden(f) || self.fence_page_hidden(f) || self.fence_tab_hidden(f) {
                continue;
            }
            if self.point_in_fence_visible(f, px, py) {
                return Some(f.id);
            }
        }
        None
    }

    /// 围栏里每个已归属图标格子的屏幕左上角。
    ///
    /// 对标 Fences：图标是 Explorer 的真实项，位置就是围栏里的真实桌面坐标，
    /// 而且**固定不变**——卷帘只裁剪绘制（`rcIconClipped`），绝不靠搬图标来隐藏，
    /// 这样图标与面板动画天然同帧、不受 Explorer 补间影响。
    /// 用展开态几何计算，与 `collapsed` / 动画高度无关。
    pub fn icon_cell_positions(&self, f: &FenceConfig) -> Vec<(i32, i32)> {
        // Tab 组非激活成员：图标真实位置停放到虚拟桌面之外（ListView 不绘制客户区外的项），
        // 不共享激活成员的格子；切回该成员时由 sync_icons 重新摆回共享围栏格子。
        if self.fence_tab_hidden(f) {
            return self.tab_park_positions(f);
        }
        let (cw, ch) = self.cell_for(f);
        plan_fence_layout(f, cw, ch, self.icon_visual_w())
    }

    /// 该归属图标是否被溢出滚动隐藏（所在行不在当前可见行窗口内，已停放到围栏左上角）。
    /// 未溢出（所有行放得下）时恒为 false。
    pub fn icon_scroll_hidden(&self, f: &FenceConfig, name: &str) -> bool {
        let Some(k) = f.icons.iter().position(|n| n == name) else {
            return false;
        };
        let (cw, ch) = self.cell_for(f);
        let (cols, total_rows, vis_rows, max_scroll) = scroll_metrics(f, cw, ch);
        if max_scroll <= 0 {
            return false;
        }
        let scroll = clamp_scroll_row(f.scroll_row, total_rows, vis_rows);
        let row = k as i32 / cols.max(1);
        row < scroll || row >= scroll + vis_rows
    }

    /// 鼠标滚轮滚动坐标 `pt` 命中的展开围栏（取最上层可滚动者）：
    /// 按 `delta` 把 `f.scroll_row` 加减整行并夹紧到合法范围；只有滚动行真的变化才返回围栏 id。
    /// 只改内存配置，不落盘、不搬图标（钩子内调用安全）；随后由主线程消息完成同步与重绘。
    pub fn wheel_scroll_at(&mut self, pt: (i32, i32), delta: i32) -> Option<u32> {
        if delta == 0 || self.drag.is_some() {
            return None;
        }
        let fi = self.cfg.fences.iter().rposition(|f| {
            !f.collapsed
                && !self.fence_quick_hidden(f)
                && !self.fence_page_hidden(f)
                && !self.fence_tab_hidden(f)
                && pt.0 >= f.x
                && pt.0 < f.x + f.w
                && pt.1 >= f.y
                && pt.1 < f.y + f.h
        })?;
        let (id, scroll, cw, ch) = {
            let f = &self.cfg.fences[fi];
            let (cw, ch) = self.cell_for(f);
            (f.id, f.scroll_row, cw, ch)
        };
        let (_, total_rows, vis_rows, max_scroll) = scroll_metrics(&self.cfg.fences[fi], cw, ch);
        if max_scroll <= 0 {
            return None;
        }
        let next = scroll_for_wheel(scroll, delta, total_rows, vis_rows);
        if next == scroll {
            return None;
        }
        self.cfg.fences[fi].scroll_row = next;
        Some(id)
    }

    /// 图标拖动时的落点高亮格（对标 Fences 7 拖动悬停目标格高亮卡片）。纯几何、无副作用：
    /// - 从最上层围栏往前找（与 `hit_test` / `drop_target_at` 的层叠顺序一致）；
    /// - 只认**展开且可见**的围栏：速隐隐藏项跳过；折叠态只剩标题条，不显示格子高亮；
    /// - 指针必须落在当前可见内容区（`visible_h` 扣掉标题带）：标题带 / 面板外返回 None；
    /// - 目标格与 `icon_cell_positions` 完全同一套网格（`cols_for` / `grid_left` / `cell_for` /
    ///   `content_top_offset` + `CELL_PAD_TOP`），并按 `f.scroll_row` 让内容整体上移整数行；
    /// - 指针在内容区但落在网格留白或已有图标之外时，取「指针所在行列」的格子；行/列越界
    ///   夹到最后一个合法图标格（与围栏内拖拽排序 `apply_internal_reorder` 的落点下标一致）；
    ///   空围栏给出第 0 格，绝不返回到标题带或围栏外；
    /// - 返回的是目标格内围绕图标本体居中的卡片矩形（`drop_card_rect`）：尺寸对齐 Explorer 项选框
    ///   （76×89 @100% DPI），水平以项坐标 + 图标盒半宽（+24，不是可视宽中点 +30）居中、
    ///   垂直以格中心居中并盖满两行标签；不能按整格高亮，会偏右且切掉第二行标签；
    /// - 返回矩形再与可见内容区求交：卷帘动画中途 / 标题栏在底部时都不会盖住标题带。
    pub fn drop_hover_at(&self, px: i32, py: i32) -> Option<DropHover> {
        for f in self.cfg.fences.iter().rev() {
            if f.collapsed
                || self.fence_quick_hidden(f)
                || self.fence_page_hidden(f)
                || self.fence_tab_hidden(f)
            {
                continue;
            }
            let vis_h = self.visible_h(f);
            // 可见内容区局部 y 范围（不含标题带）：标题栏在底部时 [0, vis_h-TITLE_H)，否则 [TITLE_H, vis_h)
            let (content_top, content_bottom) = if f.titlebar_at_bottom() {
                (0, vis_h - TITLE_H)
            } else {
                (TITLE_H, vis_h)
            };
            if content_bottom <= content_top {
                continue;
            }
            if px < f.x || px >= f.x + f.w || py < f.y + content_top || py >= f.y + content_bottom {
                continue;
            }
            let gx = self.grid_left(f);
            let (cw, ch) = self.cell_for(f);
            let (cw, ch) = (cw.max(1), ch.max(1));
            let n = f.icons.len() as i32;
            let (cols, total_rows, vis_rows, _max_scroll) = scroll_metrics(f, cw, ch);
            let cols = cols.max(1);
            // 滚动行与 `plan_fence_layout` / `icon_cell_positions` 同一套夹紧规则（按可见行数限制），
            // 否则 scroll_row 越界时高亮格会与实际显示的图标整体错开
            let scr = clamp_scroll_row(f.scroll_row, total_rows, vis_rows);
            // 网格顶部（屏幕坐标）：滚动 scr 行后内容整体上移 scr 个行高
            let top = f.y + f.content_top_offset() + CELL_PAD_TOP - scr * ch;
            let col = ((px - gx) / cw).clamp(0, cols - 1);
            let row = ((py - top) / ch).max(0);
            let index = if n > 0 { (row * cols + col).min(n - 1) } else { 0 };
            let cx = gx + (index % cols) * cw;
            let cy = top + (index / cols) * ch;
            let (card_x, card_y, card_w, card_h) = drop_card_rect(cx, cy, cw, ch, self.icon_visual_w());
            // 裁剪到可见内容区：绝不盖住标题带或越出面板
            let x0 = card_x.max(f.x);
            let y0 = card_y.max(f.y + content_top);
            let x1 = (card_x + card_w).min(f.x + f.w);
            let y1 = (card_y + card_h).min(f.y + content_bottom);
            if x1 <= x0 || y1 <= y0 {
                continue;
            }
            return Some(DropHover {
                fence_id: f.id,
                index,
                rect: (x0, y0, x1 - x0, y1 - y0),
                color: appearance::effective_base(f),
            });
        }
        None
    }

    /// 鼠标（屏幕坐标）命中测试：返回可交互的围栏；落在图标格子上返回 None（放行给 Explorer）
    pub fn hit_test(&self, pt: (i32, i32)) -> Option<(u32, HitKind)> {
        for f in self.cfg.fences.iter().rev() {
            // 速隐期间被隐藏的围栏不可命中：避免悬停控件 / 拖动 / 右键把看不见的围栏弄出来
            // 非当前桌面页的围栏同样完全不显示、不响应任何鼠标交互
            // Tab 组非激活成员与激活成员共享矩形：不参与命中，点击落到激活成员上
            if self.fence_quick_hidden(f) || self.fence_page_hidden(f) || self.fence_tab_hidden(f) {
                continue;
            }
            // 用动画实时高度而不是目标高度：卷起/展开动画进行中，面板下沿与标题条在动，
            // 点击命中区必须跟着当前可见面板走
            let disp = self.visible_h(f);
            if pt.0 < f.x || pt.0 >= f.x + f.w || pt.1 < f.y || pt.1 >= f.y + disp {
                continue;
            }
            let lx = pt.0 - f.x;
            let ly = pt.1 - f.y;
            // 折叠态：整条都是标题条（标题文字区单击改名，空白区拖动移动）
            if f.collapsed {
                if let Some(hk) = self.tab_hit_kind(f, disp, lx, ly) {
                    return Some((f.id, hk));
                }
                return Some((f.id, self.title_hit_kind(f, disp, lx, ly)));
            }
            // 标题栏在底部 = 贴顶自动 / 强制底部；其余标题栏在顶部
            let title_top = if f.titlebar_at_bottom() { disp - TITLE_H } else { 0 };
            // 四边/四角缩放热区优先（贴边 RESIZE_BORDER 像素内）。
            // 标题栏在底部（贴顶 / 强制底部）也认底边：否则居顶围栏没有可抓的底边，高度根本调不了；
            // 标题带高 TITLE_H=36，底边 8px 让给缩放后仍剩 28px 可点文字改名 / 拖空白移动。
            let mut edges = 0u8;
            if lx < RESIZE_BORDER {
                edges |= EDGE_L;
            } else if lx >= f.w - RESIZE_BORDER {
                edges |= EDGE_R;
            }
            if ly < RESIZE_BORDER {
                edges |= EDGE_T;
            }
            if ly >= disp - RESIZE_BORDER {
                edges |= EDGE_B;
            }
            if edges != 0 {
                return Some((f.id, HitKind::Resize(edges)));
            }
            // Tab 组激活成员：标题带被标签条取代，先于图标格子放行判定返回页签 / 标题空白命中
            // （不然后者会让标题栏在底部时的标签点击漏给 Explorer）
            if let Some(hk) = self.tab_hit_kind(f, disp, lx, ly) {
                return Some((f.id, hk));
            }
            // 图标格子放行给 Explorer。不能只放行已归属图标：
            // 用户正要把一个未归属快捷方式拖进围栏时，它视觉上已经落在围栏范围内，
            // 但归属还没写进配置；如果这里不放行，按下会被当成拖动面板，永远无法收编。
            // 直接按行列算格子坐标，不分配临时 Vec（钩子每次鼠标移动都会调用 hit_test）；
            // 命中框用 Explorer 真实项框（宽 = 桌面列宽、围绕图标中心），并按溢出滚动窗口只认可见行。
            if !f.collapsed && !f.icons.is_empty() {
                let cols = self.cols_for(f).max(1);
                let gx = self.grid_left(f);
                let top = f.y + f.content_top_offset() + CELL_PAD_TOP;
                let (cw, chh) = self.cell_for(f);
                let cw = cw.max(1);
                let chh = chh.max(1);
                let (_, total_rows, vis_rows, _max_scroll) = scroll_metrics(f, cw, chh);
                let scroll = clamp_scroll_row(f.scroll_row, total_rows, vis_rows);
                let dw = self.cell_w.max(1);
                let vw = self.icon_visual_w();
                let n = f.icons.len() as i32;
                for k in 0..n {
                    let row = k / cols;
                    if row < scroll || row >= scroll + vis_rows {
                        continue;
                    }
                    let cx = gx + (k % cols) * cw;
                    let cy = top + (row - scroll) * chh;
                    let (ix0, ix1) = super::appearance::icon_item_x_range(cx, dw, vw);
                    if pt.0 >= ix0 && pt.0 < ix1 && pt.1 >= cy && pt.1 < cy + chh {
                        return None;
                    }
                }
            }
            // 只放行「未归属围栏的自由图标」（可能恰好落在围栏矩形里；用户正把它们拖进围栏）。
            // 已归属图标由上面格子循环覆盖；折叠态围栏里的已归属图标被裁剪不可见，
            // 绝不能因为 icon_screen 里有它就把标题条上的点击放给 Explorer —— 否则折叠条拖不动。
            let dw = self.cell_w.max(1);
            let dh = self.cell_h.max(1);
            let vw = self.icon_visual_w();
            for (name, sx, sy) in &self.icon_screen {
                // 先做几何判断再查归属：尤其低层钩子每帧都会调 hit_test，不能对每颗图标
                // 都遍历全部围栏的图标名
                let (ix0, ix1) = super::appearance::icon_item_x_range(*sx, dw, vw);
                if pt.0 < ix0 || pt.0 >= ix1 || pt.1 < *sy || pt.1 >= *sy + dh {
                    continue;
                }
                let owned = self.cfg.fences.iter().any(|of| of.icons.iter().any(|n| n == name));
                if !owned {
                    return None;
                }
            }
            if ly >= title_top && ly < title_top + TITLE_H {
                return Some((f.id, self.title_hit_kind(f, disp, lx, ly)));
            }
            return Some((f.id, HitKind::Body));
        }
        None
    }

    /// Tab 组激活成员的标题带命中：标签矩形内 → 激活标签 `TitleText`（单击改名候选）/
    /// 非激活标签 `Tab(目标成员 id)`（点击切标签）；标题带其余空白 → `Title`（拖动 / 悬停控件）。
    /// 非标签组、非激活成员、指针不在标题带内返回 None（沿用普通围栏逻辑）。
    fn tab_hit_kind(&self, f: &FenceConfig, disp: i32, lx: i32, ly: i32) -> Option<HitKind> {
        let group = f.tab_group;
        if group == 0 || !crate::app::tabs::tab_group_valid(group, &self.cfg.fences) {
            return None;
        }
        if self.tab_active_id(group, &self.cfg.fences) != f.id {
            return None;
        }
        let title_top = if f.titlebar_at_bottom() { disp - TITLE_H } else { 0 };
        if ly < title_top || ly >= title_top + TITLE_H {
            return None;
        }
        let (tabs, _) = self.tab_strip(f);
        for t in &tabs {
            if lx >= t.x && lx < t.x + t.w {
                return Some(if t.id == f.id { HitKind::TitleText } else { HitKind::Tab(t.id) });
            }
        }
        Some(HitKind::Title)
    }

    /// 标题带命中细分：落在居中标题文字矩形内 = `TitleText`（单击改名前不拖动），
    /// 其余标题带（含两端悬停控件区） = `Title`（空白区拖动）。lx/ly 为围栏局部坐标。
    fn title_hit_kind(&self, f: &FenceConfig, disp: i32, lx: i32, ly: i32) -> HitKind {
        if let Some((rx, ry, rw, rh)) = crate::paint::title_text_hit_rect(f, disp)
            && lx >= rx && lx < rx + rw && ly >= ry && ly < ry + rh {
                return HitKind::TitleText;
            }
        HitKind::Title
    }

    // 图标交互一律交还 Explorer：图标是 SysListView32 的真实项，选中 / 双击打开 /
    // 拖出 / 跨栏转移都是 Explorer 原生行为。`icon_cells` 在这里只用于 `hit_test`
    // 判断「这个点落在图标格子上，不要当成拖动面板」，不再为自绘图标做命中查询。

    /// 标题栏悬停控件命中：1 = 左侧菜单，2 = 右侧关闭。
    pub fn title_control_at(&self, f: &FenceConfig, px: i32, py: i32) -> Option<u8> {
        if px < f.x || px >= f.x + f.w {
            return None;
        }
        let ly = py - f.y;
        let title_top = if f.titlebar_at_bottom() { self.visible_h(f) - TITLE_H } else { 0 };
        if ly < title_top || ly >= title_top + TITLE_H {
            return None;
        }
        let lx = px - f.x;
        if lx < TITLE_CTRL_W {
            Some(1)
        } else if lx >= f.w - TITLE_CTRL_W {
            Some(2)
        } else {
            None
        }
    }

    // ---------------------------------------------------------------- 拖动

    pub fn begin_drag(&mut self, id: u32, kind: DragKind, cursor: (i32, i32)) {
        if let Some(f) = self.fence(id).cloned() {
            // 锁定的围栏禁止拖动 / 缩放（右键菜单仍可打开以解锁）；非当前页 / Tab 非激活成员不可见也不可拖动
            if f.locked || self.fence_page_hidden(&f) || self.fence_tab_hidden(&f) {
                return;
            }
            self.drag_kind_last = Some(kind);
            self.drag_cursor = cursor;
            // 换行补间以当前格子局部坐标为起点；顺带清掉该围栏可能残留的旧补间
            let cells = self.icon_cell_positions(&f);
            for (name, (sx, sy)) in f.icons.iter().zip(cells) {
                self.drawn_local.insert(name.clone(), (sx - f.x, sy - f.y));
            }
            self.reflows.remove(&id);
            self.drag = Some(DragState {
                fence_id: id,
                kind,
                start_cursor: cursor,
                start_x: f.x,
                start_y: f.y,
                start_w: f.w,
                start_h: f.h,
                start_collapsed: f.collapsed,
                snap_w: None,
                snap_h: None,
                last_w: None,
                last_h: None,
            });
        }
    }

    /// 按当前光标位置更新几何，返回被修改的围栏 id。
    /// no_snap：按住 Alt/Shift 时临时关闭对齐吸附（Fences 的精确摆放手势）；
    /// 防重叠是硬约束，不受 no_snap 影响——任何情况下两块围栏都不会互相压住。
    pub fn apply_drag(&mut self, cursor: (i32, i32), no_snap: bool) -> Option<u32> {
        let mut d = self.drag?;
        // 双保险：锁定围栏即使已有拖动状态也不应用几何变化，并立即放弃这次拖动
        if self.fence(d.fence_id).map(|f| f.locked).unwrap_or(true) {
            self.drag = None;
            return None;
        }
        self.drag_cursor = cursor;
        let dx = cursor.0 - d.start_cursor.0;
        let dy = cursor.1 - d.start_cursor.1;
        // 缩放磁吸按被拖围栏自身的有效步进（含 spacing_scale；scale=1 时与基础步进一致）
        let (cell_w, cell_h) = self
            .cfg
            .fences
            .iter()
            .find(|f| f.id == d.fence_id)
            .map(|f| self.cell_for(f))
            .unwrap_or((self.fence_cell_w.max(1), self.fence_cell_h.max(1)));
        let snap_on = self.cfg.settings.snap_enabled && !no_snap;
        let rollup_on = self.cfg.settings.rollup_enabled;
        // Tab 组内成员共享同一矩形：拖动激活成员时不能把同组其他成员当成防重叠障碍，
        // 否则会被自己组员的旧矩形挡住 / 挤开
        let drag_group = self
            .cfg
            .fences
            .iter()
            .find(|f| f.id == d.fence_id)
            .map(|f| f.tab_group)
            .unwrap_or(0);
        let others: Vec<layout::Rect> = self
            .cfg
            .fences
            .iter()
            .filter(|f| f.id != d.fence_id && !(drag_group != 0 && f.tab_group == drag_group))
            .map(|f| (f.x, f.y, f.w, f.h))
            .collect();
        // 围栏始终钳制在自身所在显示器的工作区：
        // - 移动：跟随光标所在屏（允许跨屏拖动；光标落在显示器缝隙时 monitor_at 取最近一块），
        //   光标不在任何屏上时退回起始围栏矩形所在屏；
        // - 缩放：按起始围栏矩形所在屏，尺寸变化不会把面板甩到另一块屏。
        let work = match d.kind {
            DragKind::Move => crate::platform::monitor_at(&self.monitors, cursor)
                .and_then(|i| self.monitors.get(i))
                .map(|m| m.work)
                .unwrap_or_else(|| self.work_for_rect_xywh(d.start_x, d.start_y, d.start_w, d.start_h)),
            DragKind::Resize(_) => self.work_for_rect_xywh(d.start_x, d.start_y, d.start_w, d.start_h),
        };
        let (wl, wt, wr, wb) = work;
        // 借用拆分：`monitors` 只读借用字段，下面 `f` 需要可变借用 `self.cfg.fences`
        let monitors: &[MonitorInfo] = &self.monitors;
        let fallback_top = self.work_area.1;
        let fence_id = d.fence_id;
        let f = self.cfg.fences.iter_mut().find(|f| f.id == fence_id)?;
        let before = (f.x, f.y, f.w, f.h, f.collapsed);
        match d.kind {
            DragKind::Move => {
                let mut r: Rect = (d.start_x + dx, d.start_y + dy, f.w, f.h);
                // 贴顶吸附：落到光标所在屏（或任意屏）顶边 EDGE_SNAP 像素内就精确对齐该屏 top
                if let Some(top) = crate::platform::snap_top_edge(monitors, r.1, fallback_top) {
                    r.1 = top;
                }
                // Fences 移动吸附：与其他围栏同边对齐 / 紧贴摆放 / 工作区边界
                if snap_on {
                    r = layout::snap_move(r, &others, work, SNAP_GAP, SNAP_THRESH);
                    if let Some(top) = crate::platform::snap_top_edge(monitors, r.1, fallback_top) {
                        r.1 = top;
                    }
                }
                r = layout::clamp_to_work(r, work);
                // 磁贴防重叠：撞到别的围栏被挡住并沿边滑动，不能穿过去叠在一起
                r = layout::resolve_move_overlap(r, (d.start_x, d.start_y), &others, work);
                f.x = r.0;
                f.y = r.1;
                // Fences 只把贴顶围栏卷起（设置里可关闭卷折），拖到别处必须恢复全展开。
                // 贴顶判定走 is_top_edge：副屏顶边（含负坐标）同样成立。
                // 拖动过程中不把「已展开」的围栏重新收起：悬停展开后横向拖动挪位置时，
                // 面板不能刚一动就收缩成标题条（松手若仍在顶边再由 finish_fence_drag 收起）。
                f.collapsed = rollup_on && crate::platform::is_top_edge(monitors, f.y) && d.start_collapsed;
            }
            DragKind::Resize(edges) => {
                // 拖哪条边/角就改哪条边，对边保持不动；最小尺寸约束阻止越过对边
                let n_icons = f.icons.len() as i32;
                let pad_h = TITLE_H + CELL_PAD_TOP + CELL_PAD_BOTTOM;
                let min_w = MIN_W.max(cell_w + 2 * CELL_PAD_X);
                let r0 = d.start_x + d.start_w;
                let b0 = d.start_y + d.start_h;
                let (mut l, mut t, mut r, mut b) = (d.start_x, d.start_y, r0, b0);
                if edges & EDGE_L != 0 {
                    l = (d.start_x + dx).min(r0 - min_w);
                }
                if edges & EDGE_R != 0 {
                    r = (r0 + dx).max(d.start_x + min_w);
                }
                if edges & EDGE_T != 0 {
                    t = (d.start_y + dy).min(b0 - MIN_H);
                    if let Some(top) = crate::platform::snap_top_edge(monitors, t, fallback_top) {
                        t = top;
                    }
                }
                if edges & EDGE_B != 0 {
                    b = (b0 + dy).max(d.start_y + MIN_H);
                }
                let horiz = edges & (EDGE_L | EDGE_R) != 0;
                let vert = edges & (EDGE_T | EDGE_B) != 0;
                // Fences 缩放磁吸：宽度跟手连续变化，只有靠近「整数列 × 图标格宽 + 两侧固定留白」
                // 的磁吸值（SNAP_THRESH 内）才吸过去，而不是每拖一点就整格跳变；
                // 且始终不少于最小宽度，绝不因为拖窄把图标切成半截。
                if horiz {
                    let w = r - l;
                    let w2 = if snap_on {
                        let (val, latch) = magnet_pull(
                            w,
                            cell_w,
                            2 * CELL_PAD_X,
                            min_w,
                            d.snap_w,
                            d.last_w,
                        );
                        d.snap_w = latch;
                        val
                    } else {
                        d.snap_w = None;
                        w.max(min_w)
                    };
                    d.last_w = Some(w);
                    if edges & EDGE_R != 0 {
                        r = l + w2;
                    } else {
                        l = r - w2;
                    }
                }
                // 高度磁吸：同样只在贴近「整数行 × 行高 + 上下留白」时吸过去，其余跟手；
                // 且高度永远不少于当前列数下容纳全部图标所需的行高——宽度变窄触发换行时
                // 自动长高，多出来的行不会被底边截掉。
                // 若长高方向被别的围栏或工作区底边挡住，则把宽度回退（磁吸停住）到能把全部图标
                // 放进现有高度的列数，宁可缩不动宽度也不截断图标。
                let mut eff_edges = edges;
                if edges & (EDGE_T | EDGE_B) == 0 {
                    eff_edges |= EDGE_B; // 只改宽度时自动长高是向下长，需要防重叠检查底边
                }
                let work_w = (wr - wl).max(min_w);
                let raw_h = b - t;
                // 高度磁吸：同宽度一样跟手 + 近值吸附，锁定状态跨帧保持
                let h_snap = if snap_on && vert {
                    let (val, latch) = magnet_pull(
                        raw_h,
                        cell_h,
                        pad_h,
                        MIN_H,
                        d.snap_h,
                        d.last_h,
                    );
                    d.snap_h = latch;
                    Some(val)
                } else {
                    if vert {
                        d.snap_h = None;
                    }
                    None
                };
                if vert {
                    d.last_h = Some(raw_h);
                }
                for _ in 0..6 {
                    let cols_now = ((r - l - 2 * CELL_PAD_X) / cell_w).max(1);
                    let rows_need = if n_icons == 0 { 0 } else { (n_icons + cols_now - 1) / cols_now };
                    let need_h = if n_icons == 0 { MIN_H } else { (pad_h + rows_need * cell_h).max(MIN_H) };
                    let mut h = match h_snap {
                        Some(v) => v,
                        None => b - t,
                    };
                    if h < need_h {
                        h = need_h;
                    }
                    let max_h = (wb - wt).max(MIN_H);
                    if h > max_h {
                        h = max_h;
                    }
                    if edges & EDGE_T != 0 && edges & EDGE_B == 0 {
                        t = b - h;
                    } else {
                        b = t + h;
                    }
                    // 工作区钳制：左右按被拖边收放；上下区分拖边与自动长高
                    if r - l > work_w {
                        if edges & EDGE_R != 0 {
                            r = l + work_w;
                        } else if edges & EDGE_L != 0 {
                            l = r - work_w;
                        }
                    }
                    if l < wl {
                        if edges & EDGE_L != 0 {
                            l = wl;
                        } else {
                            let d = (wl - l).min((r - l - min_w).max(0));
                            l += d;
                            r += d;
                        }
                    }
                    if r > wr {
                        if edges & EDGE_R != 0 {
                            r = wr;
                        } else {
                            let d = (r - wr).min((r - l - min_w).max(0));
                            r -= d;
                            l -= d;
                        }
                    }
                    if b > wb {
                        if edges & EDGE_B != 0 || (t - (b - wb)) < wt {
                            b = wb;
                        } else {
                            // 只改宽度导致自动长高越过底边：整体上移保住全部行
                            let shift = (b - wb).min((t - wt).max(0));
                            t -= shift;
                            b -= shift;
                        }
                    }
                    if t < wt {
                        if edges & EDGE_T != 0 {
                            t = wt;
                        } else if b + (wt - t) <= wb {
                            b += wt - t;
                            t = wt;
                        } else {
                            t = wt;
                        }
                    }
                    // 磁贴防重叠：被拖的边（以及自动长高方向）碰到别的围栏就停住
                    let (l2, t2, r2, b2) =
                        layout::resolve_resize_overlap(l, t, r, b, eff_edges, &others, work);
                    (l, t, r, b) = (l2, t2, r2, b2);
                    // 防重叠之后重新核对：现有高度还装得下全部图标行吗？
                    let cols_fit = ((r - l - 2 * CELL_PAD_X) / cell_w).max(1);
                    let rows_fit = if n_icons == 0 { 0 } else { (n_icons + cols_fit - 1) / cols_fit };
                    let need_fit = if n_icons == 0 { MIN_H } else { (pad_h + rows_fit * cell_h).max(MIN_H) };
                    if b - t >= need_fit || !horiz {
                        break;
                    }
                    let fit_rows = ((b - t - pad_h) / cell_h).max(1);
                    let cols_need = if n_icons == 0 { 1 } else { (n_icons + fit_rows - 1) / fit_rows };
                    let new_w = (cols_need * cell_w + 2 * CELL_PAD_X).max(min_w).min(work_w);
                    if new_w <= r - l {
                        break;
                    }
                    if edges & EDGE_R != 0 {
                        r = l + new_w;
                    } else {
                        l = r - new_w;
                    }
                }
                // 收尾再钳一次：防重叠后仍须保证最小尺寸与工作区
                let l = l.clamp(wl, (wr - min_w).max(wl));
                let t = t.clamp(wt, (wb - MIN_H).max(wt));
                let r = r.min(wr).max(l + min_w);
                let b = b.min(wb).max(t + MIN_H);
                let t = if edges & EDGE_T != 0 {
                    // 顶边吸附到所在屏顶边（或光标所在屏顶边），但不得越出该屏工作区
                    crate::platform::snap_top_edge(monitors, t, fallback_top)
                        .map(|top| top.clamp(wt, (wb - MIN_H).max(wt)))
                        .unwrap_or(t)
                } else {
                    t
                };
                f.x = l;
                f.y = t;
                f.w = r - l;
                f.h = b - t;
            }
        }
        // 几何没变（例如拖到工作区边缘钳住、吸附锁定尺寸）：不触发图标钉子/整帧重绘
        let changed = (f.x, f.y, f.w, f.h, f.collapsed) != before;
        let group = f.tab_group;
        // 借用到此结束（NLL）：Tab 组几何联动——拖动 / 缩放组内激活成员时，把新几何
        // (x, y, w, h) 与折叠态同步给全组，保证切标签时立即处在最新位置 / 尺寸
        let group_synced = if group != 0 {
            self.sync_tab_group_geometry(d.fence_id)
        } else {
            false
        };
        // 磁吸锁定状态写回拖动状态，供下一次光标事件沿用
        if let Some(s) = self.drag.as_mut() {
            *s = d;
        }
        if changed || group_synced { Some(d.fence_id) } else { None }
    }
}

/// 缩放磁吸核心：返回 (最终尺寸, 新锁定目标)。
///
/// 尺寸跟手连续变化，不做每像素的整格取整；当原始尺寸进入磁吸目标附近的捕获半径
/// （约 0.3 个步进），或快速拖动时本次光标移动跨过了磁吸目标，就锁定到该目标。
/// 锁定后要离开更宽的保持半径（约 0.45 个步进）才松开，避免在吸附点边缘抖动；
/// 松开后又回到跟手，直到接近下一个磁吸值。
fn magnet_pull(
    raw: i32,
    step: i32,
    base: i32,
    min_val: i32,
    latched: Option<i32>,
    prev_raw: Option<i32>,
) -> (i32, Option<i32>) {
    let step = step.max(1);
    let n = (((raw - base) as f32) / step as f32).round().max(1.0) as i32;
    let target = (base + n * step).max(min_val);
    let cap = (step * 3) / 10;
    let hold = (step * 45) / 100;
    if let Some(t) = latched
        && (raw - t).abs() <= hold {
            return (t, Some(t));
        }
    // 快速拖动一帧跨过磁吸值：按「本次移动区间内包含 target」也吸住
    let crossed = prev_raw.is_some_and(|p| {
        p != raw && p.min(raw) <= target && target <= p.max(raw)
    });
    if (raw - target).abs() <= cap || crossed {
        (target, Some(target))
    } else {
        (raw, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fence(id: u32, x: i32, y: i32, w: i32, h: i32, n: usize) -> FenceConfig {
        FenceConfig {
            id,
            title: format!("f{id}"),
            x,
            y,
            w,
            h,
            icons: (0..n).map(|i| format!("i{i}")).collect(),
            ..Default::default()
        }
    }

    fn app_with(fences: Vec<FenceConfig>) -> App {
        let cfg = Config { fences, ..Default::default() };
        let mut app = App::new(cfg, PathBuf::new(), None, None);
        // 测试进程无桌面：注入假的单屏显示器与固定工作区，避免依赖真机分辨率 / 多屏拓扑
        app.monitors = vec![crate::app::test_util::mono_monitor()];
        app.screen = (1920, 1080);
        app.work_area = (0, 0, 1920, 1080);
        crate::config::set_edge_tops(vec![0]);
        app
    }

    /// 左置副屏（负坐标、工作区底部扣 40 任务栏）+ 主屏
    fn dual_left_monitors() -> Vec<MonitorInfo> {
        vec![
            MonitorInfo {
                rect: (-1920, 0, 0, 1080),
                work: (-1920, 0, 0, 1040),
                primary: false,
                dpi: 96,
            },
            MonitorInfo {
                rect: (0, 0, 1920, 1080),
                work: (0, 0, 1920, 1040),
                primary: true,
                dpi: 96,
            },
        ]
    }

    #[test]
    fn resize_snaps_width_to_icon_columns_and_grows_height_for_wrapped_rows() {
        let mut app = app_with(vec![fence(1, 100, 100, 324, 161, 4)]);
        let fw = app.fence_cell_w;
        let fh = app.fence_cell_h;
        app.begin_drag(1, DragKind::Resize(EDGE_R), (424, 150));
        // 拖右边：宽度先落到整数列步进（91 格宽下 200px → 2 列 = 2*91+24 = 206）
        app.apply_drag((300, 150), false).unwrap();
        let f = app.fence(1).unwrap().clone();
        assert_eq!(app.cols_for(&f), 2);
        assert_eq!(f.w, 2 * fw + 2 * CELL_PAD_X);
        // 4 个图标排 2 行：高度自动长高到恰好容纳 2 行（36+10+2*91+12 = 240）
        assert_eq!(f.h, TITLE_H + CELL_PAD_TOP + 2 * fh + CELL_PAD_BOTTOM);
        // 拉宽回 4 列：宽度吸附到 4*91+24 = 388
        app.begin_drag(1, DragKind::Resize(EDGE_R), (f.x + f.w, 150));
        app.apply_drag((f.x + 4 * fw + 2 * CELL_PAD_X, 150), false).unwrap();
        let f = app.fence(1).unwrap().clone();
        assert_eq!(f.w, 4 * fw + 2 * CELL_PAD_X);
        assert_eq!(app.cols_for(&f), 4);
    }

    #[test]
    fn resize_height_snaps_to_rows_and_never_below_icon_rows() {
        let mut app = app_with(vec![fence(1, 100, 100, 388, 264, 4)]);
        let fw = app.fence_cell_w;
        let fh = app.fence_cell_h;
        let one_row = TITLE_H + CELL_PAD_TOP + fh + CELL_PAD_BOTTOM;
        let two_rows = TITLE_H + CELL_PAD_TOP + 2 * fh + CELL_PAD_BOTTOM;
        app.begin_drag(1, DragKind::Resize(EDGE_B), (200, 364));
        // 往下压高度：4 个图标 4 列只需 1 行，高度按整行步进落到 1 行
        app.apply_drag((200, 180), false).unwrap();
        let f = app.fence(1).unwrap().clone();
        assert_eq!(f.h, one_row);
        // 宽度变窄到 2 列（拖到磁吸值附近 6px 内才吸附）：2 行所需高度必须把高度顶回去，不能截断第二行
        app.begin_drag(1, DragKind::Resize(EDGE_R), (f.x + f.w, 180));
        app.apply_drag((f.x + 2 * fw + 2 * CELL_PAD_X - 6, 180), false).unwrap();
        let f = app.fence(1).unwrap().clone();
        assert_eq!(f.w, 2 * fw + 2 * CELL_PAD_X);
        assert_eq!(app.cols_for(&f), 2);
        assert_eq!(f.h, two_rows);
    }

    #[test]
    fn resize_stops_width_when_wrapped_rows_cannot_fit_before_neighbor() {
        // 上方 4 个图标 4 列；下方 22px 处有邻居，只够 1 行高度
        let mut app = app_with(vec![
            fence(1, 100, 100, 388, 149, 4),
            fence(2, 100, 271, 300, 200, 0),
        ]);
        app.begin_drag(1, DragKind::Resize(EDGE_R), (488, 150));
        app.apply_drag((400, 150), false).unwrap();
        let f = app.fence(1).unwrap().clone();
        let other = app.fence(2).unwrap().clone();
        // 高度长不到第二行 → 宽度回退到 4 列，且绝不压住下面的围栏
        assert_eq!(app.cols_for(&f), 4);
        assert!(!layout::overlaps((f.x, f.y, f.w, f.h), (other.x, other.y, other.w, other.h)));
        assert!(f.h >= TITLE_H + CELL_PAD_TOP + app.fence_cell_h + CELL_PAD_BOTTOM);
    }

    #[test]
    fn grid_is_horizontally_symmetric_by_visual_icon_width() {
        let mut app = app_with(vec![fence(1, 100, 100, 5 * 91 + 2 * CELL_PAD_X, 240, 6)]);
        app.cell_w = 76;
        app.cell_h = 100;
        app.fence_cell_w = 91;
        app.fence_cell_h = 91;
        let f = app.fence(1).unwrap().clone();
        let first = app.icon_cell_positions(&f)[0].0 - f.x;
        let last = first + 4 * app.fence_cell_w;
        let vw = app.icon_visual_w();
        // 可视范围中心在项坐标 + icon_center_offset（100% DPI +24），不是项坐标本身
        let cx = crate::app::appearance::icon_center_offset(vw);
        let left = first + cx - vw / 2;
        let right = f.w - (last + cx + vw - vw / 2);
        assert!((right - left).abs() <= 1, "left={left} right={right}");
        // 显式钉住视觉留白相等（旧实现按项坐标起算，右边比左边多 vw/2-cx = 6px）
        assert_eq!((left, right), (27, 28));
    }

    #[test]
    fn resize_follows_cursor_until_close_to_magnet_step() {
        let mut app = app_with(vec![fence(1, 100, 100, 388, 264, 4)]);
        let fw = app.fence_cell_w;
        let fh = app.fence_cell_h;
        let row_h = TITLE_H + CELL_PAD_TOP + fh + CELL_PAD_BOTTOM;
        // 高度：远离行磁吸值时跟手
        app.begin_drag(1, DragKind::Resize(EDGE_B), (200, 364));
        app.apply_drag((200, 100 + row_h + 30), false).unwrap();
        let f = app.fence(1).unwrap().clone();
        assert_eq!(f.h, row_h + 30);
        // 靠近行磁吸值时吸到整行
        app.begin_drag(1, DragKind::Resize(EDGE_B), (200, f.y + f.h));
        app.apply_drag((200, 100 + row_h + 4), false).unwrap();
        let f = app.fence(1).unwrap().clone();
        assert_eq!(f.h, row_h);
        // 宽度：离整列磁吸值较远时跟手，不强制跳到列步进
        app.begin_drag(1, DragKind::Resize(EDGE_R), (f.x + f.w, 150));
        app.apply_drag((100 + 3 * fw + 2 * CELL_PAD_X + 30, 150), false).unwrap();
        let f = app.fence(1).unwrap().clone();
        assert_eq!(f.w, 3 * fw + 2 * CELL_PAD_X + 30);
        // 拖到磁吸值附近（阈值内）：吸附到整列
        app.begin_drag(1, DragKind::Resize(EDGE_R), (f.x + f.w, 150));
        app.apply_drag((100 + 3 * fw + 2 * CELL_PAD_X + 4, 150), false).unwrap();
        let f = app.fence(1).unwrap().clone();
        assert_eq!(f.w, 3 * fw + 2 * CELL_PAD_X);
    }

    #[test]
    fn resize_magnet_latches_and_catches_fast_crossing() {
        let mut app = app_with(vec![fence(1, 100, 100, 388, 264, 4)]);
        let fw = app.fence_cell_w;
        let col = |n: i32| n * fw + 2 * CELL_PAD_X;
        // 离磁吸值 40px：跟手
        app.begin_drag(1, DragKind::Resize(EDGE_R), (100 + 388, 150));
        app.apply_drag((100 + col(3) + 40, 150), false).unwrap();
        assert_eq!(app.fence(1).unwrap().w, col(3) + 40);
        // 靠近到 20px（捕获半径内）：吸到 3 列并锁定
        app.apply_drag((100 + col(3) + 20, 150), false).unwrap();
        assert_eq!(app.fence(1).unwrap().w, col(3));
        // 锁定后在保持半径内（偏 30px）仍吸住，不会在临界点来回抖
        let _ = app.apply_drag((100 + col(3) + 30, 150), false);
        assert_eq!(app.fence(1).unwrap().w, col(3));
        // 超过保持半径（约 0.45 步进）：松开跟手
        app.apply_drag((100 + col(3) + 50, 150), false).unwrap();
        assert_eq!(app.fence(1).unwrap().w, col(3) + 50);
        // 快速拖动一帧跨过 4 列磁吸值且落点已在捕获半径外：仍按跨过吸到 4 列
        app.apply_drag((100 + col(4) + 35, 150), false).unwrap();
        assert_eq!(app.fence(1).unwrap().w, col(4));
    }

    #[test]
    fn secondary_left_monitor_drag_is_clamped_to_its_own_work() {
        let mut app = app_with(vec![fence(1, -500, 100, 300, 200, 0)]);
        app.monitors = dual_left_monitors();
        app.work_area = (0, 0, 1920, 1040);
        // 围栏位于左侧副屏（负坐标）；App::new 按真机显示器校正过，这里还原测试起点
        app.cfg.fences[0].x = -500;
        app.cfg.fences[0].y = 100;
        // 光标始终留在副屏内向左下拖：钳在副屏 work [-1920, 0] x [0, 1040]，绝不被拽回主屏
        app.begin_drag(1, DragKind::Move, (-350, 150));
        app.apply_drag((-1730, 990), false).unwrap();
        let f = app.fence(1).unwrap().clone();
        assert_eq!((f.x, f.y), (-1880, 840));
        // 在副屏上向右推：右边界是副屏 work 右边 0（不是主屏 1920）
        app.begin_drag(1, DragKind::Move, (f.x + 150, f.y + 50));
        app.apply_drag((f.x + 150 + 1580, f.y + 50), false).unwrap();
        let f = app.fence(1).unwrap().clone();
        assert_eq!(f.x, -300);
        assert_eq!(f.x + f.w, 0);
        // 缩放右边缘时即使光标划到主屏上，仍按缩放起始围栏所在副屏 work 钳制
        // （先把面板左移留出可拉宽空间，避免起点已在边界上导致尺寸不变）
        app.cfg.fences[0].x = -600;
        app.begin_drag(1, DragKind::Resize(EDGE_R), (-300, f.y + 40));
        app.apply_drag((500, f.y + 40), true).unwrap();
        let f = app.fence(1).unwrap().clone();
        assert_eq!(f.x, -600);
        assert_eq!(f.x + f.w, 0);
    }

    #[test]
    fn locked_fence_rejects_drag_and_resize_but_stays_hit_testable() {
        let mut app = app_with(vec![
            fence(1, 100, 100, 388, 264, 4),
            fence(2, 600, 100, 388, 264, 4),
        ]);
        app.cfg.fences[0].locked = true;
        // 命中测试不受锁定影响：仍返回 Title / Body / Resize，右键菜单（含解锁入口）才能弹出
        assert_eq!(app.hit_test((150, 110)).map(|(id, k)| (id, k == HitKind::Title)), Some((1, true)));
        assert_eq!(app.hit_test((150, 300)).map(|(id, k)| (id, k == HitKind::Body)), Some((1, true)));
        assert!(matches!(app.hit_test((102, 150)), Some((1, HitKind::Resize(_)))));
        // 锁定围栏 begin_drag 直接不生效（移动与缩放都一样）
        let before = (app.cfg.fences[0].x, app.cfg.fences[0].y, app.cfg.fences[0].w, app.cfg.fences[0].h);
        app.begin_drag(1, DragKind::Move, (150, 110));
        assert!(app.drag.is_none());
        app.begin_drag(1, DragKind::Resize(EDGE_R), (488, 150));
        assert!(app.drag.is_none());
        // 拖动中途目标围栏被锁定（竞态）：apply_drag 也不改动几何并结束拖动
        app.begin_drag(2, DragKind::Move, (700, 110));
        assert!(app.drag.is_some());
        app.drag.as_mut().unwrap().fence_id = 1;
        assert!(app.apply_drag((400, 400), false).is_none());
        assert!(app.drag.is_none());
        assert_eq!((app.cfg.fences[0].x, app.cfg.fences[0].y, app.cfg.fences[0].w, app.cfg.fences[0].h), before);
        // 单栏锁定不影响其他未锁围栏：2 号仍可正常拖动
        app.begin_drag(2, DragKind::Move, (700, 110));
        assert!(app.apply_drag((760, 180), false).is_some());
        let f2 = app.fence(2).unwrap().clone();
        assert_eq!((f2.x, f2.y), (660, 170));
    }

    #[test]
    fn spacing_scale_scales_grid_step_and_titlebar_pos_moves_content() {
        let mut app = app_with(vec![fence(1, 100, 100, 388, 264, 4)]);
        let f = app.fence(1).unwrap().clone();
        // spacing_scale = 1.0：有效步进等于基础步进，保持既有几何
        assert_eq!(app.cell_for(&f), (app.fence_cell_w, app.fence_cell_h));
        let p0 = app.icon_cell_positions(&f);
        assert_eq!(app.cols_for(&f), 4);
        // 1.2x：列距按有效步进放大，4 列放不下 → 自动变 3 列
        app.cfg.fences[0].spacing_scale = 1.2;
        let f = app.fence(1).unwrap().clone();
        let scaled = app.cell_for(&f);
        assert_eq!(scaled.0, (app.fence_cell_w as f32 * 1.2).round() as i32);
        assert_eq!(scaled.1, (app.fence_cell_h as f32 * 1.2).round() as i32);
        assert_eq!(app.cols_for(&f), 3);
        let p1 = app.icon_cell_positions(&f);
        assert_eq!(p1[1].0 - p1[0].0, scaled.0);
        assert_eq!(p1[0].1, p0[0].1);
        // 0.6x 时步进不低于 40
        app.cfg.fences[0].spacing_scale = 0.6;
        let f = app.fence(1).unwrap().clone();
        let small = app.cell_for(&f);
        assert!(small.0 >= 40 && small.1 >= 40);
        // 标题栏位置：普通围栏默认在顶部（内容区让出 TITLE_H）；强制底部后内容从 0 开始、标题命中移到底部
        app.cfg.fences[0].spacing_scale = 1.0;
        assert_eq!(f.content_top_offset(), TITLE_H);
        assert!(!f.titlebar_at_bottom());
        app.cfg.fences[0].title_pos = crate::config::TitlebarPos::Bottom;
        let f = app.fence(1).unwrap().clone();
        assert!(f.titlebar_at_bottom());
        assert_eq!(f.content_top_offset(), 0);
        // 内容区顶部现在是图标格子（y 110..201），格子外 (150,215) 是面板空白区 Body
        assert_eq!(app.hit_test((150, 215)).map(|(id, k)| (id, k == HitKind::Body)), Some((1, true)));
        assert_eq!(app.hit_test((150, 100 + 264 - 10)).map(|(id, k)| (id, k == HitKind::Title)), Some((1, true)));
    }

    #[test]
    fn monitor_change_clamps_each_fence_to_its_own_monitor_work() {
        let mut app = app_with(vec![
            fence(1, -1500, 100, 300, 200, 0),
            fence(2, 100, 100, 300, 200, 0),
        ]);
        // App::new 按真机显示器校正过，这里还原到左置副屏 + 主屏的测试起点
        app.cfg.fences[0].x = -1500;
        app.cfg.fences[0].y = 100;
        app.cfg.fences[1].x = 100;
        app.cfg.fences[1].y = 100;
        let changed = app.on_monitors_changed(dual_left_monitors());
        assert!(changed.is_empty(), "已在各自屏工作区内的围栏不应被移动: {changed:?}");
        assert_eq!((app.cfg.fences[0].x, app.cfg.fences[0].y), (-1500, 100));
        assert_eq!((app.cfg.fences[1].x, app.cfg.fences[1].y), (100, 100));
        // 矩形仍与副屏相交、但底部越出副屏 work（1040）：按副屏工作区拉回到 1040-200
        app.cfg.fences[0].x = -1900;
        app.cfg.fences[0].y = 1000;
        let changed = app.on_monitors_changed(dual_left_monitors());
        assert!(changed.contains(&1));
        assert_eq!((app.cfg.fences[0].x, app.cfg.fences[0].y), (-1900, 840));
        assert_eq!((app.cfg.fences[1].x, app.cfg.fences[1].y), (100, 100));
    }

    /// 标题文字命中矩形与绘制度量共享：水平居中于标题带、不侵入两端悬停控件区
    #[test]
    fn title_text_hit_rect_is_centered_in_title_band() {
        let app = app_with(vec![fence(1, 100, 100, 388, 264, 0)]);
        let f = app.fence(1).unwrap();
        let (rx, ry, rw, rh) = crate::paint::title_text_hit_rect(f, app.visible_h(f))
            .expect("真实标题应有文字命中区");
        assert_eq!((ry, rh), (0, TITLE_H));
        assert!(rw > 0);
        // 文字矩形中心与围栏中线对齐（像素取整容差 1px）
        assert!((rx * 2 + rw - f.w).abs() <= 1, "rx={rx} rw={rw} fw={}", f.w);
        assert!(rx >= TITLE_CTRL_W);
        assert!(rx + rw <= f.w - TITLE_CTRL_W);
    }

    /// 标题文字区 = TitleText（改名不拖），同一条标题带的空白区 / 控件区 = Title（拖动）
    #[test]
    fn title_text_click_hits_title_text_while_blank_title_area_is_title() {
        let app = app_with(vec![fence(1, 100, 100, 388, 264, 0)]);
        let f = app.fence(1).unwrap();
        let (rx, _, rw, _) = crate::paint::title_text_hit_rect(f, app.visible_h(f)).unwrap();
        let text_pt = (f.x + rx + rw / 2, f.y + TITLE_H / 2);
        assert_eq!(app.hit_test(text_pt), Some((1, HitKind::TitleText)));
        let blank = (f.x + TITLE_CTRL_W + 4, f.y + TITLE_H / 2);
        assert!(blank.0 < f.x + rx, "测试前提：空白点应位于文字矩形左侧");
        assert_eq!(app.hit_test(blank), Some((1, HitKind::Title)));
        // 右端空白与左端悬停控件区都保持 Title，菜单 / 关闭控件命中不被文字区破坏
        assert_eq!(app.hit_test((f.x + f.w - TITLE_CTRL_W - 4, f.y + TITLE_H / 2)), Some((1, HitKind::Title)));
        assert_eq!(app.hit_test((f.x + 10, f.y + TITLE_H / 2)), Some((1, HitKind::Title)));
    }

    /// 折叠态只剩标题条：同样区分文字区（改名）与空白区（拖动）
    #[test]
    fn collapsed_fence_distinguishes_title_text_and_blank_area() {
        let mut app = app_with(vec![fence(1, 100, 100, 388, 264, 2)]);
        app.cfg.fences[0].collapsed = true;
        let f = app.fence(1).unwrap().clone();
        assert_eq!(app.visible_h(&f), TITLE_H);
        let (rx, ry, rw, rh) = crate::paint::title_text_hit_rect(&f, app.visible_h(&f)).unwrap();
        assert_eq!((ry, rh), (0, TITLE_H));
        let text_pt = (f.x + rx + rw / 2, f.y + ry + rh / 2);
        assert_eq!(app.hit_test(text_pt), Some((1, HitKind::TitleText)));
        assert_eq!(app.hit_test((f.x + TITLE_CTRL_W + 4, f.y + TITLE_H / 2)), Some((1, HitKind::Title)));
    }

    /// 空标题（仅绘制占位名）不算可点文字区；标题栏在底部时文字命中区跟随移到底部标题带
    #[test]
    fn empty_title_is_not_title_text_and_bottom_titlebar_uses_bottom_band() {
        let mut app = app_with(vec![
            fence(1, 100, 100, 388, 264, 0),
            fence(2, 100, 400, 388, 264, 0),
        ]);
        app.cfg.fences[0].title = "   ".into();
        let f0 = app.fence(1).unwrap().clone();
        assert!(crate::paint::title_text_hit_rect(&f0, app.visible_h(&f0)).is_none());
        assert_eq!(app.hit_test((f0.x + f0.w / 2, f0.y + TITLE_H / 2)), Some((1, HitKind::Title)));

        app.cfg.fences[1].title_pos = crate::config::TitlebarPos::Bottom;
        let f1 = app.fence(2).unwrap().clone();
        let (rx, ry, rw, rh) = crate::paint::title_text_hit_rect(&f1, app.visible_h(&f1)).unwrap();
        assert_eq!((ry, rh), (f1.h - TITLE_H, TITLE_H));
        let text_pt = (f1.x + rx + rw / 2, f1.y + ry + rh / 2);
        assert_eq!(app.hit_test(text_pt), Some((2, HitKind::TitleText)));
        assert_eq!(app.hit_test((f1.x + TITLE_CTRL_W + 4, f1.y + ry + rh / 2)), Some((2, HitKind::Title)));
        assert_eq!(app.hit_test((f1.x + f1.w / 2, f1.y + TITLE_H / 2)), Some((2, HitKind::Body)));
    }

    /// 标题栏在底部（贴顶 / 强制底部）时底边仍可拖拽调高度：底边 8px = Resize(EDGE_B)，
    /// 标题文字区上半部仍单击改名、标题空白上半部仍可拖动；折叠态只剩标题条不触发底边缩放
    #[test]
    fn bottom_titlebar_bottom_edge_resizes_fence_height() {
        let mut app = app_with(vec![fence(1, 100, 100, 388, 264, 4)]);
        app.cfg.fences[0].title_pos = crate::config::TitlebarPos::Bottom;
        let f = app.fence(1).unwrap().clone();
        let cx = f.x + f.w / 2;
        let bottom = (cx, f.y + f.h - 4);
        // 底边 8px 内 → 底边缩放；紧贴底边 1px 同样命中
        assert_eq!(app.hit_test(bottom), Some((1, HitKind::Resize(EDGE_B))));
        assert_eq!(app.hit_test((cx, f.y + f.h - 1)), Some((1, HitKind::Resize(EDGE_B))));
        // 往上离开底边热区 → 回到标题文字 / 标题空白命中
        assert_eq!(
            app.hit_test((cx, f.y + f.h - RESIZE_BORDER - 1)),
            Some((1, HitKind::TitleText))
        );
        assert_eq!(
            app.hit_test((f.x + TITLE_CTRL_W + 4, f.y + f.h - TITLE_H / 2)),
            Some((1, HitKind::Title))
        );
        // 折叠态（只剩标题条）：整条都是标题拖动，不做底边缩放
        app.cfg.fences[0].collapsed = true;
        assert_eq!(
            app.hit_test((f.x + TITLE_CTRL_W + 4, f.y + TITLE_H - 2)),
            Some((1, HitKind::Title))
        );
        // 展开后从底边起拖下拉：高度变大、顶边不动（仍贴顶）
        app.cfg.fences[0].collapsed = false;
        app.begin_drag(1, DragKind::Resize(EDGE_B), bottom);
        app.apply_drag((bottom.0, bottom.1 + 60), false);
        let f2 = app.fence(1).unwrap().clone();
        assert_eq!(f2.y, f.y, "底边缩放不应移动顶边");
        assert!(f2.h > f.h, "底边下拉应撑高：{} -> {}", f.h, f2.h);
    }

    /// 落点卡片 @100% DPI（桌面步进 76、围栏格 91）：对齐 Explorer 项选框——
    /// 宽 76 高 89，中心水平落在项坐标 + 24（48px 图标盒中心），垂直落在格中心
    #[test]
    fn drop_card_matches_explorer_item_box() {
        assert_eq!(crate::app::appearance::icon_visual_w(76), 60);
        assert_eq!(crate::app::appearance::icon_center_offset(60), 24);
        assert_eq!(drop_card_rect(209, 101, 91, 91, 60), (209 - 14, 102, 76, 89));
        // 中心 = (项坐标+24, 格中心)
        let (x, y, w, h) = drop_card_rect(209, 101, 91, 91, 60);
        assert_eq!((x + w / 2, y + h / 2), (209 + 24, 101 + 91 / 2));
    }

    /// 落点高亮卡片与 icon_cell_positions 同一套网格：指针落在格内时返回该格内的图标卡片
    /// （围绕图标本体盒中心居中、左右留白对称）；网格留白 / 图标下方的内容区空白夹到指针
    /// 所在行列的合法格（越界夹到最后一格）
    #[test]
    fn drop_hover_matches_icon_cells_and_clamps_to_grid() {
        let app = app_with(vec![fence(1, 100, 100, 324, 400, 5)]);
        let f = app.fence(1).unwrap().clone();
        let (cw, ch) = app.cell_for(&f);
        let cols = app.cols_for(&f);
        assert_eq!(cols, 3, "5 icons in 3 cols => 2 rows");
        let cells = app.icon_cell_positions(&f);
        let vw = app.icon_visual_w();
        let card = |k: usize| drop_card_rect(cells[k].0, cells[k].1, cw, ch, vw);
        for (k, &(cx, cy)) in cells.iter().enumerate() {
            let h = app.drop_hover_at(cx + cw / 2, cy + ch / 2).expect("格子中心应命中原格");
            assert_eq!(h.fence_id, 1);
            assert_eq!(h.index, k as i32);
            assert_eq!(h.rect, card(k));
            // 卡片以图标本体中心居中共左右留白对称，高度盖满整格（不切第二行标签）
            let (x, y, w, hh) = h.rect;
            let icon_cx = cx + crate::app::appearance::icon_center_offset(vw);
            let (left, right) = (icon_cx - x, (x + w) - icon_cx);
            assert!((left - right).abs() <= 1, "卡片左右留白应对称: left={left} right={right}");
            assert_eq!((y, hh), (cy + 1, ch - 2), "卡片垂直居中且盖满整格");
            assert_eq!(h.color, crate::app::appearance::effective_base(&f));
        }
        // 网格左侧留白（仍在围栏内容区）：夹到第 0 列，矩形 = 第 0 格卡片
        let h = app.drop_hover_at(f.x + 2, cells[0].1 + ch / 2).unwrap();
        assert_eq!((h.index, h.rect), (0, card(0)));
        // 网格右侧留白：夹到最后一列（第 2 格）
        let h = app.drop_hover_at(f.x + f.w - 2, cells[0].1 + ch / 2).unwrap();
        assert_eq!((h.index, h.rect), (2, card(2)));
        // 已有图标下方的大片内容区空白：夹到最后一个合法图标格，不返回 None
        let h = app.drop_hover_at(cells[4].0 + cw / 2, f.y + f.h - 20).unwrap();
        assert_eq!((h.index, h.rect), (4, card(4)));
        // 空围栏：给出第 0 格（新图标将落的位置）
        let app2 = app_with(vec![fence(2, 100, 100, 324, 200, 0)]);
        let f2 = app2.fence(2).unwrap().clone();
        let (cw, ch) = app2.cell_for(&f2);
        let gx = app2.grid_left(&f2);
        let h = app2.drop_hover_at(150, 200).unwrap();
        assert_eq!(h.fence_id, 2);
        assert_eq!(h.index, 0);
        assert_eq!(
            h.rect,
            drop_card_rect(gx, 100 + TITLE_H + CELL_PAD_TOP, cw, ch, app2.icon_visual_w())
        );
    }

    /// 标题带 / 围栏外都不显示落点高亮
    #[test]
    fn drop_hover_ignores_title_band_and_outside() {
        let app = app_with(vec![fence(1, 100, 100, 324, 300, 4)]);
        // 标题带（顶部 TITLE_H 高）：不显示格子高亮
        assert!(app.drop_hover_at(150, 100 + TITLE_H / 2).is_none());
        assert!(app.drop_hover_at(150, 100 + TITLE_H - 1).is_none());
        // 内容区第一像素开始命中
        assert!(app.drop_hover_at(150, 100 + TITLE_H).is_some());
        // 围栏外：左 / 右 / 上 / 下
        assert!(app.drop_hover_at(99, 200).is_none());
        assert!(app.drop_hover_at(100 + 324, 200).is_none());
        assert!(app.drop_hover_at(150, 99).is_none());
        assert!(app.drop_hover_at(150, 100 + 300).is_none());
    }

    /// Peek 浮空预览期间速隐状态保持（icons_hidden 仍为 true），但全部围栏临时按正常显示处理
    /// （含非排除项），drop_hover / hit_test 等交互逻辑跟着恢复正常
    #[test]
    fn peek_showing_temporarily_shows_quick_hidden_fences() {
        let mut app = app_with(vec![
            fence(1, 100, 100, 324, 300, 4),
            FenceConfig { exclude_quick_hide: true, ..fence(2, 500, 100, 324, 300, 4) },
        ]);
        let f1 = app.fence(1).unwrap().clone();
        let f2 = app.fence(2).unwrap().clone();
        // 速隐激活：非排除项隐藏，排除项保持可见
        app.icons_hidden = true;
        assert!(app.quick_hide_covering());
        assert!(app.fence_quick_hidden(&f1));
        assert!(!app.fence_quick_hidden(&f2));
        assert!(app.drop_hover_at(150, 200).is_none());
        assert!(app.hit_test((150, 130)).is_none());
        // Peek 浮空预览：速隐状态保持（icons_hidden 仍为 true），但全部围栏按正常显示
        app.peek_showing = true;
        assert!(app.icons_hidden);
        assert!(!app.quick_hide_covering());
        assert!(!app.fence_quick_hidden(&f1));
        assert!(!app.fence_quick_hidden(&f2));
        assert!(app.hit_test((150, 130)).is_some());
        assert!(app.drop_hover_at(150, 200).is_some());
        assert!(app.drop_hover_at(550, 200).is_some());
        // 收起预览回到速隐遮盖：未排除项重新隐藏、排除项照常显示
        app.peek_showing = false;
        assert!(app.quick_hide_covering());
        assert!(app.fence_quick_hidden(&f1));
        assert!(!app.fence_quick_hidden(&f2));
        assert!(app.drop_hover_at(150, 200).is_none());
        assert!(app.drop_hover_at(550, 200).is_some());
        // 彻底退出速隐：全部恢复显示
        app.icons_hidden = false;
        assert!(!app.quick_hide_covering());
        assert!(!app.fence_quick_hidden(&f1));
        assert!(!app.fence_quick_hidden(&f2));
    }

    /// 折叠态（只剩标题条）与速隐隐藏的围栏都不高亮；速隐排除项照常高亮
    #[test]
    fn drop_hover_skips_collapsed_and_quick_hidden_fences() {
        let mut app = app_with(vec![fence(1, 100, 100, 324, 300, 4), fence(2, 500, 100, 324, 300, 4)]);
        assert!(app.drop_hover_at(150, 200).is_some());
        // 折叠态：即使指针落在原图标格位置也不高亮
        app.cfg.fences[0].collapsed = true;
        assert!(app.drop_hover_at(150, 200).is_none());
        app.cfg.fences[0].collapsed = false;
        // 速隐激活：默认全部隐藏
        app.icons_hidden = true;
        assert!(app.drop_hover_at(150, 200).is_none());
        assert!(app.drop_hover_at(550, 200).is_none());
        // 从速隐排除的围栏保持可见：高亮正常
        app.cfg.fences[1].exclude_quick_hide = true;
        assert!(app.drop_hover_at(550, 200).is_some());
        assert!(app.drop_hover_at(150, 200).is_none());
    }

    /// 标题栏在底部：内容区从面板顶边排（content_top_offset = 0），底部标题带不高亮；
    /// 卷帘动画实时高度不够时（只剩标题条）内容区为空 → 无高亮，完全展开后恢复
    #[test]
    fn drop_hover_bottom_titlebar_offsets_content_and_respects_visible_height() {
        let mut app = app_with(vec![fence(1, 100, 100, 324, 300, 2)]);
        app.cfg.fences[0].title_pos = crate::config::TitlebarPos::Bottom;
        let f = app.fence(1).unwrap().clone();
        assert!(f.titlebar_at_bottom());
        assert_eq!(f.content_top_offset(), 0);
        let (cw, ch) = app.cell_for(&f);
        let cells = app.icon_cell_positions(&f);
        assert_eq!(cells[0].1, f.y + CELL_PAD_TOP, "底部标题栏时首行格子紧贴面板顶部留白");
        let h = app.drop_hover_at(cells[0].0 + cw / 2, cells[0].1 + ch / 2).unwrap();
        assert_eq!(h.rect, drop_card_rect(cells[0].0, cells[0].1, cw, ch, app.icon_visual_w()));
        // 底部标题带（面板最下方 TITLE_H）不高亮；标题带上方 1px 仍是内容区
        assert!(app.drop_hover_at(f.x + f.w / 2, f.y + f.h - TITLE_H / 2).is_none());
        assert!(app.drop_hover_at(f.x + f.w / 2, f.y + f.h - TITLE_H - 1).is_some());
        // 卷帘动画：刚展开（vis_h = TITLE_H）内容区为空 → None；完全展开后恢复
        let now = std::time::Instant::now();
        app.rollup_anims.insert(1, RollAnim { from: TITLE_H, to: TITLE_H, start: now, dur_ms: 10_000 });
        assert!(app.drop_hover_at(cells[0].0 + cw / 2, cells[0].1 + 5).is_none());
        app.rollup_anims.insert(1, RollAnim { from: f.h, to: f.h, start: now, dur_ms: 10_000 });
        assert!(app.drop_hover_at(cells[0].0 + cw / 2, cells[0].1 + 5).is_some());
    }

    /// 溢出滚动偏移 scroll_row 按整行移动网格：同一屏幕位置高亮到下一行图标，
    /// 目标格矩形仍贴在当前可见位置（不跑到围栏外）；scroll_row 与图标布局共用同一套
    /// `clamp_scroll_row` 夹紧（超出 max_scroll 不会错位，放得下的围栏滚动行恒为 0）
    #[test]
    fn drop_hover_applies_scroll_row_offset() {
        // 9 颗 3 列 3 行、高 300 只放得下 2 行 → 可滚动 1 行
        let mut app = app_with(vec![fence(1, 100, 100, 324, 300, 9)]);
        let f = app.fence(1).unwrap().clone();
        let (cw, ch) = app.cell_for(&f);
        let vw = app.icon_visual_w();
        let cols = app.cols_for(&f);
        assert_eq!(cols, 3);
        let gx = app.grid_left(&f);
        let top = f.y + f.content_top_offset() + CELL_PAD_TOP;
        let cells = app.icon_cell_positions(&f);
        // 未滚动：第一可见行是图标 0..2
        let probe_x = cells[1].0 + cw / 2;
        let probe_y = cells[1].1 + ch / 2;
        let card1 = drop_card_rect(cells[1].0, cells[1].1, cw, ch, vw);
        let h0 = app.drop_hover_at(probe_x, probe_y).unwrap();
        assert_eq!((h0.index, h0.rect), (1, card1));
        // 滚动 1 行：同一屏幕位置高亮图标 4（第 1 行第 1 列），矩形位置不变
        app.cfg.fences[0].scroll_row = 1;
        let h1 = app.drop_hover_at(probe_x, probe_y).unwrap();
        assert_eq!(h1.index, 1 + cols);
        assert_eq!(h1.rect, card1);
        // 越界 scroll_row（99）夹紧到 max_scroll=1，不能继续上移错位
        app.cfg.fences[0].scroll_row = 99;
        let h99 = app.drop_hover_at(probe_x, probe_y).unwrap();
        assert_eq!((h99.index, h99.rect), (h1.index, h1.rect));
        // 最后一行最右格（图标 8）落在可见区第 2 行第 3 列
        let cell8 = (gx + 2 * cw, top + ch);
        let h8 = app
            .drop_hover_at(cell8.0 + cw / 2, cell8.1 + ch / 2)
            .unwrap();
        assert_eq!(h8.index, 8);
        assert_eq!(h8.rect, drop_card_rect(cell8.0, cell8.1, cw, ch, vw));
        // 目标格始终在可见内容区内，不越出面板
        let f = app.fence(1).unwrap().clone();
        let h = app.drop_hover_at(f.x + 5, f.y + TITLE_H + 5).unwrap();
        assert!(h.rect.1 >= f.y + TITLE_H && h.rect.1 + h.rect.3 <= f.y + f.h);
        // 放得下的围栏（高 340，3 行全放得下）：scroll_row 无论多大都不该错位高亮
        let mut fits = app_with(vec![fence(1, 100, 100, 324, 340, 9)]);
        fits.cfg.fences[0].scroll_row = 99;
        let ff = fits.fence(1).unwrap().clone();
        let fc = fits.icon_cell_positions(&ff);
        let probe = (fc[1].0 + cw / 2, fc[1].1 + ch / 2);
        let hf = fits.drop_hover_at(probe.0, probe.1).unwrap();
        assert_eq!(hf.index, 1);
    }

    /// 重叠围栏取最上层（后加入）的；上层折叠后回落到下层；spacing_scale 改变步进与列数时
    /// 高亮格仍等于图标落位格
    #[test]
    fn drop_hover_prefers_topmost_fence_and_follows_spacing_scale() {
        let mut app = app_with(vec![fence(1, 100, 100, 388, 300, 4), fence(2, 100, 100, 388, 300, 4)]);
        // App::new 启动时会把重叠围栏挪开：还原成完全重叠，验证层叠顺序（索引靠后者在上层）
        for f in app.cfg.fences.iter_mut() {
            f.x = 100;
            f.y = 100;
        }
        let f2 = app.fence(2).unwrap().clone();
        let cell = app.icon_cell_positions(&f2)[0];
        assert_eq!(app.drop_hover_at(cell.0 + 5, cell.1 + 5).unwrap().fence_id, 2);
        // 上层折叠（只剩标题条）→ 落到下层围栏的同一格
        app.cfg.fences[1].collapsed = true;
        assert_eq!(app.drop_hover_at(cell.0 + 5, cell.1 + 5).unwrap().fence_id, 1);
        app.cfg.fences[1].collapsed = false;
        // spacing_scale 1.2：步进放大、列数重算，高亮格仍与 icon_cell_positions 一致
        for f in app.cfg.fences.iter_mut() {
            f.spacing_scale = 1.2;
        }
        let f = app.fence(1).unwrap().clone();
        let (cw, ch) = app.cell_for(&f);
        assert_eq!(cw, (app.fence_cell_w as f32 * 1.2).round() as i32);
        let scaled = app.icon_cell_positions(&f);
        let h = app.drop_hover_at(scaled[1].0 + cw / 2, scaled[1].1 + ch / 2).unwrap();
        assert_eq!(h.fence_id, 2);
        assert_eq!(h.rect, drop_card_rect(scaled[1].0, scaled[1].1, cw, ch, app.icon_visual_w()));
    }
    /// 溢出度量与钳制：可见行按高度扣标题带与上下留白整行取整；放得下时 max_scroll=0；
    /// 滚轮向下加行、向上减行，到头夹紧
    #[test]
    fn scroll_metrics_clamps_rows_and_wheel_steps() {
        // 324×300 / 9 图标 3 列：3 行内容仅放得下 2 行 → 可滚动 1 行
        let f = fence(1, 100, 100, 324, 300, 9);
        let (cols, total_rows, vis_rows, max_scroll) = scroll_metrics(&f, 91, 91);
        assert_eq!((cols, total_rows, vis_rows, max_scroll), (3, 3, 2, 1));
        assert_eq!(clamp_scroll_row(-5, total_rows, vis_rows), 0);
        assert_eq!(clamp_scroll_row(9, total_rows, vis_rows), 1);
        assert_eq!(clamp_scroll_row(1, 1, 2), 0);
        assert_eq!(clamp_scroll_row(3, 0, 2), 0);
        // 高度 340 刚好放下 3 行：不再溢出
        let fits = fence(1, 100, 100, 324, 340, 9);
        let (cols, total_rows, vis_rows, max_scroll) = scroll_metrics(&fits, 91, 91);
        assert_eq!((cols, total_rows, vis_rows, max_scroll), (3, 3, 3, 0));
        // 滚轮：delta<0 向下（行号增大），delta>0 向上（行号减小）
        assert_eq!(scroll_for_wheel(0, -120, total_rows, vis_rows), 0);
        assert_eq!(scroll_for_wheel(0, -120, 3, 2), 1);
        assert_eq!(scroll_for_wheel(1, -120, 3, 2), 1);
        assert_eq!(scroll_for_wheel(1, 120, 3, 2), 0);
        assert_eq!(scroll_for_wheel(0, 120, 3, 2), 0);
        // 高精度滚轮小增量也至少滚 1 行；一次多刻度滚多行但夹紧
        assert_eq!(scroll_for_wheel(0, -30, 5, 2), 1);
        assert_eq!(scroll_for_wheel(0, -360, 5, 2), 3);
        assert_eq!(scroll_for_wheel(1, -600, 5, 2), 3);
        assert_eq!(scroll_for_wheel(0, 0, 3, 2), 0);
    }

    /// 滚动后可见行映射到 `row - scroll` 的格子，其余行统一停放到围栏左上角并被标记隐藏；
    /// scroll_row 超出范围时按 max_scroll 夹紧，绝不把可见行滚空
    #[test]
    fn scrolled_rows_show_visible_window_and_park_hidden_rows() {
        let mut app = app_with(vec![fence(1, 100, 100, 324, 300, 9)]);
        let f = app.fence(1).unwrap().clone();
        let (cw, ch) = app.cell_for(&f);
        let gx = app.grid_left(&f);
        let top = f.y + f.content_top_offset() + CELL_PAD_TOP;
        assert_eq!((cw, ch), (91, 91));
        assert_eq!(gx, 146);
        assert_eq!(top, 146);
        // 未滚动：前两行可见（0..6），第三行 6..8 停放到左上角并隐藏
        let cells0 = app.icon_cell_positions(&f);
        for (k, &(x, y)) in cells0.iter().enumerate().take(6) {
            assert_eq!((x, y), (gx + (k as i32 % 3) * cw, top + (k as i32 / 3) * ch));
            assert!(!app.icon_scroll_hidden(&f, &format!("i{k}")));
        }
        for (k, cell) in cells0.iter().enumerate().skip(6).take(3) {
            assert_eq!(*cell, (102, 102), "滚出可见区的图标停放在围栏左上角");
            assert!(app.icon_scroll_hidden(&f, &format!("i{k}")));
        }
        // 滚动 1 行：下标 3..8 上移到可见区，第 0 行停放隐藏
        app.cfg.fences[0].scroll_row = 1;
        let f = app.fence(1).unwrap().clone();
        let cells1 = app.icon_cell_positions(&f);
        for (k, cell) in cells1.iter().enumerate().take(3) {
            assert_eq!(*cell, (102, 102));
            assert!(app.icon_scroll_hidden(&f, &format!("i{k}")));
        }
        for (k, &(x, y)) in cells1.iter().enumerate().skip(3) {
            let k = k as i32;
            assert_eq!((x, y), (gx + (k % 3) * cw, top + (k / 3 - 1) * ch));
            assert!(!app.icon_scroll_hidden(&f, &format!("i{k}")));
        }
        // 超出范围的 scroll_row 夹紧到 max_scroll，与滚动 1 行结果一致
        app.cfg.fences[0].scroll_row = 99;
        let f = app.fence(1).unwrap().clone();
        assert_eq!(app.icon_cell_positions(&f), cells1);
    }

    /// 所有行放得下时：布局与旧版逐格一致、没有隐藏行、没有额外隐藏矩区
    #[test]
    fn no_overflow_layout_and_hidden_rects_stay_identical() {
        let app = app_with(vec![fence(1, 100, 100, 324, 400, 5)]);
        let f = app.fence(1).unwrap().clone();
        let (cw, ch) = app.cell_for(&f);
        let gx = app.grid_left(&f);
        let cells = app.icon_cell_positions(&f);
        assert_eq!(cells.len(), 5);
        assert_eq!(scroll_metrics(&f, cw, ch), (3, 2, 3, 0));
        for (k, &(x, y)) in cells.iter().enumerate() {
            let k = k as i32;
            assert_eq!((x, y), (gx + (k % 3) * cw, f.y + TITLE_H + CELL_PAD_TOP + (k / 3) * ch));
            assert!(!app.icon_scroll_hidden(&f, &format!("i{k}")));
        }
        assert!(app.icon_hidden_rects(&f).is_empty());
        // 溢出围栏展开态同样不加卷帘隐藏矩区（隐藏行由 keep 排除 + 面板覆盖，避免误裁可见行）
        let overflow = app_with(vec![fence(2, 100, 100, 324, 300, 9)]);
        let fo = overflow.fence(2).unwrap().clone();
        assert!(overflow.icon_hidden_rects(&fo).is_empty());
    }

    /// 折叠 / 卷帘的隐藏矩区保持原语义（顶部标题栏裁内容区、底部标题栏裁底部标题带）
    #[test]
    fn collapsed_rollup_hidden_rects_still_cover_content_band() {
        let mut app = app_with(vec![fence(1, 100, 100, 324, 300, 9), fence(2, 100, 450, 324, 300, 9)]);
        app.cfg.fences[0].collapsed = true;
        app.cfg.fences[1].collapsed = true;
        app.cfg.fences[1].title_pos = crate::config::TitlebarPos::Bottom;
        let f0 = app.fence(1).unwrap().clone();
        let f1 = app.fence(2).unwrap().clone();
        // 9 图标在 324×300 下溢出：折叠时除卷帘隐藏矩区外再追加停放点隐藏矩区（覆盖左上角一列）
        let r0 = app.icon_hidden_rects(&f0);
        let r1 = app.icon_hidden_rects(&f1);
        assert_eq!(r0.len(), 2);
        assert_eq!(r0[0], (100, 100 + TITLE_H, 324, 300 - TITLE_H));
        let (px, py, pw, ph) = r0[1];
        assert_eq!((px, py, ph), (100, 100, 300));
        assert!(pw >= 91 && 100 + pw <= 100 + 324);
        assert_eq!(r1[0], (100, 450, 324, 300));
        // 展开后卷帘隐藏矩区消失，溢出围栏只靠 keep 排除 + 面板覆盖，不再有额外隐藏矩区
        app.cfg.fences[0].collapsed = false;
        app.cfg.fences[1].collapsed = false;
        let f0 = app.fence(1).unwrap().clone();
        let f1 = app.fence(2).unwrap().clone();
        assert!(app.icon_hidden_rects(&f0).is_empty());
        assert!(app.icon_hidden_rects(&f1).is_empty());
    }

    /// 底部标题栏：滚动后内容从面板顶边（content_top_offset=0）起排，越界 scroll_row 同样夹紧
    #[test]
    fn bottom_titlebar_scroll_starts_content_at_panel_top() {
        let mut app = app_with(vec![fence(1, 100, 100, 324, 300, 9)]);
        app.cfg.fences[0].title_pos = crate::config::TitlebarPos::Bottom;
        app.cfg.fences[0].scroll_row = 1;
        let f = app.fence(1).unwrap().clone();
        assert!(f.titlebar_at_bottom());
        let (cw, ch) = app.cell_for(&f);
        let gx = app.grid_left(&f);
        let top = f.y + CELL_PAD_TOP;
        let cells = app.icon_cell_positions(&f);
        assert_eq!(cells[3], (gx, top));
        assert_eq!(cells[6], (gx, top + ch));
        assert_eq!(cells[8], (gx + 2 * cw, top + ch));
        for (k, cell) in cells.iter().enumerate().take(3) {
            assert_eq!(*cell, (102, 102));
            assert!(app.icon_scroll_hidden(&f, &format!("i{k}")));
        }
        app.cfg.fences[0].scroll_row = 50;
        let f = app.fence(1).unwrap().clone();
        assert_eq!(app.icon_cell_positions(&f), cells);
    }

    /// 滚轮命中围栏：只滚动溢出且展开可见的围栏，一次一刻度一行、到头不越界；
    /// 放得下 / 折叠 / 拖动围栏期间 / 围栏外都不滚动
    #[test]
    fn wheel_scroll_at_only_scrolls_overflowing_expanded_visible_fence() {
        let mut app = app_with(vec![fence(1, 100, 100, 324, 400, 5), fence(2, 500, 100, 324, 300, 9)]);
        // 放得下的围栏不滚动
        assert_eq!(app.wheel_scroll_at((200, 200), -120), None);
        assert_eq!(app.cfg.fences[0].scroll_row, 0);
        // 溢出围栏向下滚 1 行
        assert_eq!(app.wheel_scroll_at((600, 200), -120), Some(2));
        assert_eq!(app.cfg.fences[1].scroll_row, 1);
        // 已到底再向下滚：不越界、返回 None（不吞滚轮事件）
        assert_eq!(app.wheel_scroll_at((600, 200), -120), None);
        assert_eq!(app.cfg.fences[1].scroll_row, 1);
        // 向上滚回顶，到顶后再滚也不动
        assert_eq!(app.wheel_scroll_at((600, 200), 120), Some(2));
        assert_eq!(app.cfg.fences[1].scroll_row, 0);
        assert_eq!(app.wheel_scroll_at((600, 200), 120), None);
        // 围栏之间空隙 / 折叠态不滚动
        assert_eq!(app.wheel_scroll_at((450, 200), -120), None);
        app.cfg.fences[1].collapsed = true;
        assert_eq!(app.wheel_scroll_at((600, 200), -120), None);
        app.cfg.fences[1].collapsed = false;
        // 拖动 / 缩放围栏期间不滚动
        app.begin_drag(2, DragKind::Move, (600, 200));
        assert_eq!(app.wheel_scroll_at((600, 200), -120), None);
        assert_eq!(app.cfg.fences[1].scroll_row, 0);
    }

    /// 着色底板与图标同一套滚动布局：只给当前可见行生成底板，滚出可见区的行不画；
    /// 滚动整行后可见行的底板矩形位置不变（只是换成另一批图标）
    #[test]
    fn tint_plates_follow_scrolled_visible_rows_only() {
        let mut app = app_with(vec![fence(1, 100, 100, 324, 300, 9)]);
        let f = app.fence(1).unwrap().clone();
        let vw = crate::app::appearance::icon_visual_w(75);
        let all = crate::app::appearance::tint_plate_rects(&f, 91, 91, vw);
        // 9 图标 3 列 × 2 可见行：未滚动时只给前 6 颗画底板
        assert_eq!(all.len(), 6);
        let (x0, y0, _, _) = all[0];
        let (x3, y3, _, _) = all[3];
        assert_eq!(x0, x3);
        assert_eq!(y3 - y0, 91);
        assert!(all.iter().all(|&(x, y, w, h)| x >= 0 && y >= 0 && x + w <= f.w && y + h <= f.h));
        app.cfg.fences[0].scroll_row = 1;
        let f = app.fence(1).unwrap().clone();
        let scrolled = crate::app::appearance::tint_plate_rects(&f, 91, 91, vw);
        assert_eq!(scrolled, all);
    }

    /// 右键分层：图标真实项框内算图标（放行 Explorer 原生图标菜单），
    /// 项框外的空白 / 边距算围栏本体（可拖围栏），不能漏给系统桌面菜单；隐藏围栏不命中
    #[test]
    fn right_click_layers_icon_tight_box_vs_fence_blank_area() {
        let mut app = app_with(vec![fence(1, 100, 100, 324, 300, 1)]);
        let f = app.fence(1).unwrap().clone();
        let (ix, iy) = app.icon_cell_positions(&f)[0];
        let (cw, ch) = app.cell_for(&f);
        app.icon_screen = vec![("i0".to_string(), ix, iy)];
        app.rebuild_icon_screen_index();
        // 图标中心：hit_test 放行给 Explorer（None），紧命中为 true
        let center = (ix + cw / 2, iy + ch / 2);
        assert_eq!(app.hit_test(center), None);
        assert!(app.icon_tight_hit(center.0, center.1));
        // 真实项框内、可视线条外（左侧标签边）：hit_test 仍放行 Explorer，但不算紧命中
        let item_edge = (ix - 10, iy + ch / 2);
        assert_eq!(app.hit_test(item_edge), None);
        assert!(!app.icon_tight_hit(item_edge.0, item_edge.1));
        assert_eq!(app.visible_fence_at(item_edge.0, item_edge.1), Some(1));
        // 项框右侧之外（旧实现把整格 91 宽都当图标）：不再是图标，落回围栏本体
        let blank = (ix + 70, iy + ch / 2);
        assert_eq!(app.hit_test(blank), Some((1, HitKind::Body)));
        assert!(!app.icon_tight_hit(blank.0, blank.1));
        assert_eq!(app.visible_fence_at(blank.0, blank.1), Some(1));
        // 围栏外空白：既不是图标也不是围栏
        assert!(!app.icon_tight_hit(900, 900));
        assert_eq!(app.visible_fence_at(900, 900), None);
        // 速隐遮盖：围栏与所有图标都不参与右键判定
        app.icons_hidden = true;
        assert!(!app.icon_tight_hit(center.0, center.1));
        assert_eq!(app.visible_fence_at(item_edge.0, item_edge.1), None);
        app.icons_hidden = false;
        // 非当前页：围栏与归属图标都不命中
        app.cfg.active_page = 2;
        assert!(!app.icon_tight_hit(center.0, center.1));
        assert_eq!(app.visible_fence_at(item_edge.0, item_edge.1), None);
    }

    /// 图标项框水平以「位图中心（项坐标 + icon_center_offset）」居中、宽 = 桌面列宽：
    /// 自由图标项坐标 (14,2)、桌面格 76×100 时真实格是 [0,76)，不是 [14,90)
    #[test]
    fn icon_item_hit_box_is_centered_on_icon_center_not_item_left() {
        let mut app = app_with(vec![]);
        app.cell_w = 76;
        app.cell_h = 100;
        app.icon_screen = vec![("a".to_string(), 14, 2)];
        app.rebuild_icon_screen_index();
        assert!(app.icon_hit_cached(0, 50), "真实格左边缘应命中");
        assert!(app.icon_hit_cached(75, 50), "真实格右边缘应命中");
        assert!(!app.icon_hit_cached(76, 50), "下一列起点不属于该图标");
        // 图标本体 60 宽围绕中心 38：8..68
        assert!(app.icon_tight_hit(8, 50));
        assert!(app.icon_tight_hit(67, 50));
        assert!(!app.icon_tight_hit(7, 50));
        assert!(!app.icon_tight_hit(68, 50));
        assert_eq!(app.icon_cached_at(0, 50), Some("a"));
        assert_eq!(app.icon_cached_at(76, 50), None);
        // 归属图标同样用桌面列宽包围图标中心，而不是围栏格步进 91 从项坐标起算
        let mut f = fence(1, 100, 100, 324, 300, 1);
        f.icons = vec!["a".to_string()];
        app.cfg.fences = vec![f.clone()];
        let (ix, iy) = app.icon_cell_positions(&f)[0];
        app.icon_screen = vec![("a".to_string(), ix, iy)];
        app.rebuild_icon_screen_index();
        assert!(app.icon_hit_cached(ix - 14, iy + 10));
        assert!(!app.icon_hit_cached(ix + 62, iy + 10));
        assert_eq!(app.icon_cached_at(ix - 14, iy + 10), Some("a"));
    }
}
