use crate::platform::*;

/// 上一次尝试重连桌面的时刻（避免 Explorer 还没起来时每个看门狗拍都跑一次 COM 枚举）
static REATTACH_LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Explorer 重启（崩溃 / 手动结束 / 更新）后旧桌面 ListView、围栏子窗口和注入的钩子全部销毁：
/// 校验缓存的桌面句柄是否还有效，失效则重新连接桌面、重建围栏窗口并重新接管图标。
/// 启动时桌面尚未就绪（开机自启早于 explorer / 登出重登，纯窗口模式）也由这里延迟接入。
/// 由 `TaskbarCreated` 广播、看门狗与延迟接入重试定时器共同触发（每 250ms 最多尝试一次）。
pub(crate) unsafe fn reattach_desktop() -> bool {
    unsafe {
        // 先算完状态并释放 App 借用：纯窗口模式分支要调用 try_attach_desktop 内部会 borrow_mut，
        // 不能带着 match 里的只读借用进去（否则 RefCell already borrowed）
        let desk_state = {
            let Ok(a) = app::app().try_borrow() else { return false };
            a.desk.as_ref().map(|d| {
                !IsWindow(Some(hwnd_from(d.defview))).as_bool()
                    || !IsWindow(Some(hwnd_from(d.lv))).as_bool()
                    || !IsWindow(Some(hwnd_from(d.host))).as_bool()
            })
        };
        let Some(desk_lost) = desk_state else {
            return try_attach_desktop();
        };
        if !desk_lost {
            return false;
        }
        let now = GetTickCount64();
        let last = REATTACH_LAST.load(Ordering::Relaxed);
        if now.saturating_sub(last) < 250 {
            return false;
        }
        REATTACH_LAST.store(now, Ordering::Relaxed);
        // 走不建 Shell 视图的快路径：视图由后台 desk-io 线程建立，避免主线程阻塞在新 explorer 的 COM 激活上
        let desk = match crate::desktop::Desktop::open_lazy() {
            Ok(d) => d,
            Err(_) => {
                // explorer 刚被拉起时桌面视图可能还没就绪：等下一拍看门狗再试
                return false;
            }
        };
        log_info!("检测到 Explorer 重启，正在重新连接桌面图标层");
        // 真实 Desktop 对象交给平台层持有，App 只拿纯数据快照
        let desk = crate::platform::install_desktop(desk);
        // 新桌面接管：关掉「自动排列图标 / 对齐网格」并把原始标志持久化 ——
        // 由随后后台 ReadAll 任务里的 ensure_free_positioning 完成（见 desktop/io.rs）
        // 旧窗口已随旧 Explorer 销毁：清掉所有旧句柄、动画、图标位置缓存，换上新桌面
        {
            let mut a = app::app().borrow_mut();
            a.hwnds.clear();
            a.drag = None;
            a.rollup_anims.clear();
            a.reflows.clear();
            a.slides.clear();
            a.slides_hold = None;
            a.avoid.clear();
            a.avoid_hold = None;
            a.expected.clear();
            a.icon_screen.clear();
            a.icon_screen_idx.clear();
            a.local_layout.clear();
            a.icon_indices.clear();
            a.drawn_local.clear();
            a.move_pending.clear();
            a.known.clear();
            a.free_seen.clear();
            a.free_watch_ticks = 0;
            a.icons_hidden = false;
            a.peek_showing = false;
            a.renaming = false;
            a.menu_open = false;
            a.hint_open = false;
            a.apply_desktop(Some(desk), crate::platform::capture_screen_env());
        }
        // 后台桌面 I/O 线程切到新桌面连接（旧代次回执全部作废，得赶在下面清裁剪/钉子之前）
        crate::platform::reset_desk_io();
        // 旧桌面重连后速隐状态已重置：提示窗也一并收起，避免残留半屏提示
        close_quick_hide_hint();
        // 旧 Explorer 的钩子已经消失：清掉共享状态里的裁剪 / 钉子 / 面板，并让绘制缓存全部作废
        crate::dock::reset_after_explorer_restart();
        // 旧围栏窗口随旧 Explorer 销毁，句柄可能被新窗口复用：先丢掉全部旧交换链再重建
        forget_presenters();
        reset_render_caches();
        clear_icon_clipping();
        // 新桌面上必须重新关掉「自动排列图标 / 对齐网格」，再建回围栏窗口
        let fences: Vec<FenceConfig> = app::app().borrow().cfg.fences.clone();
        for f in &fences {
            match create_fence_window(f) {
                Ok(h) => {
                    app::app().borrow_mut().hwnds.insert(f.id, h.0 as isize);
                }
                Err(e) => log_error!("重建围栏窗口失败 ({}): {e:#}", f.title),
            }
        }
        // 按当前配置把所有归属图标重新摆回各自围栏格子（异步：读回结果后由 desk-io 回执统一刷新全部围栏）
        sync_and_redraw(true, None);
        update_icon_clipping();
        for f in &fences {
            refresh_by_id(f.id);
        }
        crate::dock::flush();
        log_info!("Explorer 重启重连完成：已重建 {} 个围栏", fences.len());
        true
    }
}

/// 桌面已连接但 Shell 视图接口当时尚未就绪（Explorer 重启 / 登录早期常见）：
/// 同步定时器每拍调用一次补拿接口，拿到后重新关闭「自动排列 / 对齐网格」并持久化原值。
/// 返回 true 表示本次刚补齐。视图已就绪时只是一次廉价检查。
pub(crate) unsafe fn retry_desktop_view() -> bool {
    // 正常运行（desk-io 后台线程可用）时 Shell 视图接口归它所有：它每次 ReadAll 都会顺带
    // 重新关闭「自动排列 / 对齐网格」并回传原始标志。主线程桌面连接不建 COM 视图，也不在这里试。
    if crate::platform::desk_io_active() {
        return false;
    }
    let mut a = match app::app().try_borrow_mut() {
        Ok(a) => a,
        Err(_) => return false,
    };
    if crate::platform::desk_host::with(|d| d.has_view()).unwrap_or(true) {
        return false;
    }
    let saved = a.cfg.desktop_folder_flags.unwrap_or(0);
    let Some((orig, ok)) = crate::platform::desk_host::with_mut(|d| {
        d.ensure_view().then(|| d.ensure_free_positioning(saved))
    })
    .flatten() else {
        return false;
    };
    let mut changed = false;
    if orig != saved {
        a.cfg.desktop_folder_flags = (orig != 0).then_some(orig);
        changed = true;
    }
    if changed {
        a.save();
    }
    if !ok {
        log_warn!("Shell 视图接口补齐后仍未能关闭桌面自动排列 / 对齐网格，图标位置可能被 Explorer 重置");
    }
    true
}

/// 纯窗口模式（启动时桌面图标层未就绪，如开机自启早于 explorer / 登出重登）下的延迟接入：
/// Explorer 桌面就绪后连接桌面、换挂载窗口、初始化绘制钩子并补齐钩子与定时器。限频 1s。
/// 同样走 `open_lazy`：Shell 视图与关自动排列由后台 desk-io 线程在初始同步里完成。
unsafe fn try_attach_desktop() -> bool {
    unsafe {
        let now = GetTickCount64();
        if now.saturating_sub(REATTACH_LAST.load(Ordering::Relaxed)) < 250 {
            return false;
        }
        REATTACH_LAST.store(now, Ordering::Relaxed);
        let Ok(desk) = crate::desktop::Desktop::open_lazy() else {
            return false;
        };
        STANDALONE_DUE_MS.store(0, Ordering::Relaxed);
        log_info!("桌面图标层已就绪，开始延迟接入（此前桌面视图未就绪）");
        let desk = crate::platform::install_desktop(desk);
        // 接入耗时细分（见末尾「延迟接入耗时」日志）：开机时这一段在 explorer UI 线程最忙的
        // 时候跑，SetParent / SetWindowPos / 首帧呈现都可能被 explorer 拖住，留着定位瓶颈
        let t_a = std::time::Instant::now();
        // 纯窗口模式建的顶层围栏窗口还在，先拆掉（挂载态会重建为 Progman 子窗口）
        let old_windows: Vec<isize> = app::app()
            .try_borrow()
            .map(|a| a.hwnds.values().copied().collect())
            .unwrap_or_default();
        for h in old_windows {
            let _ = DestroyWindow(hwnd_from(h));
        }
        forget_presenters();
        let ms_destroy = t_a.elapsed().as_millis();
        let t_b = std::time::Instant::now();
        {
            let mut a = app::app().borrow_mut();
            a.hwnds.clear();
            a.drag = None;
            a.rollup_anims.clear();
            a.reflows.clear();
            a.slides.clear();
            a.slides_hold = None;
            a.avoid.clear();
            a.avoid_hold = None;
            a.expected.clear();
            a.icon_screen.clear();
            a.icon_screen_idx.clear();
            a.local_layout.clear();
            a.icon_indices.clear();
            a.drawn_local.clear();
            a.move_pending.clear();
            a.known.clear();
            a.free_seen.clear();
            a.free_watch_ticks = 0;
            a.icons_hidden = false;
            a.peek_showing = false;
            a.renaming = false;
            a.menu_open = false;
            a.hint_open = false;
            a.apply_desktop(Some(desk), crate::platform::capture_screen_env());
        }
        // 后台桌面 I/O 线程切到刚接入的桌面连接（旧代次回执全部作废）
        crate::platform::reset_desk_io();
        let ms_state = t_b.elapsed().as_millis();
        let t_c = std::time::Instant::now();
        // 壁纸已在 main 里提前异步派发（延迟接入期间并行解码），这里不再重复派发
        crate::dock::init();
        reset_render_caches();
        close_quick_hide_hint();
        clear_icon_clipping();
        let ms_prep = t_c.elapsed().as_millis();
        let t_d = std::time::Instant::now();
        let fences: Vec<FenceConfig> = app::app().borrow().cfg.fences.clone();
        let mut fence_ms: Vec<String> = Vec::new();
        for f in &fences {
            let tf = std::time::Instant::now();
            match create_fence_window(f) {
                Ok(h) => {
                    app::app().borrow_mut().hwnds.insert(f.id, h.0 as isize);
                    fence_ms.push(format!("#{} {}ms", f.id, tf.elapsed().as_millis()));
                }
                Err(e) => log_error!("延迟接入重建围栏窗口失败 ({}): {e:#}", f.title),
            }
        }
        let ms_fences = t_d.elapsed().as_millis();
        let t_e = std::time::Instant::now();
        // 钩子与同步 / 看门狗定时器：启动时纯窗口模式没装，接入后补齐
        install_desk_runtime();
        // 初始同步走后台 desk-io 线程（读回后由回执刷新全部围栏）
        sync_and_redraw(true, None);
        update_icon_clipping();
        for f in &fences {
            refresh_by_id(f.id);
        }
        crate::dock::flush();
        let ms_sync = t_e.elapsed().as_millis();
        crate::startup_mark("面板首帧");
        crate::startup_stages_log();
        log_info!(
            "延迟接入耗时：清旧窗 {}ms / 状态切换 {}ms / 清缓存 {}ms / 建窗 [{}] = {}ms / 同步提交 {}ms",
            ms_destroy,
            ms_state,
            ms_prep,
            fence_ms.join("，"),
            ms_fences,
            ms_sync
        );
        stop_attach_timer();
        log_info!("桌面图标层延迟接入完成：已重建 {} 个围栏", fences.len());
        true
    }
}
