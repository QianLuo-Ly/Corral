//! 新建围栏：托盘/菜单新建、点击点新建、右键拖框创建。
//! 所有入口都经过 `layout` 的防重叠摆放，保证新围栏不会压住已有围栏。

use super::*;

impl App {
    fn new_fence_style(&self) -> (usize, f32) {
        let st = &self.cfg.settings;
        (
            st.default_color.min(crate::config::PALETTE.len() - 1),
            st.default_opacity.clamp(0.25, 1.0),
        )
    }

    /// 新增一个空围栏（托盘菜单 / 围栏菜单「新建围栏」），沿用默认外观，标题留空由用户命名。
    /// 用默认尺寸在桌面上就近找一个不与已有围栏重叠的空位。
    pub fn add_fence(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        let n = self.cfg.fences.len() as i32;
        let px = 96 + (n % 5) * 36;
        let py = 96 + ((n / 5) % 6) * 36;
        let def = FenceConfig::default();
        let pref = (px, py, def.w, def.h);
        // 默认落点在主屏（或包含该点的显示器）工作区里找空位
        let work = self.work_for_rect_xywh(px, py, def.w, def.h);
        let spot = layout::find_free_spot(pref, &self.cfg.fences, work);
        let (color, opacity) = self.new_fence_style();
        // 新围栏归属当前桌面页（在非默认页新建时不会一出生就被隐藏）
        let page = self.cfg.active_page;
        self.cfg.fences.push(FenceConfig {
            id,
            title: String::new(),
            x: spot.0,
            y: spot.1,
            w: spot.2,
            h: spot.3,
            color,
            opacity,
            page,
            ..Default::default()
        });
        id
    }

    /// 在屏幕坐标 (ax, ay) 处新建空围栏：以点击点为视觉中心摆放，
    /// 若与已有围栏重叠则就近挪到空位，并始终限制在点击点所在显示器的工作区内。
    pub fn add_fence_at(&mut self, ax: i32, ay: i32, _screen: (i32, i32)) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        let w = 340i32;
        let h = 240i32;
        // 点击点所在显示器的工作区（点到负坐标副屏上也能正确落在副屏里）
        let work = crate::monitors::work_for_rect(&self.monitors, (ax, ay, ax + 1, ay + 1), self.work_area);
        let (wl, wt, wr, wb) = work;
        let x = (ax - w / 2).clamp(wl, (wr - w).max(wl));
        let y = (ay - 24).clamp(wt, (wb - h).max(wt));
        let spot = layout::find_free_spot((x, y, w, h), &self.cfg.fences, work);
        let (color, opacity) = self.new_fence_style();
        let page = self.cfg.active_page;
        self.cfg.fences.push(FenceConfig {
            id,
            title: String::new(),
            x: spot.0,
            y: spot.1,
            w: spot.2,
            h: spot.3,
            color,
            opacity,
            page,
            ..Default::default()
        });
        id
    }

    /// 把拖拽时吸附后的四条边整理成合法围栏矩形：
    /// 小于最小值时沿拖动方向朝终点补足，最后整体限制在虚拟屏内。返回 (x, y, w, h)。
    /// `screen` 为虚拟屏 (x, y, w, h)：多显示器时含副屏负坐标与并集尺寸，不再局限于主屏。
    #[allow(clippy::too_many_arguments)]
    pub fn draft_rect_from_edges(
        ax: i32,
        ay: i32,
        bx: i32,
        by: i32,
        mut l: i32,
        mut t: i32,
        mut r: i32,
        mut b: i32,
        screen: (i32, i32, i32, i32),
    ) -> (i32, i32, i32, i32) {
        if r - l < MIN_W {
            if bx >= ax {
                r = l + MIN_W;
            } else {
                l = r - MIN_W;
            }
        }
        if b - t < MIN_H {
            if by >= ay {
                b = t + MIN_H;
            } else {
                t = b - MIN_H;
            }
        }
        let (vx, vy, vw, vh) = screen;
        let vw = vw.max(MIN_W);
        let vh = vh.max(MIN_H);
        let w = (r - l).min(vw);
        let h = (b - t).min(vh);
        let x = l.clamp(vx, vx + (vw - w).max(0));
        let y = t.clamp(vy, vy + (vh - h).max(0));
        (x, y, w, h)
    }

    /// 拖框创建分区：矩形 (x, y, w, h)（屏幕坐标）内、中心点落在其中的未归属桌面图标归入新围栏。
    /// 新围栏标题留空，由创建后的命名输入框让用户自己填；与已有围栏重叠时就近挪到空位。
    pub fn create_fence_in_rect(&mut self, x0: i32, y0: i32, w: i32, h: i32) -> u32 {
        let mut icons: Vec<String> = Vec::new();
        if let Some(d) = self.desk.as_ref() {
            let lv_o = d.lv_origin;
            let vw = super::appearance::icon_visual_w(self.cell_w);
            let icon_cx = super::appearance::icon_center_offset(vw);
            let row_h = self.cell_h.max(1);
            for ic in d.read_icons().unwrap_or_default() {
                let (ix, iy) = (ic.x + lv_o.0, ic.y + lv_o.1);
                let cx = ix + icon_cx;
                let cy = iy + row_h / 2;
                let in_rect = cx >= x0 && cx < x0 + w && cy >= y0 && cy < y0 + h;
                let owned = self
                    .cfg
                    .fences
                    .iter()
                    .any(|f| f.icons.iter().any(|n| n == &ic.name));
                if in_rect && !owned {
                    icons.push(ic.name);
                }
            }
        }
        let id = self.next_id;
        self.next_id += 1;
        // 拖框所在显示器的工作区（副屏上拖框创建也留在副屏）
        let work = self.work_for_rect_xywh(x0, y0, w, h);
        let spot = layout::find_free_spot((x0, y0, w, h), &self.cfg.fences, work);
        let (color, opacity) = self.new_fence_style();
        let page = self.cfg.active_page;
        self.cfg.fences.push(FenceConfig {
            id,
            title: String::new(),
            x: spot.0,
            y: spot.1,
            w: spot.2,
            h: spot.3,
            color,
            opacity,
            icons,
            page,
            ..Default::default()
        });
        id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draft_rect_uses_virtual_screen_with_negative_origin() {
        // 左置副屏 + 主屏的虚拟屏：(-1920, 0, 3840, 1080)
        let vs = (-1920, 0, 3840, 1080);
        // 副屏负坐标区内的小框：向终点方向补足最小尺寸，不越界
        let r = App::draft_rect_from_edges(-100, 100, -10, 200, -100, 100, -10, 200, vs);
        assert_eq!(r, (-100, 100, MIN_W, MIN_H));
        // 越出虚拟屏左上角 → 钳回虚拟屏原点（副屏区域），而不是只认主屏 (0, 0)
        let r = App::draft_rect_from_edges(-3000, -200, -2900, -150, -3000, -200, -2900, -150, vs);
        assert_eq!(r, (-1920, 0, MIN_W, MIN_H));
        // 跨越副屏 / 主屏的大框保持原尺寸与位置（不被裁回主屏范围）
        let r = App::draft_rect_from_edges(50, 100, 1000, 600, 50, 100, 1000, 600, vs);
        assert_eq!(r, (50, 100, 950, 500));
        // 宽度超出虚拟屏宽度时封顶到虚拟屏宽
        let r = App::draft_rect_from_edges(0, 100, 5000, 600, 0, 100, 5000, 600, vs);
        assert_eq!(r, (-1920, 100, 3840, 500));
    }
}
