use super::*;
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
        *m = vec![u32::MAX];
    }
    if let Ok(mut m) = ICON_KEEP_CELL.lock() {
        *m = (0, 0);
    }
    // Explorer 重启 / 渲染缓存整体作废：残留的拖放落点高亮一并隐藏，等下一次拖动重新指向
    unsafe { hide_drop_highlight() };
}

/// 按每个贴顶围栏当前「逻辑状态」算出「该挖掉哪块桌面 ListView 绘制区域」，提交给 SysListView32。
///
/// 对标 Fences 的 DrawHooks / `rcIconClipped`：图标位置完全不动，卷起时把图标所在行整块裁掉，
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
    // 逐帧视觉裁剪交给 explorer 里的绘制钩子（对标 Fences DrawHooks / rcIconClipped）：
    // 面板当前盖到哪里、标题条在哪里，图标就只画到那之外露出的部分。
    // 必须放在最前面：下面的 region 逻辑只在「折叠/展开状态切换」时才变化，未变化会提前返回。
    push_visual_clip();
    let hidden: Vec<(i32, i32, i32, i32)> = {
        let a = app::app().borrow();
        let mut v = Vec::new();
        for f in &a.cfg.fences {
            // 非当前页围栏：整块裁剪（钩子不可用时的 region 降级路径也要把它的归属图标裁掉）
            if a.fence_page_hidden(f) {
                v.push(a.page_hidden_rect(f));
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
                v.push((f.x, cell_y0, f.w, bottom - cell_y0));
            }
        }
        v
    };
    // 动画每帧高度都变，这里只在集合真的变化时重建 GDI region，避免无谓开销
    {
        let mut last = match ICON_CLIP.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        if *last == hidden {
            return;
        }
        *last = hidden.clone();
    }
    // 绘制钩子可用时，视觉裁剪 + 点击穿透都由它在 explorer 进程内完成（见 push_visual_clip）；
    // 只有钩子不可用（注入失败）时才退回跨进程 region 裁剪的老路径——那条路重绘滞后两三百毫秒，
    // 正是「图标比面板慢半拍」的根源。
    if !crate::dock::active() {
        let a = app::app().borrow();
        if let Some(d) = a.desk.as_ref() {
            d.set_icon_clip(&hidden);
        }
    }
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
/// 上次提交给绘制钩子的归属图标索引
static ICON_KEEP: Mutex<Vec<u32>> = Mutex::new(Vec::new());
/// 上次提交给绘制钩子的围栏格子尺寸（用于把归属图标的长标签裁在格内）
static ICON_KEEP_CELL: Mutex<(i32, i32)> = Mutex::new((0, 0));

/// 图标裁剪输入快照：(隐藏矩区, 归属项索引, 格子宽, 格子高)
type ClipInput = (Vec<(i32, i32, i32, i32)>, Vec<u32>, i32, i32);

/// 计算并提交「图标应被面板盖住的区域」（逐帧，跟随卷帘 / 拖动 / 缩放后的实时几何）。
/// 贴顶围栏当前可见高度 vis_h：标题条占 [vis_h-TITLE_H, vis_h]，其下是尚未展开的部分，
/// 所以图标只允许画在 [0, vis_h-TITLE_H] 内 —— 面板往下走，图标一行一行被「放出来」，
/// 而不是等动画结束才整块冒出。
pub(crate) fn push_visual_clip() {
    let (visual, keep, cell_w, cell_h): ClipInput =
        match app::app().try_borrow() {
        Ok(a) => {
            // 隐藏矩区统一由 App::icon_hidden_rects 计算（与点击命中 icon_hit_cached 共用同一份）；
            // 非当前页围栏会贡献一块整块隐藏矩形，归属图标保留在 keep 里但整项落在隐藏区内被跳过
            let mut visual: Vec<(i32, i32, i32, i32)> = a
                .cfg
                .fences
                .iter()
                .flat_map(|f| a.icon_hidden_rects(f))
                .collect();
            compact_rects(&mut visual, corral_dock_protocol::MAX_RECTS);
            // 归属图标：允许画在面板之上的真实列表项（面板会盖住其余不归属任何围栏的图标）。
            // 溢出滚动时被滚出可见区的行（停放点）不列入 keep：它们停在围栏左上角面板可见区内，
            // 由面板 cover 规则整项跳过绘制与命中，绝不露到桌面上。
            let mut keep: Vec<u32> = Vec::new();
            for f in &a.cfg.fences {
                // Tab 组非激活成员：图标已停放到虚拟桌面之外，不列入 keep（避免参与面板裁切 / 重画）
                if a.fence_tab_hidden(f) {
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
                        keep.push(*idx as u32);
                    }
                }
            }
            // 正在拖放滑动补间的图标（尤其是刚拖出围栏、正滑向桌面格子的那颗）也要保留
            // 在面板之上，否则滑过围栏面板时会突然被盖住消失
            keep.extend(a.sliding_indices());
            keep.sort_unstable();
            keep.dedup();
            (
                visual,
                keep,
                // 传给 DLL 的 keep cell 用基础矩形步进（不放 spacing_scale）：它只用于把归属图标
                // 的长标签裁在格内，统一按基础步进保守裁剪即可；真实格子位置由 App 的
                // cell_for（含 spacing_scale）决定 pins / 图标摆放
                a.fence_cell_w.max(1),
                a.fence_cell_h.max(1),
            )
        }
        Err(_) => return,
    };
    let visual_changed = match ICON_VISUAL.lock() {
        Ok(mut last) => {
            if *last == visual {
                false
            } else {
                *last = visual.clone();
                true
            }
        }
        Err(_) => false,
    };
    if visual_changed {
        crate::dock::set_hidden(&visual);
    }
    // 归属集合变化时只重画「归属状态真的变了」的那几个项（拖入/拖出只影响被拖的图标），
    // 不能把整块面板标脏——拖入时那会触发整面围栏在 Explorer 移动补间期间重绘闪烁。
    // 未变化时直接返回：不克隆旧集合、不重建脏矩形，静止时每次刷新几乎零开销。
    let (keep_changed, changed_idx): (bool, Vec<u32>) = match ICON_KEEP.lock() {
        Ok(mut last) => {
            let old_eff: &[u32] = if last.len() == 1 && last[0] == u32::MAX {
                &[]
            } else {
                &last[..]
            };
            if old_eff == &keep[..] {
                (false, Vec::new())
            } else {
                let mut c: Vec<u32> = Vec::new();
                for &idx in &keep {
                    if old_eff.binary_search(&idx).is_err() {
                        c.push(idx);
                    }
                }
                for &idx in old_eff {
                    if keep.binary_search(&idx).is_err() {
                        c.push(idx);
                    }
                }
                c.sort_unstable();
                *last = keep.clone();
                (true, c)
            }
        }
        Err(_) => (false, Vec::new()),
    };
    if !keep_changed {
        let cell_changed = match ICON_KEEP_CELL.lock() {
            Ok(mut last) => {
                if *last == (cell_w, cell_h) {
                    false
                } else {
                    *last = (cell_w, cell_h);
                    true
                }
            }
            Err(_) => false,
        };
        if !cell_changed {
            return;
        }
        // 格子尺寸变了（DPI / 桌面重建 / 首帧）：整屏重画，让钩子按新格子裁剪归属图标标签
        crate::dock::set_keep(&keep, cell_w, cell_h);
        let _ = crate::dock::request_redraw(crate::dock::Dirty::Full);
        return;
    }
    if let Ok(mut last) = ICON_KEEP_CELL.lock() {
        *last = (cell_w, cell_h);
    }
    crate::dock::set_keep(&keep, cell_w, cell_h);
    let mut rects: Vec<RECT> = Vec::new();
    let mut all_found = false;
    if let Ok(a) = app::app().try_borrow() {
        let (cw, ch) = (a.fence_cell_w.max(1), a.fence_cell_h.max(1));
        let mut found = 0usize;
        for (name, x, y) in &a.icon_screen {
            if let Some(&idx) = a.icon_indices.get(name)
                && changed_idx.binary_search(&(idx as u32)).is_ok() {
                    found += 1;
                    rects.push(RECT {
                        left: *x - 8,
                        top: *y - 4,
                        right: *x + cw + 8,
                        bottom: *y + ch + 4,
                    });
                }
        }
        all_found = found == changed_idx.len();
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
/// 把所有围栏的面板帧、裁剪、归属完整重新发布一次，让显示方式无感切换。
pub(crate) unsafe fn republish_panels() {
    if let Ok(mut last) = ICON_VISUAL.lock() {
        *last = vec![(i32::MIN, 0, 0, 0)];
    }
    if let Ok(mut last) = ICON_KEEP.lock() {
        *last = vec![u32::MAX];
    }
    if let Ok(mut last) = ICON_KEEP_CELL.lock() {
        *last = (0, 0);
    }
    if let Ok(mut prev) = PANEL_PREV.lock() {
        prev.clear();
    }
    {
        let a = app::app().borrow();
        if let Some(d) = a.desk.as_ref() {
            d.clear_icon_clip();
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

/// 清除裁剪 region：退出、启动清理崩溃残留时调用，避免桌面图标被永久挖掉
pub(crate) unsafe fn clear_icon_clipping() {
    if let Ok(mut last) = ICON_CLIP.lock() {
        last.clear();
    }
    if let Ok(mut last) = ICON_VISUAL.lock() {
        // 强制下一次 push_visual_clip 重新提交（退出后 explorer 里不留任何裁剪）
        *last = vec![(i32::MIN, 0, 0, 0)];
    }
    if let Ok(mut last) = ICON_KEEP.lock() {
        *last = vec![u32::MAX];
    }
    if let Ok(mut last) = ICON_KEEP_CELL.lock() {
        *last = (0, 0);
    }
    if let Ok(mut prev) = PANEL_PREV.lock() {
        prev.clear();
    }
    crate::dock::set_hidden(&[]);
    crate::dock::set_pins(&[]);
    crate::dock::set_keep(&[], 0, 0);
    crate::dock::clear_panels();
    // 退出后 explorer 里不留任何裁剪 / 钉子 / 面板，并把图标按正常样子画回来
    let _ = crate::dock::request_redraw(crate::dock::Dirty::Full);
    let a = app::app().borrow();
    if let Some(d) = a.desk.as_ref() {
        d.clear_icon_clip();
    }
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
