//! 脏区与裁剪几何：矩形相交 / 并 / 差、对称差条带、钉住项包围盒（纯坐标运算）。

use super::*;

pub(super) fn rect_intersects(a: &RECT, b: &RECT) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

pub(super) fn rect_union(a: RECT, b: RECT) -> RECT {
    RECT {
        left: a.left.min(b.left),
        top: a.top.min(b.top),
        right: a.right.max(b.right),
        bottom: a.bottom.max(b.bottom),
    }
}

pub(super) fn hidden_rect(r: &(i32, i32, i32, i32)) -> RECT {
    // 稍微外扩几像素，确保被隐藏 / 重新露出的图标边缘都进重绘区
    RECT { left: r.0 - 4, top: r.1 - 4, right: r.0 + r.2 + 4, bottom: r.1 + r.3 + 4 }
}

/// a 减去 b（最多 4 块）
pub(super) fn rect_sub(a: RECT, b: RECT) -> Vec<RECT> {
    if b.right <= a.left || b.left >= a.right || b.bottom <= a.top || b.top >= a.bottom {
        return vec![a];
    }
    let mut out = Vec::new();
    if b.top > a.top {
        out.push(RECT { left: a.left, top: a.top, right: a.right, bottom: b.top.min(a.bottom) });
    }
    if b.bottom < a.bottom {
        out.push(RECT { left: a.left, top: b.bottom.max(a.top), right: a.right, bottom: a.bottom });
    }
    let t = a.top.max(b.top);
    let bot = a.bottom.min(b.bottom);
    if t < bot {
        if b.left > a.left {
            out.push(RECT { left: a.left, top: t, right: b.left.min(a.right), bottom: bot });
        }
        if b.right < a.right {
            out.push(RECT { left: b.right.max(a.left), top: t, right: a.right, bottom: bot });
        }
    }
    out.into_iter().filter(|r| r.right > r.left && r.bottom > r.top).collect()
}

/// a 减去一组矩形
pub(super) fn rect_diff(a: RECT, others: &[RECT]) -> Vec<RECT> {
    let mut cur = vec![a];
    for o in others {
        let mut next = Vec::new();
        for r in cur {
            next.extend(rect_sub(r, *o));
        }
        cur = next;
        if cur.is_empty() {
            break;
        }
    }
    cur
}

/// 面板从 `old` 挪到 `new` 后，旧面板不再覆盖、必须重绘以露出壁纸的条带（`old - new`，最多 4 条）。
/// 新面板本身（`new`）由调用方另行加入脏区。
pub fn xor_strips(old: RECT, new: RECT) -> Vec<RECT> {
    let mut v = Vec::new();
    // 左右两条（全高）
    if old.left < new.left {
        v.push(RECT { left: old.left, top: old.top, right: new.left.min(old.right), bottom: old.bottom });
    }
    if old.right > new.right {
        v.push(RECT { left: new.right.max(old.left), top: old.top, right: old.right, bottom: old.bottom });
    }
    // 上下两条（只取两者 x 方向的重叠段）
    let (l, r) = (old.left.max(new.left), old.right.min(new.right));
    if l < r {
        if old.top < new.top {
            v.push(RECT { left: l, top: old.top, right: r, bottom: new.top.min(old.bottom) });
        }
        if old.bottom > new.bottom {
            v.push(RECT { left: l, top: new.bottom.max(old.top), right: r, bottom: old.bottom });
        }
    }
    v.into_iter().filter(|r| r.right > r.left && r.bottom > r.top).collect()
}

/// 桌面图标列表的客户区原点（屏幕坐标）；App 正在被借用时退回缓存值
pub(super) fn lv_origin() -> (i32, i32) {
    if let Some(a) = crate::app::try_app() {
        if let Ok(a) = a.try_borrow() {
            if let Some(d) = a.desk.as_ref() {
                if let Ok(mut o) = LAST_LV_ORIGIN.lock() {
                    *o = d.lv_origin;
                }
                return d.lv_origin;
            }
        }
    }
    LAST_LV_ORIGIN.lock().ok().map(|g| *g).unwrap_or((0, 0))
}

/// 把「图标钉住位置」集合的包围盒（图标 + 标签）并进脏矩形
pub fn pins_bbox(pins: &[(i32, i32, i32)]) -> Option<RECT> {
    let (cw, ch) = {
        let cached = match crate::app::try_app().and_then(|a| {
            a.try_borrow()
                .ok()
                .map(|a| (a.cell_w.max(a.fence_cell_w), a.cell_h.max(a.fence_cell_h)))
        }) {
            Some((w, h)) => {
                if let Ok(mut c) = LAST_CELL.lock() {
                    *c = (w.max(1), h.max(1));
                }
                (w.max(1), h.max(1))
            }
            None => LAST_CELL.lock().ok().map(|g| *g).unwrap_or((76, 100)),
        };
        cached
    };
    let (ox, oy) = lv_origin();
    let mut r: Option<RECT> = None;
    for (x, y) in pins.iter().map(|p| (p.1, p.2)) {
        let c = RECT { left: x + ox, top: y + oy, right: x + ox + cw, bottom: y + oy + ch };
        r = Some(match r {
            None => c,
            Some(mut u) => {
                u.left = u.left.min(c.left);
                u.top = u.top.min(c.top);
                u.right = u.right.max(c.right);
                u.bottom = u.bottom.max(c.bottom);
                u
            }
        });
    }
    r
}
#[cfg(test)]
mod tests {
    use super::*;

    const fn r(l: i32, t: i32, rt: i32, b: i32) -> RECT {
        RECT { left: l, top: t, right: rt, bottom: b }
    }

    fn tup(v: &[RECT]) -> Vec<(i32, i32, i32, i32)> {
        let mut out: Vec<_> = v.iter().map(|x| (x.left, x.top, x.right, x.bottom)).collect();
        out.sort_unstable();
        out
    }

    #[test]
    fn rect_intersects_is_half_open() {
        assert!(rect_intersects(&r(0, 0, 10, 10), &r(5, 5, 15, 15)));
        assert!(!rect_intersects(&r(0, 0, 10, 10), &r(10, 0, 20, 10)));
        assert!(!rect_intersects(&r(0, 0, 10, 10), &r(0, 10, 10, 20)));
        assert!(!rect_intersects(&r(0, 0, 10, 10), &r(20, 20, 30, 30)));
    }

    #[test]
    fn rect_union_bounds_both() {
        let u = rect_union(r(0, 0, 10, 10), r(5, -2, 20, 4));
        assert_eq!((u.left, u.top, u.right, u.bottom), (0, -2, 20, 10));
    }

    #[test]
    fn rect_sub_disjoint_returns_input() {
        let a = r(0, 0, 10, 10);
        let out = rect_sub(a, r(20, 20, 30, 30));
        assert_eq!(tup(&out), vec![(0, 0, 10, 10)]);
    }

    #[test]
    fn rect_sub_center_carves_four_strips() {
        // b 完整落在 a 内 → 上、下、左、右四块，互不重叠且并集恰好补齐 a 减 b 的面积
        let a = r(0, 0, 100, 100);
        let b = r(20, 30, 60, 70);
        let out = rect_sub(a, b);
        assert_eq!(
            tup(&out),
            vec![(0, 0, 100, 30), (0, 30, 20, 70), (0, 70, 100, 100), (60, 30, 100, 70)]
        );
        // 面积守恒
        let area = |x: &RECT| (x.right - x.left) as i64 * (x.bottom - x.top) as i64;
        let covered: i64 = out.iter().map(area).sum();
        assert_eq!(covered, area(&a) - area(&b));
    }

    #[test]
    fn rect_sub_partial_overlap_stays_inside_a() {
        let a = r(0, 0, 10, 10);
        for b in [r(-5, -5, 5, 5), r(5, 5, 15, 15), r(-5, 5, 5, 15), r(5, -5, 15, 5)] {
            let out = rect_sub(a, b);
            let area = |x: &RECT| (x.right - x.left) as i64 * (x.bottom - x.top) as i64;
            let covered: i64 = out.iter().map(area).sum();
            assert_eq!(covered, area(&a) - area(&r(b.left.max(0), b.top.max(0), b.right.min(10), b.bottom.min(10))));
            for x in &out {
                assert!(x.left >= a.left && x.top >= a.top && x.right <= a.right && x.bottom <= a.bottom);
                assert!(x.right > x.left && x.bottom > x.top);
            }
        }
    }

    #[test]
    fn rect_diff_applies_all_rects() {
        let a = r(0, 0, 30, 10);
        let out = rect_diff(a, &[r(0, 0, 10, 10), r(20, 0, 30, 10)]);
        assert_eq!(tup(&out), vec![(10, 0, 20, 10)]);
        assert!(rect_diff(a, &[r(-1, -1, 31, 11)]).is_empty());
    }

    #[test]
    fn xor_strips_identical_is_empty() {
        assert!(xor_strips(r(10, 10, 110, 60), r(10, 10, 110, 60)).is_empty());
    }

    #[test]
    fn xor_strips_pure_translation_returns_retired_part() {
        // 等尺寸纯右移：只返回旧面板让出的左侧条带（新盖住的部分由调用方另行加入脏区）
        let old = r(0, 0, 100, 50);
        let new = r(40, 0, 140, 50);
        assert_eq!(tup(&xor_strips(old, new)), vec![(0, 0, 40, 50)]);
        // 只下移：顶部旧条带只在 x 重叠段内
        let old = r(0, 0, 100, 50);
        let new = r(0, 20, 100, 70);
        assert_eq!(tup(&xor_strips(old, new)), vec![(0, 0, 100, 20)]);
    }

    #[test]
    fn xor_strips_fully_disjoint_is_old_only() {
        let out = xor_strips(r(0, 0, 10, 10), r(20, 20, 30, 30));
        assert_eq!(tup(&out), vec![(0, 0, 10, 10)]);
    }

    #[test]
    fn xor_strips_shrink_inside_old() {
        // 新的完全在旧的里面（外扩 → 内缩）：四条边各让出一圈，不外溢
        let old = r(0, 0, 100, 100);
        let new = r(10, 10, 90, 90);
        let out = xor_strips(old, new);
        let area = |x: &RECT| (x.right - x.left) as i64 * (x.bottom - x.top) as i64;
        let covered: i64 = out.iter().map(area).sum();
        assert_eq!(covered, area(&old) - area(&new));
        for x in &out {
            assert!(x.left >= old.left && x.top >= old.top && x.right <= old.right && x.bottom <= old.bottom);
        }
    }
}
