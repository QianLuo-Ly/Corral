use super::*;
use std::collections::HashSet;
use std::sync::Mutex;

/// Explorer 重启后旧窗口 / 旧绘制的缓存全部作废：清空面板缓存，并让裁剪与归属重新发布
pub(crate) fn reset_caches() {
    if let Ok(mut m) = PANEL_PREV.lock() {
        m.clear();
    }
    if let Ok(mut m) = FRAME_CACHE.lock() {
        m.clear();
    }
    if let Ok(mut m) = BODY_CACHE.lock() {
        m.clear();
    }
    if let Ok(mut m) = BASE_CACHE.lock() {
        m.clear();
    }
    if let Ok(mut m) = ICON_CLIP.lock() {
        m.clear();
    }
    if let Ok(mut m) = ICON_VISUAL.lock() {
        *m = vec![(i32::MIN, 0, 0, 0)];
    }
    if let Ok(mut m) = ICON_KEEP.lock() {
        m.clear();
    }
    // Explorer 重启 / 渲染缓存整体作废：残留的拖放落点高亮一并隐藏，等下一次拖动重新指向
    unsafe { hide_drop_highlight() };
}

/// 按每个贴顶围栏当前「逻辑状态」算出「该挖掉哪块桌面 ListView 绘制区域」，提交给 SysListView32。
///
/// 绘制钩子裁剪：图标位置完全不动，卷起时把图标所在行整块裁掉，
/// 展开时解除裁剪，图标由 Explorer 正常绘制。
///
/// 为什么只在状态切换那一刻改一次 region，而不是跟着动画高度逐帧改：
/// Explorer 对跨进程 `SetWindowRgn` 的响应是异步的，录屏 + 高频像素采样实测：从改 region
/// 到列表视图实际重绘完成稳定滞后 ~230-250ms（与动画时长无关，加长动画到 900ms 测得图标在
/// 动画中段才出现），且 RedrawWindow / SetWindowPos(SWP_FRAMECHANGED) / 同步 Shell 查询都
/// 无法把它提前；逐帧改反而互相作废，图标拖到动画结束才整块冒出。
/// 所以改成状态切换瞬间一次到位：展开（鼠标进入）立刻解除裁剪、折叠（鼠标离开）立刻整块裁掉，
/// 把整段展开动画（220ms）留给 Explorer 那一次重绘，效果是面板展开到底的同时图标整块显示。
/// - 展开动画中按「已展开」处理（不裁剪）→ 立刻把解除裁剪的请求发给 Explorer；
/// - 折叠动画中按「已折叠」处理（整块裁剪）→ 立刻把裁掉图标的请求发给 Explorer；
/// - 没有归属图标的围栏不参与裁剪；没有围栏需要裁剪时清除 region。
pub(crate) unsafe fn update_icon_clipping() {
    // 逐帧视觉裁剪交给 explorer 里的绘制钩子：
    // 面板当前盖到哪里、标题条在哪里，图标就只画到那之外露出的部分。
    // 必须放在最前面：下面的 region 逻辑只在「折叠/展开状态切换」时才变化，未变化会提前返回。
    push_visual_clip();
    let mut hidden: Vec<(i32, i32, i32, i32)> =
        HIDDEN_SCRATCH.with(|c| std::mem::take(&mut *c.borrow_mut()));
    hidden.clear();
    {
        let a = app::app().borrow();
        for f in &a.cfg.fences {
            // 非当前页围栏：整块裁剪（钩子不可用时的 region 降级路径也要把它的归属图标裁掉）
            if a.fence_page_hidden(f) {
                hidden.push(a.page_hidden_rect(f));
                continue;
            }
            // Tab 组非激活成员：图标已停放到屏幕外，共享矩形归激活成员管（不能再按它的折叠态裁共享区域）
            if a.fence_tab_hidden(f) {
                continue;
            }
            let eff_collapsed = match a.rollup_anims.get(&f.id) {
                Some(anim) => anim.to <= anim.from, // 折叠动画中按折叠态处理
                None => f.collapsed,
            };
            if !eff_collapsed {
                continue;
            }
            // 没有归属图标就没有需要隐藏的东西（ListView 这块区域本来就是空的）
            if f.icons.is_empty() {
                continue;
            }
            // 从第一行图标格子的上沿开始整块裁到围栏底：图标格子固定在展开态坐标，与动画高度无关
            let cell_y0 = f.y + f.content_top_offset() + app::CELL_PAD_TOP;
            let bottom = f.y + f.h;
            if cell_y0 < bottom {
                hidden.push((f.x, cell_y0, f.w, bottom - cell_y0));
            }
        }
    }
    // 动画每帧高度都变，这里只在集合真的变化时重建 GDI region，避免无谓开销
    let mut guard = match ICON_CLIP.lock() {
        Ok(g) => g,
        Err(_) => {
            HIDDEN_SCRATCH.with(|c| *c.borrow_mut() = hidden);
            return;
        }
    };
    if *guard == hidden {
        drop(guard);
        HIDDEN_SCRATCH.with(|c| *c.borrow_mut() = hidden);
        return;
    }
    // 交换而不是克隆：交换后 guard 里是本次的新集合，hidden 拿到旧集合（容量归还 scratch 复用）
    std::mem::swap(&mut *guard, &mut hidden);
    // 绘制钩子可用时，视觉裁剪 + 点击穿透都由它在 explorer 进程内完成（见 push_visual_clip）；
    // 只有钩子不可用（注入失败）时才退回跨进程 region 裁剪的老路径——那条路重绘滞后两三百毫秒，
    // 正是「图标比面板慢半拍」的根源。
    if !crate::dock::active() {
        let a = app::app().borrow();
        if a.desk.is_some() {
            crate::platform::desk_host::with(|d| d.set_icon_clip(&guard));
        }
    }
    drop(guard);
    HIDDEN_SCRATCH.with(|c| *c.borrow_mut() = hidden);
}

/// 隐藏矩形数量超过共享内存上限 `max` 时，反复把「合并后并集面积最小」的一对矩形合并，
/// 直到数量不超限：保证所有需要隐藏的区域仍被并集覆盖（不会因为截断漏掉某个非当前页围栏）。
fn compact_rects(rects: &mut Vec<(i32, i32, i32, i32)>, max: usize) {
    let union = |a: (i32, i32, i32, i32), b: (i32, i32, i32, i32)| -> (i32, i32, i32, i32) {
        let x0 = a.0.min(b.0);
        let y0 = a.1.min(b.1);
        let x1 = (a.0 + a.2).max(b.0 + b.2);
        let y1 = (a.1 + a.3).max(b.1 + b.3);
        (x0, y0, x1 - x0, y1 - y0)
    };
    while rects.len() > max.max(1) {
        let mut best = (0usize, 1usize, i64::MAX);
        for i in 0..rects.len() {
            for j in (i + 1)..rects.len() {
                let u = union(rects[i], rects[j]);
                let area = u.2 as i64 * u.3 as i64;
                if area < best.2 {
                    best = (i, j, area);
                }
            }
        }
        let (i, j, _) = best;
        rects[i] = union(rects[i], rects[j]);
        rects.remove(j);
    }
}

/// 上次提交给绘制钩子的隐藏矩形（去重，动画停住后不再重复通知 explorer）
static ICON_VISUAL: Mutex<Vec<(i32, i32, i32, i32)>> = Mutex::new(Vec::new());
/// 上次提交给绘制钩子的归属图标：(项索引, 所属围栏有效格子宽, 高, 标志位)
/// 标志位 `KEEP_FLAG_HIDDEN` = 非当前桌面页围栏的图标（钩子整项跳过并让点击穿透）
type KeepItem = (u32, i32, i32, u8);
/// 屏幕矩形 (x0, y0, x1, y1)：面板可视网格 / 隐藏区
type ScreenRect = (i32, i32, i32, i32);
static ICON_KEEP: Mutex<Vec<KeepItem>> = Mutex::new(Vec::new());

// 逐帧裁剪计算的复用缓冲（拖动 / 动画每帧都会调用，避免每次新建 Vec）
thread_local! {
    static HIDDEN_SCRATCH: std::cell::RefCell<Vec<(i32, i32, i32, i32)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    static VISUAL_SCRATCH: std::cell::RefCell<Vec<ScreenRect>> =
        const { std::cell::RefCell::new(Vec::new()) };
    static KEEP_SCRATCH: std::cell::RefCell<Vec<KeepItem>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// 计算并提交「图标应被面板盖住的区域」（逐帧，跟随卷帘 / 拖动 / 缩放后的实时几何）。
/// 贴顶围栏当前可见高度 vis_h：标题条占 [vis_h-TITLE_H, vis_h]，其下是尚未展开的部分，
/// 所以图标只允许画在 [0, vis_h-TITLE_H] 内 —— 面板往下走，图标一行一行被「放出来」，
/// 而不是等动画结束才整块冒出。
pub(crate) fn push_visual_clip() {
    let mut visual = VISUAL_SCRATCH.with(|c| std::mem::take(&mut *c.borrow_mut()));
    visual.clear();
    let mut keep = KEEP_SCRATCH.with(|c| std::mem::take(&mut *c.borrow_mut()));
    keep.clear();
    if let Ok(a) = app::app().try_borrow() {
        // 隐藏矩区统一由 App::with_icon_hidden_rects 计算（与点击命中 icon_hit_cached 共用同一份）。
        // 非当前页围栏不用几何隐藏矩形：它的归属图标改由 keep 的标志位整项隐藏，
        // 否则跨页围栏位置重叠时整块矩形会把当前页围栏的图标一并裁掉。
        for f in &a.cfg.fences {
            if !a.fence_page_hidden(f) {
                a.with_icon_hidden_rects(f, |r| visual.push(r));
            }
        }
        // 归属图标：允许画在面板之上的真实列表项（面板会盖住其余不归属任何围栏的图标）。
        // 溢出滚动时被滚出可见区的行（停放点）不列入 keep：它们停在围栏左上角面板可见区内，
        // 由面板 cover 规则整项跳过绘制与命中，绝不露到桌面上。
        let total: usize = a.cfg.fences.iter().map(|f| f.icons.len()).sum();
        if keep.capacity() < total {
            keep.reserve(total - keep.capacity());
        }
        for f in &a.cfg.fences {
            // Tab 组非激活成员：图标已停放到虚拟桌面之外，不列入 keep（避免参与面板裁切 / 重画）
            if a.fence_tab_hidden(f) {
                continue;
            }
            // 非当前页围栏：图标仍停在围栏真实格子（不搬动，切页无需搬图标），
            // 用隐藏标志让钩子整项不画、点击穿透
            if a.fence_page_hidden(f) {
                for n in &f.icons {
                    if let Some(idx) = a.icon_indices.get(n) {
                        keep.push((*idx as u32, 0, 0, corral_dock_protocol::KEEP_FLAG_HIDDEN));
                    }
                }
                continue;
            }
            let (cw, ch) = a.cell_for(f);
            let (cols, total_rows, vis_rows, max_scroll) = app::scroll_metrics(f, cw, ch);
            let scroll = app::clamp_scroll_row(f.scroll_row, total_rows, vis_rows);
            // 面板未完全展开（折叠 / 卷帘动画中途）：隐藏行图标留在 keep 里，由
            // icon_hidden_rects 的停放点隐藏矩区整块盖掉；完全展开时才排除出 keep，
            // 改由面板可见区 cover 隐藏（避免隐藏矩区误裁可见行）
            let park_hidden_by_rect = a.visible_h(f) < f.h;
            for (k, n) in f.icons.iter().enumerate() {
                let row = k as i32 / cols.max(1);
                if max_scroll > 0
                    && !park_hidden_by_rect
                    && (row < scroll || row >= scroll + vis_rows)
                {
                    continue;
                }
                if let Some(idx) = a.icon_indices.get(n) {
                    // 逐项带上该围栏的有效格子尺寸（含 spacing_scale）：
                    // 钩子用它把每颗归属图标的长标签裁在自己的格子里
                    keep.push((*idx as u32, cw, ch, 0));
                }
            }
        }
        // 正在拖放滑动补间的图标（尤其是刚拖出围栏、正滑向桌面格子的那颗）也要保留
        // 在面板之上，否则滑过围栏面板时会突然被盖住消失；按基础步进做标签裁剪。
        // 已归属目标围栏的图标已经在 keep 里带了自己的有效格子，不重复追加
        //（重复项排序去重会随机丢掉正确格子尺寸）。
        let (base_cw, base_ch) = (a.fence_cell_w.max(1), a.fence_cell_h.max(1));
        for idx in a.sliding_indices() {
            if !keep.iter().any(|k| k.0 == idx) {
                keep.push((idx, base_cw, base_ch, 0));
            }
        }
    } else {
        VISUAL_SCRATCH.with(|c| *c.borrow_mut() = visual);
        KEEP_SCRATCH.with(|c| *c.borrow_mut() = keep);
        return;
    }
    compact_rects(&mut visual, corral_dock_protocol::MAX_RECTS);
    // 大多数情况下图标本身已按项索引有序（按桌面列表顺序配置），有序就跳过多余排序
    if !keep.is_sorted_by_key(|x| x.0) {
        keep.sort_unstable_by_key(|x| x.0);
    }
    keep.dedup_by_key(|x| x.0);
    // 拖动时隐藏矩区每帧都在变：不 clone 一份新列表，直接交换进缓存后提交缓存里的那一份
    if let Ok(mut last) = ICON_VISUAL.lock()
        && *last != visual
    {
        std::mem::swap(&mut *last, &mut visual);
        crate::dock::set_hidden(&last[..]);
    }
    VISUAL_SCRATCH.with(|c| *c.borrow_mut() = visual);
    // 归属集合变化时只重画「归属状态真的变了」的那几个项（拖入/拖出只影响被拖的图标），
    // 不能把整块面板标脏——拖入时那会触发整面围栏在 Explorer 移动补间期间重绘闪烁。
    // 未变化时直接返回：不克隆旧集合、不重建脏矩形，静止时每次刷新几乎零开销。
    let (keep_changed, changed_items): (bool, Vec<KeepItem>) = match ICON_KEEP.lock() {
        Ok(mut last) => {
            if *last == keep {
                (false, Vec::new())
            } else {
                // 两边都已按项索引排序：线性归并求对称差，替代逐项线性查找的 O(n²)
                let mut c: Vec<KeepItem> = Vec::new();
                let (mut i, mut j) = (0usize, 0usize);
                while i < keep.len() || j < last.len() {
                    match (keep.get(i), last.get(j)) {
                        (Some(&k), Some(&l)) => {
                            if k.0 < l.0 {
                                c.push(k);
                                i += 1;
                            } else if k.0 > l.0 {
                                // 被移出 keep 的项没有新格子尺寸：按旧尺寸算它的重画脏区
                                c.push(l);
                                j += 1;
                            } else {
                                if k != l {
                                    c.push(k);
                                }
                                i += 1;
                                j += 1;
                            }
                        }
                        (Some(&k), None) => {
                            c.push(k);
                            i += 1;
                        }
                        (None, Some(&l)) => {
                            c.push(l);
                            j += 1;
                        }
                        (None, None) => break,
                    }
                }
                // 交换而不是克隆：last 拿到新归属集合，keep 拿回旧集合（容量归还 scratch 复用）
                std::mem::swap(&mut *last, &mut keep);
                crate::dock::set_keep(&last[..]);
                (true, c)
            }
        }
        Err(_) => (false, Vec::new()),
    };
    KEEP_SCRATCH.with(|c| *c.borrow_mut() = keep);
    if !keep_changed {
        return;
    }
    let changed_idx: Vec<u32> = changed_items.iter().map(|x| x.0).collect();
    let mut rects: Vec<RECT> = Vec::new();
    let mut all_found = false;
    if let Ok(a) = app::app().try_borrow() {
        // 回退高度取桌面图标格高（项矩形实际高度）与基础围栏格高的较大值
        let base_ch = a.cell_h.max(a.fence_cell_h).max(1);
        let vw = crate::app::appearance::icon_visual_w(a.cell_w.max(1));
        let dw = a.cell_w.max(1);
        let mut found: HashSet<u32> = HashSet::new();
        // 新归属集合（上面已交换进 ICON_KEEP）用于查有效格子高
        let cur_keep = ICON_KEEP.lock().ok();
        let cur_keep: &[KeepItem] = cur_keep.as_ref().map(|g| &g[..]).unwrap_or(&[]);
        // 旧位置与新位置都要标脏：拖入时图标从旧格滑到新格，只重画新格会让旧格
        // 残留下一条面板底色竖条 / 半截残影，直到下一次无关重绘才消失
        for (name, x, y) in a.icon_screen.iter().chain(a.last_icon_screen.iter()) {
            if let Some(&idx) = a.icon_indices.get(name)
                && changed_idx.binary_search(&(idx as u32)).is_ok()
                && found.insert(idx as u32) {
                    // 脏区高度按该项所属围栏的有效格子高（含 spacing_scale），不能只用基础步进；
                    // 优先取正尺寸（隐藏项切回可见时新尺寸为正；可见切隐藏时回退旧尺寸）
                    let ch = cur_keep
                        .iter()
                        .find(|k| k.0 == idx as u32 && k.2 > 0)
                        .or_else(|| changed_items.iter().find(|k| k.0 == idx as u32 && k.2 > 0))
                        .map(|k| k.2)
                        .unwrap_or(base_ch);
                    let (ix0, ix1) = crate::app::appearance::icon_item_x_range(*x, dw, vw);
                    rects.push(RECT {
                        left: ix0 - 8,
                        top: *y - 4,
                        right: ix1 + 8,
                        bottom: *y + ch + 4,
                    });
                }
        }
        all_found = found.len() == changed_idx.len();
    }
    if rects.is_empty() || !all_found {
        // 归属集合变了但定位不到变化图标（索引尚未刷新等）：整屏兜底重绘，
        // 否则 keep 只改了本地状态、既不写共享内存也不通知钩子，要等下一次无关重绘才碰巧生效
        let _ = crate::dock::request_redraw(crate::dock::Dirty::Full);
    } else {
        // 只重画归属状态变化的图标所在格子；同一次版本提交里 keep 与脏区一起生效
        let _ = crate::dock::request_redraw(crate::dock::Dirty::Rects(rects));
    }
}

/// 绘制钩子从「不可用（窗口自绘 / region 裁剪降级）」切换到「可用」时，
/// 把所有围栏的面板几何、裁剪、归属完整重新发布一次，让显示方式无感切换。
pub(crate) unsafe fn republish_panels() {
    if let Ok(mut last) = ICON_VISUAL.lock() {
        *last = vec![(i32::MIN, 0, 0, 0)];
    }
    if let Ok(mut last) = ICON_KEEP.lock() {
        last.clear();
    }
    if let Ok(mut prev) = PANEL_PREV.lock() {
        prev.clear();
    }
    {
        let a = app::app().borrow();
        if a.desk.is_some() {
            crate::platform::desk_host::with(|d| d.clear_icon_clip());
        }
    }
    let ids: Vec<u32> = { app::app().borrow().cfg.fences.iter().map(|f| f.id).collect() };
    unsafe {
        for id in &ids {
            refresh_by_id(*id);
        }
        update_icon_clipping();
    }
    crate::dock::flush();
}

/// 清除共享裁剪状态与面板缓存（启动清理崩溃残留 / 重连 / 退出共用）。
/// `sync_region = false`：region 清理交给后台线程排队，主线程不等 explorer；
/// `sync_region = true`：退出路径，作废排队任务并同步清 region，保证进程退出后不留残留。
unsafe fn clear_icon_clipping_inner(sync_region: bool) {
    if let Ok(mut last) = ICON_CLIP.lock() {
        last.clear();
    }
    if let Ok(mut last) = ICON_VISUAL.lock() {
        // 强制下一次 push_visual_clip 重新提交（退出后 explorer 里不留任何裁剪）
        *last = vec![(i32::MIN, 0, 0, 0)];
    }
    if let Ok(mut last) = ICON_KEEP.lock() {
        last.clear();
    }
    if let Ok(mut prev) = PANEL_PREV.lock() {
        prev.clear();
    }
    crate::dock::set_hidden(&[]);
    crate::dock::set_pins(&[]);
    crate::dock::set_keep(&[]);
    crate::dock::clear_panels();
    // 退出后 explorer 里不留任何裁剪 / 钉子 / 面板，并把图标按正常样子画回来
    let _ = crate::dock::request_redraw(crate::dock::Dirty::Full);
    let mut a = app::app().borrow_mut();
    a.cancel_free_avoidance();
    if a.desk.is_some() {
        crate::platform::desk_host::with(|d| {
            if sync_region {
                d.cancel_icon_clip();
            } else {
                d.clear_icon_clip();
            }
        });
    }
}

/// 清除裁剪状态：启动清理崩溃残留、重连时调用，避免桌面图标被永久挖掉。
/// region 清理是异步的（后台 region 线程），主线程不在启动关键路径上等 explorer。
pub(crate) unsafe fn clear_icon_clipping() {
    unsafe { clear_icon_clipping_inner(false) }
}

/// 退出路径：region 必须在本进程消失前清干净，同步完成并作废后台排队中的裁剪任务
pub(crate) unsafe fn clear_icon_clipping_sync() {
    unsafe { clear_icon_clipping_inner(true) }
}

/// 滚轮滚动后的主线程收尾：按钩子 / 窗口过程已改好的 `scroll_row` 重新规整该围栏图标位置
/// （真实图标移到滚动后的格子，被卷出可见区的行移到停放点）、刷新裁剪与面板并提交给 DLL。
/// 放在主线程消息里执行：钩子内绝不跨进程搬图标。
pub(crate) unsafe fn apply_fence_scroll(id: u32) {
    unsafe {
        let ok = match app::try_app() {
            Some(c) => match c.try_borrow_mut() {
                Ok(mut a) => {
                    a.stop_reflows();
                    a.resync_scrolled_fence(id)
                }
                Err(_) => false,
            },
            None => false,
        };
        if !ok {
            return;
        }
        update_icon_clipping();
        refresh_by_id(id);
        crate::dock::flush();
    }
}
