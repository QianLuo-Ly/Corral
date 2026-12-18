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

/// 面板从 `old` 挪到 `new` 后，桌面图标列表里必须重绘的条带：两块的对称差（最多 4 条）。
/// 让出来的部分要露出壁纸 / 抹掉旧图标，新盖住的部分里可能露出了图标。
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