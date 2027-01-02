use super::*;

/// 挂载态自愈：Win+D / 切虚拟桌面 / Explorer 重建后，确保每个围栏窗口仍紧贴在 DefView 下方（壁纸 WorkerW 之上）
pub(crate) unsafe fn ensure_mounted_zorder() {
    let (handles, defview) = {
        let a = app::app().borrow();
        match a.desk.as_ref() {
            Some(d) => (a.hwnds.values().copied().collect::<Vec<_>>(), hwnd_from(d.defview)),
            None => return,
        }
    };
    let ours: Vec<isize> = handles.clone();
    for h in handles {
        let hwnd = hwnd_from(h);
        let alive = unsafe { IsWindow(Some(hwnd)).as_bool() };
        // 速隐期间隐藏的围栏不参与 Z 序自愈（避免把隐藏窗口重新排到 DefView 下方）
        if !alive || !unsafe { IsWindowVisible(hwnd).as_bool() } {
            continue;
        }
        let prev = unsafe { GetWindow(hwnd, GW_HWNDPREV) }.ok();
        let ok = match prev {
            Some(p) => p == defview || ours.contains(&(p.0 as isize)),
            None => false,
        };
        if !ok {
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    Some(defview),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                );
            }
        }
    }
}

pub(crate) unsafe fn create_fence_window(f: &FenceConfig) -> Result<HWND> {
    unsafe {
        let hinst = HINSTANCE(GetModuleHandleW(None)?.0);
        let (sx, sy) = app::window_origin(f);
        let title = to_wide(&format!("Corral - {}", f.title));
        let win_w = f.w + SHADOW_PAD * 2;
        let win_h = f.display_h() + SHADOW_PAD * 2;
        let (mounted, page_hidden) = {
            let a = app::app().borrow();
            (
                a.desk.is_some(),
                a.fence_page_hidden(f) || a.fence_tab_hidden(f) || a.fence_quick_hidden(f),
            )
        };

        if mounted {
            // 挂载态：围栏窗口自己就是面板。Windows 11 24H2+「抬升桌面」下 Progman 没有重定向
            // 表面（WS_EX_NOREDIRECTIONBITMAP），GDI 子窗口不会被合成：必须以 WS_EX_LAYERED
            // 子窗口挂在 Progman 下、Z 序插在 DefView 正下方（壁纸之上），并用 D3D11 交换链
            // 提交面板像素（见 present.rs）；DefView 是分层透明窗口且位于本窗口之上，Explorer
            // 绘制的真实桌面图标直接叠在面板上面。窗口高度只覆盖当前可见高度 vis_h，面板未
            // 展开的部分直接露出桌面本身；钩子只负责让面板身后的非归属图标、折叠隐藏行与跨页
            // 图标不画，并处理点击穿透。
            // 注意：不能直接以 WS_CHILD|WS_EX_LAYERED 创建（无重定向表面的父窗口会拒绝），
            // 先建顶层 popup 再 SetParent 过去。
            let (host, defview, ho) = {
                let a = app::app().borrow();
                let d = a.desk.as_ref().unwrap();
                (hwnd_from(d.host), hwnd_from(d.defview), a.host_origin)
            };
            // 初始高度取当前折叠态的显示高度（展开态 = h，折叠态 = 标题条），refresh 会按实际可见高度校正
            let init_h = f.display_h().max(TITLE_H);
            // 非当前页围栏也要建窗口，但创建时保持隐藏，等切到它所在页再显示
            // 建窗细分计时：开机延迟接入时这些跨线程调用（SetParent / SetWindowPos / 显示 /
            // 首次呈现）会卡在 explorer 忙的 UI 线程上，>20ms 时把各步骤拆出来打日志
            let t_build = std::time::Instant::now();
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class_name(),
                PCWSTR(title.as_ptr()),
                WS_POPUP,
                sx,
                sy,
                win_w,
                init_h,
                None,
                None,
                Some(hinst),
                None,
            )
            .map_err(|e| anyhow!("CreateWindowExW 失败: {e}"))?;
            let ms_create = t_build.elapsed().as_millis();
            let t_parent = std::time::Instant::now();
            // 分层窗口不调用 SetLayeredWindowAttributes 不会显示；alpha=255 是交换链呈现的前提
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
            // 先登记句柄：WM_* 回调要靠它反查围栏 id
            app::app().borrow_mut().hwnds.insert(f.id, hwnd.0 as isize);
            let _ = SetParent(hwnd, Some(host));
            let ms_parent = t_parent.elapsed().as_millis();
            let t_pos = std::time::Instant::now();
            let _ = SetWindowPos(hwnd, Some(defview), sx - ho.0, sy - ho.1, win_w, init_h, SWP_NOACTIVATE);
            let ms_pos = t_pos.elapsed().as_millis();
            let t_show = std::time::Instant::now();
            if !page_hidden {
                let _ = ShowWindow(hwnd, SW_SHOWNA);
            }
            let ms_show = t_show.elapsed().as_millis();
            let t_first = std::time::Instant::now();
            refresh(f.id, hwnd, f);
            let ms_first = t_first.elapsed().as_millis();
            let total = t_build.elapsed().as_millis();
            if total >= 20 {
                log_info!(
                    "围栏#{} 建窗细分：CreateWindowEx {}ms / SetParent {}ms / 定位 {}ms / 显示 {}ms / 首帧刷新 {}ms（共 {}ms）",
                    f.id, ms_create, ms_parent, ms_pos, ms_show, ms_first, total
                );
            }
            return Ok(hwnd);
        }

        // 独立窗口模式：顶层逐像素 alpha 分层窗口（UpdateLayeredWindow）
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class_name(),
            PCWSTR(title.as_ptr()),
            WS_POPUP,
            sx,
            sy,
            win_w,
            win_h,
            None,
            None,
            Some(hinst),
            None,
        )
        .map_err(|e| anyhow!("CreateWindowExW 失败: {e}"))?;
        app::app().borrow_mut().hwnds.insert(f.id, hwnd.0 as isize);
        if !page_hidden {
            let _ = ShowWindow(hwnd, SW_SHOWNA);
        }
        let _ = SetWindowPos(hwnd, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        // 先显示再 refresh：若当前处于速隐 / 非当前页，refresh 会立刻把窗口重新藏起来
        refresh(f.id, hwnd, f);
        Ok(hwnd)
    }
}

// ---------------------------------------------------------------- 鼠标钩子（截获围栏空白区交互）


/// 按当前 `icons_hidden` / `peek_showing`（以及当前页 / Tab 激活成员）把桌面图标层（DefView）
/// 与全部围栏的显隐、面板发布、图标裁剪与整屏重绘一次性应用到平台层。
/// 速隐切换（`toggle_icons`）与 Peek 浮空预览展开/收起（`peek::set_peek_showing`）共用这一套
/// 逻辑，避免两处显隐规则漂移：只有 `quick_covering`（速隐激活且未在 Peek 预览）时才隐藏 DefView
/// 与除排除项外的全部围栏；正常态 / 预览态一律按正常显示走（排除项照常可见）。
pub(crate) unsafe fn apply_quick_hide_display() {
    unsafe {
        // 显示状态切换后围栏可见性变化：残留的拖放落点高亮立即收掉
        hide_drop_highlight();
        let (defview, covering, fences, hwnds, active_page) = {
            let a = app::app().borrow();
            (
                a.desk.as_ref().map(|d| hwnd_from(d.defview)),
                a.quick_hide_covering(),
                a.cfg.fences.clone(),
                a.hwnds.clone(),
                a.cfg.active_page,
            )
        };
        if let Some(dv) = defview {
            let _ = ShowWindow(dv, if covering { SW_HIDE } else { SW_SHOW });
        }
        // Tab 组非激活成员与共享同一矩形的激活成员：保持隐藏（由切标签流程显示）
        let tab_hidden_ids: Vec<u32> = {
            let a = app::app().borrow();
            fences.iter().filter(|f| a.fence_tab_hidden(f)).map(|f| f.id).collect()
        };
        // 逐围栏处理窗口与面板：速隐遮盖的未排除项、非当前页围栏、Tab 非激活成员撤掉 dock 面板
        // 并藏窗口；速隐排除项保持可见。Peek 预览时 `covering=false`，隐藏集合为空、全部按正常态显示
        let hidden_ids = if covering {
            crate::platform::quickhide::quick_hide_hidden_ids(&fences)
        } else {
            Vec::new()
        };
        for f in &fences {
            let Some(&h) = hwnds.get(&f.id) else { continue };
            let hwnd = hwnd_from(h);
            if crate::platform::quickhide::fence_display_hidden(
                f,
                &hidden_ids,
                active_page,
                tab_hidden_ids.contains(&f.id),
            ) {
                let _ = ShowWindow(hwnd, SW_HIDE);
                crate::dock::remove_panel(f.id);
            } else if covering {
                // 排除项：保持可见（若此前意外隐藏）
                let _ = ShowWindow(hwnd, SW_SHOWNA);
            }
        }
        // 显隐切换后立刻重排一次，确保图标归位（隐藏围栏的 refresh 会直接跳过）
        sync_and_redraw(false, None);
        // 所有围栏重出一帧：隐藏项跳过，速隐排除项走 icons_hidden 自绘分支，正常 / 预览时全部重新发布面板
        for f in &fences {
            refresh_by_id(f.id);
        }
        if !covering {
            // 正常显示（退出速隐 / 进入 Peek 预览）：先出好帧再显示窗口（避免闪出空画布），
            // 重新贴回 DefView 下方并整屏重画清掉残影；非当前页围栏与 Tab 组非激活成员保持隐藏，
            // 只显示当前页的激活围栏
            for f in &fences {
                if f.page != active_page || tab_hidden_ids.contains(&f.id) {
                    continue;
                }
                if let Some(&h) = hwnds.get(&f.id) {
                    let _ = ShowWindow(hwnd_from(h), SW_SHOWNA);
                }
            }
            ensure_mounted_zorder();
            let _ = crate::dock::request_redraw(crate::dock::Dirty::Full);
        }
        update_icon_clipping();
        crate::dock::flush();
        // 速隐 / Peek 显隐切换同样作用于 Folder Portal（不等 100ms 定时器自愈）
        crate::platform::sync_portals();
    }
}

/// 只「展示面板」：托盘左键单击 / 双击与桌面空白双击统一走这里——处于快速隐藏（或 Peek 预览）
/// 时恢复桌面图标层与全部围栏面板；正常态保持现状。绝不反向进入隐藏（进入隐藏只走托盘 / 围栏
/// 右键菜单的「快速隐藏桌面」或设置页按钮），避免点一下就把桌面图标藏没了。
pub(crate) unsafe fn show_panels() {
    unsafe {
        if !app::app().borrow().icons_hidden {
            return;
        }
        close_quick_hide_hint();
        {
            let mut a = app::app().borrow_mut();
            a.icons_hidden = false;
            // 预览态一并归零：回到普通显示
            a.peek_showing = false;
        }
        apply_quick_hide_display();
    }
}

/// 快速隐藏 / 恢复：
/// 进入时隐藏桌面图标层（DefView）+ 除排除项（`exclude_quick_hide`）外的全部围栏面板与窗口；
/// 再次触发立即恢复原状（图标真实位置与归属完全不变）。处于 Peek 浮空预览时再次触发
/// 会彻底退出速隐（`peek_showing` 同时归零，不卡在预览态）。
/// 首次进入且未确认过提示时，弹一次「我的图标哪里去了？」非模态小窗（Peek 预览不弹提示）。
pub(crate) unsafe fn toggle_icons() {
    unsafe {
        // 切换前先收掉提示窗：若此次是进入速隐且需要提示，下面刷新完再重新弹
        close_quick_hide_hint();
        let now_hidden = !app::app().borrow().icons_hidden;
        {
            let mut a = app::app().borrow_mut();
            a.icons_hidden = now_hidden;
            // 再次触发速隐总是彻底退出 / 回到普通显示：不保留 Peek 浮空预览态
            a.peek_showing = false;
        }
        apply_quick_hide_display();
        let need_hint = now_hidden && {
            let a = app::app().borrow();
            !a.cfg.settings.quick_hide_hint_done
        };
        if need_hint {
            show_quick_hide_hint();
        }
    }
}

// ---------------------------------------------------------------- rcIconClipped 绘制裁剪

