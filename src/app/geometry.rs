use super::*;
use super::layout::{self, Rect};

/// 拖动 / 缩放几何状态机（begin_drag / apply_drag / magnet_pull），仍是 `impl App` 的方法
mod drag;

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
        crate::monitors::work_for_rect(&self.monitors, (x, y, x + w, y + h), self.work_area)
    }

    /// 虚拟桌面范围 (left, top, right, bottom)：所有显示器并集；无显示器数据时退回主屏 0..screen
    pub(crate) fn desktop_bounds(&self) -> (i32, i32, i32, i32) {
        if self.monitors.is_empty() {
            return (0, 0, self.screen.0, self.screen.1);
        }
        let (vx, vy, vw, vh) = crate::monitors::virtual_screen_of(&self.monitors);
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
    /// 图标是 Explorer 的真实项，位置就是围栏里的真实桌面坐标，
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

    /// 图标拖动时的落点高亮格（拖动悬停目标格高亮卡片）。纯几何、无副作用：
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
                if pt.1 >= top {
                    // 规则网格直接按坐标反推行 / 列，O(1) 判定（钩子每次鼠标移动都会调用 hit_test）。
                    // 列取商左右各看一格：Explorer 项框以图标中心居中，可能比格宽略宽 / 略窄导致跨界。
                    let (cw, chh) = self.cell_for(f);
                    let cw = cw.max(1);
                    let chh = chh.max(1);
                    let (_, total_rows, vis_rows, _max_scroll) = scroll_metrics(f, cw, chh);
                    let scroll = clamp_scroll_row(f.scroll_row, total_rows, vis_rows);
                    let rel_row = (pt.1 - top) / chh;
                    if rel_row < vis_rows {
                        let row = scroll + rel_row;
                        let q = (pt.0 - gx).div_euclid(cw);
                        let n = f.icons.len() as i32;
                        let dw = self.cell_w.max(1);
                        let vw = self.icon_visual_w();
                        let cy = top + rel_row * chh;
                        for col in [q - 1, q, q + 1] {
                            if col < 0 || col >= cols {
                                continue;
                            }
                            if row * cols + col >= n {
                                continue;
                            }
                            let cx = gx + col * cw;
                            let (ix0, ix1) = super::appearance::icon_item_x_range(cx, dw, vw);
                            if pt.0 >= ix0 && pt.0 < ix1 && pt.1 >= cy && pt.1 < cy + chh {
                                return None;
                            }
                        }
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
}

#[cfg(test)]
mod tests;
