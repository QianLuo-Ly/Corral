use super::*;

pub(super) fn push_dirty_rect(d: &mut Dock, r: RECT) {
    if r.right <= r.left || r.bottom <= r.top {
        return;
    }
    d.need_post = true;
    if d.pending_full {
        return;
    }
    // 去重 / 合并：和已有待画区域相交（含包含）就合并成并集，避免每帧叠好几块几乎重合的条带。
    // 拖动 / 卷帘每帧都会重复提交相近的条带，只追加不合并的话块数会被撑爆进而退化成整屏重画
    let mut r = r;
    while let Some(i) = d.pending_dirty.iter().position(|p| rect_intersects(p, &r)) {
        let old = d.pending_dirty.remove(i);
        r = rect_union(old, r);
    }
    d.pending_dirty.push(r);
    // 超过上限时优先把「合并后面积增量最小」的两块拼成大矩形，而不是直接升级为整面重绘：
    // 整面重绘会强制 Explorer 把所有桌面图标（包括与本次拖动无关的）重画一遍，快速拖围栏时
    // 每帧一次整面刷新就是满屏图标偶发闪烁的根因。
    while d.pending_dirty.len() > MAX_DIRTY {
        let mut best: Option<(usize, usize, i64)> = None;
        let n = d.pending_dirty.len();
        for i in 0..n {
            for j in (i + 1)..n {
                let a = d.pending_dirty[i];
                let b = d.pending_dirty[j];
                let merged = rect_union(a, b);
                let area = |r: RECT| (r.right - r.left).max(0) as i64 * (r.bottom - r.top).max(0) as i64;
                let grow = area(merged) - area(a) - area(b);
                if best.is_none_or(|(_, _, g)| grow < g) {
                    best = Some((i, j, grow));
                }
            }
        }
        match best {
            Some((i, j, _)) => {
                let b = d.pending_dirty.remove(j);
                let a = d.pending_dirty.remove(i);
                d.pending_dirty.push(rect_union(a, b));
            }
            None => break,
        }
    }
}
/// 当前格子尺寸（用于按图标矩形标脏）；App 借不到时回退最近一次缓存值
pub(super) fn dirty_cell_size() -> (i32, i32) {
    match crate::app::try_app().and_then(|a| a.try_borrow().ok()) {
        Some(a) => {
            let size = (a.cell_w.max(a.fence_cell_w).max(1), a.cell_h.max(a.fence_cell_h).max(1));
            if let Ok(mut c) = LAST_CELL.lock() {
                *c = size;
            }
            size
        }
        None => LAST_CELL.lock().ok().map(|g| *g).unwrap_or((76, 100)),
    }
}

/// 把一组钉子（ListView 客户区坐标）按 240px 块聚类后标脏，避免分散的钉子合成一个全屏大脏区。
/// `set` 中同时包含旧位置与新位置：ListView 只在无效区相交时才绘制对应项，
/// 两边都标脏才不会留残影或整颗消失。
pub(super) fn push_pin_dirty_clustered(d: &mut Dock, set: &[(i32, i32, i32)]) {
    const CELL: i32 = 240;
    let (ox, oy) = lv_origin();
    let (cw, ch) = dirty_cell_size();
    let mut buckets_keys = [(0i32, 0i32); MAX_PINS];
    let mut buckets_bounds = [[i32::MAX, i32::MAX, i32::MIN, i32::MIN]; MAX_PINS];
    let mut n_buckets = 0usize;
    for &(idx, x, y) in set {
        if idx < 0 {
            continue;
        }
        let key = (x.div_euclid(CELL), y.div_euclid(CELL));
        let mut found = None;
        for (i, k) in buckets_keys.iter().enumerate().take(n_buckets) {
            if *k == key {
                found = Some(i);
                break;
            }
        }
        match found {
            Some(i) => {
                let e = &mut buckets_bounds[i];
                e[0] = e[0].min(x);
                e[1] = e[1].min(y);
                e[2] = e[2].max(x + cw);
                e[3] = e[3].max(y + ch);
            }
            None => {
                if n_buckets >= MAX_PINS {
                    continue;
                }
                buckets_keys[n_buckets] = key;
                buckets_bounds[n_buckets] = [x, y, x + cw, y + ch];
                n_buckets += 1;
            }
        }
    }
    for r in &buckets_bounds[..n_buckets] {
        if r[2] <= r[0] || r[3] <= r[1] {
            continue;
        }
        let mut rr = RECT {
            left: r[0] + ox,
            top: r[1] + oy,
            right: r[2] + ox,
            bottom: r[3] + oy,
        };
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InflateRect(&mut rr, 6, 6);
        }
        push_dirty_rect(d, rr);
    }
}

/// 驱动模式下按「图标实际占用的矩形」逐项标脏（旧位置 + 新位置）。
///
/// 驱动模式的 pins 是 DLL 逐帧推进真实位置的目标：Explorer 移动项时一般会让旧/新项矩形失效，
/// 这里仍按真实图标尺寸补一遍，保证每一帧被移动的图标一定重画；但绝不能用 240px 聚类块 ——
/// 那会把周边的邻格图标一起卷进同步重绘，一帧就是大半张桌面，动画必然掉帧、闪屏。
pub(super) fn push_pin_dirty_precise(d: &mut Dock, set: &[(i32, i32, i32)]) {
    let (ox, oy) = lv_origin();
    let (cw, ch) = dirty_cell_size();
    for &(idx, x, y) in set {
        if idx < 0 {
            continue;
        }
        push_dirty_rect(
            d,
            RECT {
                left: x + ox - 6,
                top: y + oy - 4,
                right: x + ox + cw + 6,
                bottom: y + oy + ch + 4,
            },
        );
    }
}
