//! Shell UI 线程上的子类化：DefView 自绘裁剪（NM_CUSTOMDRAW）与 ListView 命中穿透。

use crate::*;

/// Explorer 窗口 DC 整屏默认绘制帧（不走 ITEMPREPAINT）：这一帧的长文件名标签会溢出格子
pub(crate) static SPECIAL_WINDOW_DC_FRAME: AtomicBool = AtomicBool::new(false);
/// 标记「等当前绘制帧结束后补一次常规重绘」，把溢出格子的长标签收回成 2 行省略号
pub(crate) static LABEL_FIX_PENDING: AtomicBool = AtomicBool::new(false);
/// 上次安排标签补救重绘的时刻：防止异常情况下连续窗口 DC 帧把重绘打成死循环
pub(crate) static LABEL_FIX_AT: AtomicU64 = AtomicU64::new(0);
pub(crate) const LABEL_FIX_TIMER_ID: usize = 0x4C46;
pub(crate) const LABEL_FIX_MS: u32 = 40;

/// 当前绘制帧结束后，由 dock 消息窗口的定时器补一次整面刷新（不在绘制回调里重入 UpdateWindow）
pub(crate) unsafe fn schedule_label_fix() {
    unsafe {
        let now = GetTickCount64();
        let last = LABEL_FIX_AT.load(Ordering::Relaxed);
        if now.saturating_sub(last) < 400 {
            return;
        }
        LABEL_FIX_AT.store(now, Ordering::Relaxed);
        LABEL_FIX_PENDING.store(true, Ordering::Release);
        let dock = DOCK_WND.load(Ordering::Acquire);
        if dock != 0 {
            let _ = SetTimer(Some(HWND(dock as *mut c_void)), LABEL_FIX_TIMER_ID, LABEL_FIX_MS, None);
        }
    }
}

/// 子类化 SHELLDLL_DefView：先让 Explorer 自己处理 NM_CUSTOMDRAW，再在同一个绘制 DC 上追加面板与裁剪。
pub(crate) unsafe extern "system" fn defview_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    unsafe {
        let ret = DefSubclassProc(hwnd, msg, wparam, lparam);
        if msg != WM_NOTIFY {
            return ret;
        }
        // 桌面列表是虚拟列表：图标 / 状态都是 ListView 通过 LVN_GETDISPINFO 向这里要的。
        // Shell 已经在 DefSubclassProc 里填完数据，趁返回 ListView 之前把快捷方式箭头的
        // overlay 位清掉（见 arrows.rs）；不触发休眠/激活判断，未启用或心跳过期直接放行
        {
            let hdr = &*(lparam.0 as *const windows::Win32::UI::Controls::NMHDR);
            if hdr.code == LVN_GETDISPINFOW_CODE {
                let lv_raw = LV.load(Ordering::Acquire);
                if lv_raw != 0 && hdr.hwndFrom.0 as isize == lv_raw {
                    filter_dispinfo(lparam);
                }
                return ret;
            }
        }
        if !shared_fresh() {
            go_dormant();
            return ret;
        }
        WAS_ACTIVE.store(true, Ordering::Release);
        let lv_raw = LV.load(Ordering::Acquire);
        if lv_raw == 0 {
            return ret;
        }
        let cd = &mut *(lparam.0 as *mut NMLVCUSTOMDRAW);
        if cd.nmcd.hdr.hwndFrom.0 as isize != lv_raw || cd.nmcd.hdr.code != NM_CUSTOMDRAW {
            return ret;
        }
        let lv = HWND(lv_raw as *mut c_void);
        let stage = cd.nmcd.dwDrawStage.0;
        if stage == CDDS_PREPAINT.0 {
            // Explorer 在 WM_SETREDRAW 恢复后的焦点切换里会直接向桌面列表的窗口 DC 做整屏
            // 刷新（不经过子类化、每次都不发 ITEMPREPAINT）。这种帧若照常返回
            // NOTIFYITEMDRAW，ListView 一颗图标都不画 —— 围栏里的快捷方式整片消失。
            // 改为让 Explorer 走默认绘制（图标照常画），只在 POSTPAINT 把面板盖回
            // 「归属图标以外的可见区」。
            let special =
                std::ptr::eq(windows::Win32::Graphics::Gdi::WindowFromDC(cd.nmcd.hdc).0, lv.0);
            SPECIAL_WINDOW_DC_FRAME.store(special, Ordering::Release);
            if special {
                let snap = load_snap(lv);
                if let Ok(mut ft) = FRAME_TARGETS.lock() {
                    ft.clear();
                }
                if let Ok(mut g) = SNAP.lock() {
                    *g = Some(snap);
                }
                CLIP_ACTIVE.store(false, Ordering::Relaxed);
                return LRESULT(ret.0 | CDRF_NOTIFYPOSTPAINT as isize);
            }
            // 一帧开始：抓一份一致的隐藏矩形 / 钉子 / 面板快照，整帧绘制都按它来；
            // 先在同一 DC 上画面板，再把「可见区」设成整帧的全局裁剪区：
            // 之后 Explorer 画的图标、标签文字、光晕等一律只在面板没盖住的地方出现
            let snap = load_snap(lv);
            let hdc = cd.nmcd.hdc;
            draw_panels(lv, hdc, &snap);
            if snap.pin_count == 0 && snap.panel_count > 0 && GHOST_ANY.load(Ordering::Relaxed) {
                let expired = GetTickCount64().saturating_sub(GHOST_TICK.load(Ordering::Relaxed)) > GHOST_GRACE_MS;
                if let Ok(mut gs) = GHOSTS.lock() {
                    if expired {
                        gs.clear();
                        GHOST_ANY.store(false, Ordering::Relaxed);
                    } else {
                        for g in gs.iter() {
                            if !snap.fully_hidden(&g.rect) {
                                draw_ghost_rect(hdc, g);
                            }
                        }
                    }
                }
            }
            if let Ok(mut ft) = FRAME_TARGETS.lock() {
                ft.clear();
            }
            if let Ok(mut g) = SNAP.lock() {
                *g = Some(snap);
            }
            CLIP_ACTIVE.store(false, Ordering::Relaxed);
            // 需要逐项回调（钉子平移 / 整项跳过）和整帧结束回调（盖掉漏画的图标、恢复 DC）
            return LRESULT(ret.0 | CDRF_NOTIFYITEMDRAW as isize | CDRF_NOTIFYPOSTPAINT as isize);
        }
        if stage == CDDS_POSTPAINT.0 {
            let hdc = cd.nmcd.hdc;
            // Explorer 直接用窗口 DC 做整屏默认绘制（WM_SETREDRAW 恢复后的焦点切换 / 拖放收尾）：
            // 这一帧不走 ITEMPREPAINT，ListView 会把长文件名按全文换成 5 行以上、越出格子盖住下一行图标。
            // 这里检测到有归属图标溢出格子时，等这帧结束补一次常规重绘（常规帧由 Explorer 自己把
            // 标签收成 2 行省略号）——否则长名字会一直压在邻居图标上，直到下次无关刷新。
            let special_frame = SPECIAL_WINDOW_DC_FRAME.swap(false, Ordering::AcqRel);
            if CLIP_ACTIVE.swap(false, Ordering::Relaxed) {
                let s = SAVED_DC.load(Ordering::Relaxed);
                if s != 0 {
                    let _ = RestoreDC(hdc, s);
                }
            }
            // Explorer 画标签 / 文字时会另建或重置 DC 裁剪，图标标签可能越过裁剪线画进
            // 标题栏或面板下面。整帧结束前把「应被面板盖住」的区域再用同一帧的面板
            // 像素盖一遍，保证任何情况下图标都不会漏到预定的可见区之外。
            let Some(snap) = snap_shared() else { return ret };
            if snap.panel_count > 0 && snap.cover_count > 0 {
                let mut wo = POINT::default();
                let _ = windows::Win32::Graphics::Gdi::GetWindowOrgEx(hdc, &mut wo);
                // 面板只遮盖它真正画出来的可见区域（cover）。折叠态面板只有一条标题栏，
                // 围栏主体区域是开放桌面，绝不能把 hidden 全矩形再刷一遍壁纸（那会把
                // 其它桌面快捷方式整块抹掉）。
                let cov = cover_region(&snap, wo);
                if !cov.0.is_null() {
                    // 面板还要盖住不归属任何围栏的桌面图标（拖到图标网格上时不能透出来），
                    // 但归属图标本身必须留在面板之上：把所有归属图标的目标矩形合成一个
                    // region 后一次性从覆盖区里扣掉，避免每颗图标各分配 / 销毁一个 GDI region
                    let keep_rgn = CreateRectRgn(0, 0, 0, 0);
                    let tmp_rgn = CreateRectRgn(0, 0, 0, 0);
                    if !keep_rgn.0.is_null() {
                        for ki in 0..snap.keep_count {
                            if snap.keep_hidden_at(ki) {
                                // 非当前页围栏的归属图标不可见，不能从面板覆盖区里给它们挖洞
                                continue;
                            }
                            let idx = snap.keep[ki] as usize;
                            let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
                            let ok = SendMessageW(
                                lv,
                                LVM_GETITEMRECT,
                                Some(WPARAM(idx)),
                                Some(LPARAM(&mut rc as *mut RECT as isize)),
                            )
                            .0 != 0;
                            if !ok || rc.right <= rc.left || rc.bottom <= rc.top {
                                continue;
                            }
                            let (mut dx, mut dy) = (0i32, 0i32);
                            if let Some((tx, ty)) = snap.pin_target(idx) {
                                let mut pt = POINT::default();
                                let got = SendMessageW(
                                    lv,
                                    LVM_GETITEMPOSITION,
                                    Some(WPARAM(idx)),
                                    Some(LPARAM(&mut pt as *mut POINT as isize)),
                                )
                                .0 != 0;
                                if got {
                                    dx = tx - pt.x;
                                    dy = ty - pt.y;
                                }
                            }
                            let t = shift_rect(rc, dx, dy);
                            add_rect_rgn_reuse(
                                keep_rgn,
                                tmp_rgn,
                                RECT {
                                    left: t.left - wo.x,
                                    top: t.top - wo.y,
                                    right: t.right - wo.x,
                                    bottom: t.bottom - wo.y,
                                },
                            );
                        }
                        let _ = CombineRgn(Some(cov), Some(cov), Some(keep_rgn), RGN_DIFF);
                    }
                    if !keep_rgn.0.is_null() {
                        let _ = DeleteObject(HGDIOBJ(keep_rgn.0));
                    }
                    if !tmp_rgn.0.is_null() {
                        let _ = DeleteObject(HGDIOBJ(tmp_rgn.0));
                    }
                    let sd = SaveDC(hdc);
                    let _ = SelectClipRgn(hdc, Some(cov));
                    draw_panels(lv, hdc, &snap);
                    if sd != 0 {
                        let _ = RestoreDC(hdc, sd);
                    }
                    let _ = DeleteObject(HGDIOBJ(cov.0));
                }
            }
            if snap.pin_count > 0 {
                // 取走而非 clone（拖动每帧 POSTPAINT 都走这里），结束时清空把容量还回去复用
                let mut targets = match FRAME_TARGETS.lock() {
                    Ok(mut g) => std::mem::take(&mut *g),
                    Err(_) => Vec::new(),
                };
                if !targets.is_empty() {
                    let mut fresh: Vec<Ghost> = Vec::with_capacity(targets.len());
                    let mut captured_specs: Vec<usize> = Vec::with_capacity(targets.len());
                    for &(spec, rc) in &targets {
                        if captured_specs.contains(&spec) {
                            continue;
                        }
                        captured_specs.push(spec);
                        let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
                        if w <= 0 || h <= 0 {
                            continue;
                        }
                        let mut px = Vec::with_capacity((w * h) as usize);
                        if capture_hdc_rect(hdc, rc, &mut px) && has_icon_content(&px) {
                            fresh.push(Ghost { spec, rect: rc, w, h, px: Arc::new(px) });
                        }
                    }
                    if let Ok(mut gs) = GHOSTS.lock() {
                        let old_all_hidden = !gs.is_empty() && gs.iter().all(|g| snap.fully_hidden(&g.rect));
                        // 按项合并：本帧没重画到但仍被钉住的项保留上一帧像素，撤 pins 时才不会漏项闪一下；
                        // 已经不再钉住的项（如避让结束撤销）立刻从 GHOSTS 移除，不残留旧像素。
                        gs.retain(|g| !captured_specs.contains(&g.spec) && snap.pin_target(g.spec).is_some());
                        gs.extend(fresh.into_iter());
                        if !gs.is_empty() {
                            GHOST_TICK.store(GetTickCount64(), Ordering::Relaxed);
                            GHOST_ANY.store(true, Ordering::Relaxed);
                        } else if old_all_hidden {
                            GHOST_ANY.store(false, Ordering::Relaxed);
                        }
                    }
                }
                targets.clear();
                if let Ok(mut g) = FRAME_TARGETS.lock() {
                    *g = targets;
                }
            }
            if special_frame {
                // 不管有没有长名字都补一次常规重绘：窗口 DC 帧的标签排版不可控（长文件名会铺成
                // 5 行以上），而常规帧由 Explorer 自己把标签收进 2 行 + 省略号。该帧只在
                // Explorer 自己整面刷新时出现，补一次重绘开销可接受。
                schedule_label_fix();
            }
            return ret;
        }
        if stage == CDDS_ITEMPREPAINT.0 {
            // Explorer 自己决定跳过这一项（例如完全不在无效区里）
            if ret.0 as u32 & CDRF_SKIPDEFAULT != 0 {
                return ret;
            }
            let Some(snap) = snap_shared() else { return ret };
            let item = cd.nmcd.rc;
            if item.right <= item.left || item.bottom <= item.top {
                return ret;
            }
            let spec = cd.nmcd.dwItemSpec;
            // 非当前桌面页围栏的归属图标：整项不画（靠逐项标志位隐藏，不再依赖几何隐藏矩形，
            // 这样跨页围栏位置重叠时不会把当前页围栏的图标一并裁掉）
            if snap.is_keep_hidden(spec) {
                return LRESULT(ret.0 | CDRF_SKIPDEFAULT as isize);
            }
            // 这一项马上会被重画（无论是否钉住）：先撤掉它的旧定格像素，避免拖拽期间
            // 某一帧该图标被裁掉（完全藏进折叠条 / 面板下）后，旧像素还被 WM_PAINT 补回屏幕上。
            // 若钉住且可见，下面的 FRAME_TARGETS 会在 POSTPAINT 用这一帧的新像素重新登记。
            if GHOST_ANY.load(Ordering::Relaxed)
                && let Ok(mut gs) = GHOSTS.lock() {
                    gs.retain(|g| g.spec != spec);
                    if gs.is_empty() {
                        GHOST_ANY.store(false, Ordering::Relaxed);
                    }
                }
            // 拖动 / 缩放围栏期间：把这一项画在「钉住的目标位置」上（关闭图标移动补间）
            let (mut dx, mut dy) = (0i32, 0i32);
            let mut pinned = false;
            if let Some((tx, ty)) = snap.pin_target(spec) {
                pinned = true;
                let mut pt = POINT::default();
                let r = SendMessageW(
                    lv,
                    LVM_GETITEMPOSITION,
                    Some(WPARAM(spec)),
                    Some(LPARAM(&mut pt as *mut POINT as isize)),
                )
                .0;
                if r != 0 {
                    dx = tx - pt.x;
                    dy = ty - pt.y;
                }
            }
            // 只给「真正被钉子平移、且目标位置未被面板遮掉」的项截取定格像素：
            // 目标区与面板相交的非归属项会被面板盖住一部分，截下来的混合像素贴在桌面最上层
            // 就会变成一块没有标签的色块（蓝方块残影的来源）。
            let target_rect = shift_rect(item, dx, dy);
            if pinned
                && (dx != 0 || dy != 0)
                && !snap.fully_hidden(&target_rect)
                && (snap.is_kept(spec) || !snap.intersects_cover(&target_rect))
                && let Ok(mut ft) = FRAME_TARGETS.lock()
            {
                ft.push((spec, target_rect));
            }
            if snap.is_kept(spec) && snap.fully_hidden(&shift_rect(item, dx, dy)) {
                // 归属图标整块落在围栏的隐藏区里（折叠态 / 卷帘未盖到的部分）：整项跳过。
                // 非归属的普通桌面图标不受隐藏区约束 —— 折叠态围栏只有一条标题栏，
                // 主体区域是开放桌面，其它快捷方式必须照常显示。
                return LRESULT(ret.0 | CDRF_SKIPDEFAULT as isize);
            }
            let rect = shift_rect(item, dx, dy);
            if !snap.is_kept(spec) && snap.fully_covered(&rect) {
                // 不属于任何围栏的桌面图标整块落在面板下面：不画（面板是容器，盖住身后的桌面图标）
                return LRESULT(ret.0 | CDRF_SKIPDEFAULT as isize);
            }
            if !snap.is_kept(spec) && snap.intersects_cover(&rect) {
                // 非归属图标只有一部分压在面板上：绝不能整项照画 —— Explorer 会把标签文字重置裁剪后
                // 画到面板上，又被 POSTPAINT 的「归属图标保留洞」挡在覆盖之外，结果面板里透出半截
                // 别的图标文字。这里把面板区域从 DC 裁剪里扣掉，只画露在面板外面的部分。
                let hdc = cd.nmcd.hdc;
                let saved = SaveDC(hdc);
                if saved != 0 {
                    let mut wo = POINT::default();
                    let _ = windows::Win32::Graphics::Gdi::GetWindowOrgEx(hdc, &mut wo);
                    let cov = cover_region(&snap, wo);
                    if !cov.0.is_null() {
                        let _ = windows::Win32::Graphics::Gdi::ExtSelectClipRgn(hdc, Some(cov), RGN_DIFF);
                        let _ = DeleteObject(HGDIOBJ(cov.0));
                        SAVED_DC.store(saved, Ordering::Relaxed);
                        CLIP_ACTIVE.store(true, Ordering::Relaxed);
                        return LRESULT(ret.0 | CDRF_NOTIFYPOSTPAINT as isize);
                    }
                    let _ = RestoreDC(hdc, saved);
                }
            }
            // 归属图标只有一部分落在隐藏区（卷帘展开 / 收起中途跨过裁剪线的行、以及拖拽中被
            // 钉住平移的图标）：整项照画会把标签画到标题条外、图标叠在面板上，整项跳过又会让
            // 还该露出的半截突然消失。按 hidden 把 DC 裁剪扣掉，只画标题条上方的可见部分。
            let partial_hidden = snap.is_kept(spec) && snap.intersects_hidden(&rect);
            let pinned_shift = dx != 0 || dy != 0;
            // 归属图标的长文件名标签：Explorer 按全文换很多行（5 行以上），超出 91px 格子高度
            // 直接盖住下一行图标（标签矩形随文字变高，LVM_GETITEMRECT 的整项矩形也跟着超出）。
            // 把该项绘制裁剪到自己的格子里，标签只保留能完整放下的行数（逐项裁剪
            // rcIconClipped），避免长名字压住邻居。
            let mut cell_clip: Option<RECT> = None;
            if let Some((cw, ch)) = snap.keep_cell(spec)
                && cw > 0
                && ch > 0
            {
                let cell_bottom = item.top + ch;
                if item.bottom > cell_bottom {
                    let line_h = icon_title_line_h().max(1);
                    let label_top = item_label_top(lv, spec)
                        .filter(|&t| t > item.top && t < cell_bottom)
                        .unwrap_or(cell_bottom - 2 * line_h);
                    let lines = ((cell_bottom - label_top) / line_h).max(0);
                    let bottom = (label_top + lines * line_h).min(cell_bottom).max(item.top);
                    // 水平以项矩形中心（= 图标本体水平中心）对称裁到格子宽度：
                    // item.left 是 Explorer 项矩形左边，不等于围栏格子左边，直接用
                    // item.left + cell_w 会随 spacing_scale 左右偏移
                    let cx = (item.left + item.right) / 2;
                    cell_clip = Some(RECT {
                        left: cx - cw / 2,
                        top: item.top,
                        right: cx + cw - cw / 2,
                        bottom,
                    });
                }
            }
            if !partial_hidden && !pinned_shift && cell_clip.is_none() {
                // 不需要裁剪也不需要平移：完全不干预 Explorer 的绘制
                return ret;
            }
            let hdc = cd.nmcd.hdc;
            let saved = SaveDC(hdc);
            if saved == 0 {
                return ret;
            }
            if pinned_shift {
                // 平移 DC 原点：图标和文字整体画到目标位置。Explorer 内部的补间仍在进行，
                // 但每一帧都按「目标 - 当前实际位置」重新算偏移，所以看起来纹丝不动地跟着面板。
                let mut vo = POINT::default();
                let _ = GetViewportOrgEx(hdc, &mut vo);
                let _ = SetViewportOrgEx(hdc, vo.x + dx, vo.y + dy, None);
            }
            // 设备坐标偏移 = 视口原点 - 窗口原点（钉子平移后视口原点已包含 dx/dy）
            let mut vo_now = POINT::default();
            let mut wo_now = POINT::default();
            let _ = GetViewportOrgEx(hdc, &mut vo_now);
            let _ = windows::Win32::Graphics::Gdi::GetWindowOrgEx(hdc, &mut wo_now);
            let dev_x = vo_now.x - wo_now.x;
            let dev_y = vo_now.y - wo_now.y;
            if partial_hidden {
                let hr = hidden_region(&snap, POINT { x: -dev_x, y: -dev_y });
                if !hr.0.is_null() {
                    let _ = windows::Win32::Graphics::Gdi::ExtSelectClipRgn(hdc, Some(hr), RGN_DIFF);
                    let _ = DeleteObject(HGDIOBJ(hr.0));
                }
            }
            if let Some(cell) = cell_clip {
                let rgn = CreateRectRgn(
                    cell.left + dev_x,
                    cell.top + dev_y,
                    cell.right + dev_x,
                    cell.bottom + dev_y,
                );
                if !rgn.0.is_null() {
                    let _ = windows::Win32::Graphics::Gdi::ExtSelectClipRgn(
                        hdc,
                        Some(rgn),
                        windows::Win32::Graphics::Gdi::RGN_AND,
                    );
                    let _ = DeleteObject(HGDIOBJ(rgn.0));
                }
            }
            SAVED_DC.store(saved, Ordering::Relaxed);
            CLIP_ACTIVE.store(true, Ordering::Relaxed);
            return LRESULT(ret.0 | CDRF_NOTIFYPOSTPAINT as isize);
        }
        if stage == CDDS_ITEMPOSTPAINT.0 {
            // 这一项画完：恢复 DC 原点，避免影响下一项和选择框等后续绘制
            if CLIP_ACTIVE.swap(false, Ordering::Relaxed) {
                let _ = RestoreDC(cd.nmcd.hdc, SAVED_DC.load(Ordering::Relaxed));
            }
            return ret;
        }
        ret
    }
}

/// 借 WH_GETMESSAGE 钩子把子类化搬到 shell 的 UI 线程上执行（窗口只能由创建它的线程子类化）
pub(crate) unsafe extern "system" fn install_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        if code >= 0 {
            try_subclass();
        }
        CallNextHookEx(None, code, wparam, lparam)
    }
}

/// 屏幕坐标点是否落在面板实际可见区域里（图标在那里被面板盖住，点击不该打到背后的图标）。
/// 不能用 hidden 矩形：折叠态围栏的 hidden 是整块围栏矩形（用来隐藏归属图标），
/// 但面板只占标题栏一条，主体区域是开放桌面，其它快捷方式仍要能点。
///
/// 归属图标（keep）是画在面板之上的：即使它的格子压在面板矩形里，也必须让列表视图
/// 正常命中它——否则围栏里的图标无法被选中、拖出（跨栏/拖到桌面）或双击打开。
pub(crate) unsafe fn point_hidden(x: i32, y: i32) -> bool {
    unsafe {
        if !shared_fresh() {
            return false;
        }
        let lv_raw = LV.load(Ordering::Acquire);
        if lv_raw == 0 {
            return false;
        }
        let lv = HWND(lv_raw as *mut c_void);
        // 复用按版本缓存的快照：命中测试（悬停提示 / 拖放落点）按鼠标事件频繁调用，
        // 不再每次都整块拷贝 SharedState + 重建 Snapshot
        let snap = load_snap(lv);
        if snap.version == 0 {
            return false;
        }
        let mut cpt = POINT { x, y };
        if !ScreenToClient(lv, &mut cpt).as_bool() {
            return false;
        }
        // 只有落在某块面板实际可见区域里才可能被遮挡（折叠态面板只有标题条）；
        // 非当前页围栏没有面板，但其归属图标带隐藏标志仍要整项让点击穿透
        let mut in_panel = false;
        for c in &snap.cover[..snap.cover_count] {
            if cpt.x >= c[0] && cpt.x < c[0] + c[2] && cpt.y >= c[1] && cpt.y < c[1] + c[3] {
                in_panel = true;
                break;
            }
        }
        if !in_panel && !snap.has_hidden_keep {
            return false;
        }
        if snap.keep_count == 0 {
            return in_panel;
        }
        // 面板矩形内的归属图标仍然可点：按它的真实（或钉住后的）项矩形把点排除出隐藏区；
        // 带隐藏标志（非当前页）的项反过来让点击穿透，但当前可见的归属图标优先
        let mut hidden_item_hit = false;
        for ki in 0..snap.keep_count {
            let idx = snap.keep[ki] as usize;
            let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            let ok = SendMessageW(
                lv,
                LVM_GETITEMRECT,
                Some(WPARAM(idx)),
                Some(LPARAM(&mut rc as *mut RECT as isize)),
            )
            .0 != 0;
            if !ok || rc.right <= rc.left || rc.bottom <= rc.top {
                continue;
            }
            let (mut dx, mut dy) = (0i32, 0i32);
            if let Some((tx, ty)) = snap.pin_target(idx) {
                let mut pt = POINT::default();
                let got = SendMessageW(
                    lv,
                    LVM_GETITEMPOSITION,
                    Some(WPARAM(idx)),
                    Some(LPARAM(&mut pt as *mut POINT as isize)),
                )
                .0 != 0;
                if got {
                    dx = tx - pt.x;
                    dy = ty - pt.y;
                }
            }
            let r = shift_rect(rc, dx, dy);
            let inside = cpt.x >= r.left && cpt.x < r.right && cpt.y >= r.top && cpt.y < r.bottom;
            if snap.keep_hidden_at(ki) {
                if inside {
                    hidden_item_hit = true;
                }
                continue;
            }
            if snap.fully_hidden(&r) {
                continue;
            }
            if inside {
                return false;
            }
        }
        hidden_item_hit || in_panel
    }
}

/// 子类化桌面 SysListView32（HitTestedItem）：
/// - `WM_NCHITTEST`：落在隐藏区域的点击对列表视图「透明」，让给下面的桌面/围栏；
/// - `LVM_HITTEST`：Explorer 自己做命中测试（悬停提示、OLE 拖放落点等）时，
///   隐藏区域内的图标一律视为「没点到」，避免把文件拖到看不见的图标上。
pub(crate) unsafe extern "system" fn listview_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    unsafe {
        let ret = DefSubclassProc(hwnd, msg, wparam, lparam);
        if msg == 0x000B {
            // WM_SETREDRAW：跟踪 Explorer 对桌面列表的重绘开关，避免在它关闭重绘的
            // 原子更新中间态里强制重入 WM_PAINT（拖入新图标时整面闪烁的根源）
            if wparam.0 == 0 {
                REDRAW_OFF.store(true, Ordering::Release);
            } else {
                REDRAW_OFF.store(false, Ordering::Release);
                REDRAW_ON_TICK.store(GetTickCount64(), Ordering::Release);
            }
        }
        let interested = msg == 0x000F || msg == WM_NCHITTEST || msg == LVM_HITTEST;
        if !interested {
            return ret;
        }
        if !shared_fresh() {
            go_dormant();
            return ret;
        }
        WAS_ACTIVE.store(true, Ordering::Release);
        if msg == 0x000F {
            // Explorer 松手后的移动补间帧不经过 NM_CUSTOMDRAW（拿不到 PREPAINT），
            // 只走 ListView 自己的 WM_PAINT 把目标区擦空：这里在它画完后把最后一帧
            // 钉住绘制的图标像素补回窗口 DC，直到 Explorer 恢复该项的正常绘制。
            // 硬性前提：pins 已全部撤掉且 GHOST 未过期。pins 还活跃时往窗口 DC 直接叠旧像素，
            // 会盖住本帧刚画的图标并造成重影/闪烁（曾表现为桌面随机蓝方块与快捷方式偶发闪烁）。
            let snap = load_snap(hwnd);
            let fresh_ghost = GHOST_ANY.load(Ordering::Relaxed)
                && GetTickCount64().saturating_sub(GHOST_TICK.load(Ordering::Relaxed)) <= GHOST_GRACE_MS;
            if snap.pin_count == 0 && fresh_ghost && !REDRAW_OFF.load(Ordering::Relaxed) {
                let visible: Vec<Ghost> = GHOSTS
                    .lock()
                    .map(|gs| gs.iter().filter(|g| !snap.fully_hidden(&g.rect)).cloned().collect())
                    .unwrap_or_default();
                if !visible.is_empty() {
                    let hdc = GetDC(Some(hwnd));
                    if !hdc.0.is_null() {
                        for g in visible.iter() {
                            draw_ghost_rect(hdc, g);
                        }
                        let _ = ReleaseDC(Some(hwnd), hdc);
                    }
                }
            }
            ghost_overlay_sync(hwnd);
        }
        if msg == WM_NCHITTEST {
            let x = (lparam.0 as u16 as i16) as i32;
            let y = ((lparam.0 >> 16) as u16 as i16) as i32;
            if point_hidden(x, y) {
                let p = shared_ptr();
                if !p.is_null() {
                    std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).last_passthrough_tick), GetTickCount64());
                }
                return LRESULT(-1); // HTTRANSPARENT
            }
        } else if msg == LVM_HITTEST && lparam.0 != 0 && ret.0 >= 0 {
            let info = &mut *(lparam.0 as *mut LvHitTestInfo);
            let mut pt = info.pt;
            let _ = ClientToScreen(hwnd, &mut pt);
            if point_hidden(pt.x, pt.y) {
                info.iItem = -1;
                return LRESULT(-1);
            }
        }
        ret
    }
}

/// LvHitTestInfo（Win64 布局），只用于改写命中结果
#[allow(non_snake_case)]
#[repr(C)]
pub(crate) struct LvHitTestInfo {
    pub(crate) pt: POINT,
    pub(crate) flags: u32,
    pub(crate) iItem: i32,
    pub(crate) iSubItem: i32,
    pub(crate) iGroup: i32,
}

pub(crate) const LVM_HITTEST: u32 = 0x1012;

pub(crate) unsafe fn try_subclass() {
    unsafe {
        if INSTALLED.load(Ordering::Acquire) {
            return;
        }
        let Some((dv, lv)) = find_listview() else { return };
        LV.store(lv.0 as isize, Ordering::Release);
        if let Ok(mut g) = SNAP_CACHE.lock() {
            *g = None;
        }
        let ok_dv = SetWindowSubclass(dv, Some(defview_subclass), 1, 0).as_bool();
        let ok_lv = SetWindowSubclass(lv, Some(listview_subclass), 2, 0).as_bool();
        INSTALLED.store(ok_dv && ok_lv, Ordering::Release);
    }
}

/// 在任意线程上调用：装一个临时钩子并唤醒 shell UI 线程的消息队列，让它执行 try_subclass
pub(crate) unsafe fn install_on_ui_thread() {
    unsafe {
        if INSTALLED.load(Ordering::Acquire) {
            // 已安装但窗口被重建（DefView 换代）时重新挂
            let lv = LV.load(Ordering::Acquire);
            if lv != 0 && IsWindow(Some(HWND(lv as *mut c_void))).as_bool() {
                return;
            }
            INSTALLED.store(false, Ordering::Release);
            LV.store(0, Ordering::Release);
        }
        let Some((_dv, lv)) = find_listview() else { return };
        let tid = GetWindowThreadProcessId(lv, None);
        let hinst = HINST.load(Ordering::Acquire) as *mut c_void;
        let Ok(hook) = SetWindowsHookExW(WH_GETMESSAGE, Some(install_hook), Some(HINSTANCE(hinst)), tid) else {
            return;
        };
        let _ = PostMessageW(Some(lv), WM_NULL, WPARAM(0), LPARAM(0));
        for _ in 0..100 {
            if INSTALLED.load(Ordering::Acquire) {
                break;
            }
            Sleep(10);
        }
        let _ = UnhookWindowsHookEx(hook);
    }
}