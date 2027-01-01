use crate::platform::*;
unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            // 点击不激活窗口：围栏既不会被抬到普通窗口上面，也不抢焦点
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            // 独立模式永远贴在 z 序最底层；挂载态由 ensure_mounted_zorder 维持「DefView 下方、WorkerW 上方」
            WM_WINDOWPOSCHANGING => {
                let standalone = app::app().try_borrow().map(|a| a.desk.is_none()).unwrap_or(false);
                if standalone {
                    let wpos = lparam.0 as *mut WINDOWPOS;
                    if !wpos.is_null() {
                        (*wpos).hwndInsertAfter = HWND_BOTTOM;
                    }
                }
            }
            // 窗口销毁：释放它名下的交换链（删围栏 / Explorer 重启 / 退出都会走到这里）
            WM_NCDESTROY => {
                forget_presenter(hwnd);
            }
            WM_PAINT => {
                // 挂载态面板像素由 D3D11 交换链呈现（present.rs），GDI 绘制在这里不参与合成：
                // 只需把更新区验证掉，避免 DefWindowProc 反复发 WM_PAINT。独立模式走
                // UpdateLayeredWindow（refresh 里的 present()），同样不需要在这里画画。
                // 注意：跨进程 COM 调用会在主线程泵消息，WM_PAINT 可能在 App 正被可变借用时重入，
                // 所以这里一律用 try_borrow 判挂载态。
                let mounted = app::app().try_borrow().map(|a| a.desk.is_some()).unwrap_or(true);
                if mounted {
                    let mut ps = PAINTSTRUCT::default();
                    let _ = BeginPaint(hwnd, &mut ps);
                    let _ = EndPaint(hwnd, &ps);
                    return LRESULT(0);
                }
            }
            WM_ERASEBKGND => {
                let mounted = app::app().try_borrow().map(|a| a.desk.is_some()).unwrap_or(true);
                if mounted {
                    return LRESULT(1);
                }
            }
            // 光标必须跟钩子算出的当前悬停/拖动光标保持一致：DefWindowProc 默认按窗口类光标
            // （箭头）处理，会把钩子与定时器设好的缩放 / 移动光标每帧顶回去，造成箭头↔十字闪烁
            WM_SETCURSOR => {
                if (lparam.0 & 0xFFFF) as u32 == HTCLIENT {
                    let cur = HOVER_CURSOR.load(Ordering::Relaxed);
                    if cur != 0 {
                        SetCursor(Some(HCURSOR(cur as *mut c_void)));
                        return LRESULT(1);
                    }
                }
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_MOUSEMOVE | WM_LBUTTONUP | WM_RBUTTONUP => {
                handle_window_mouse(hwnd, msg, lparam);
                return LRESULT(0);
            }
            // 溢出滚动窗口回退路径（无桌面 / 钩子未安装时滚轮消息直接投到围栏窗口）：
            // wparam 高字为有符号滚轮增量，lparam 为屏幕坐标；只滚动命中的可滚动围栏
            WM_MOUSEWHEEL => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                let pt = (
                    (lparam.0 & 0xFFFF) as u16 as i16 as i32,
                    ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32,
                );
                let scrolled = match app::try_app() {
                    Some(c) => match c.try_borrow_mut() {
                        Ok(mut a) => a.wheel_scroll_at(pt, delta),
                        Err(_) => None,
                    },
                    None => None,
                };
                if let Some(id) = scrolled {
                    apply_fence_scroll(id);
                    return LRESULT(1);
                }
            }
            // 低层鼠标钩子已把 scroll_row 改好：在主线程落位图标、刷新裁剪与面板并提交 DLL
            WM_APP_SCROLL_FENCE => {
                let id = wparam.0 as u32;
                if id != 0 {
                    apply_fence_scroll(id);
                }
                return LRESULT(0);
            }
            WM_APP_REFRESH => {
                DRAG_DIRTY.store(false, Ordering::Relaxed);
                update_icon_clipping();
                refresh_by_id(wparam.0 as u32);
                return LRESULT(0);
            }
            WM_APP_FINISH_DRAG => {
                finish_fence_drag(wparam.0 as u32);
                return LRESULT(0);
            }
            WM_APP_SWITCH_TAB => {
                // 点击标签页签：主线程执行标签组切换（收尾交互 → 换激活成员 → 刷新成员窗口 / 面板 / 图标）
                switch_tab(wparam.0 as u32, lparam.0 as u32);
                return LRESULT(0);
            }
            WM_APP_TOGGLE => {
                let id = wparam.0 as u32;
                sync_and_redraw(false, None);
                refresh_by_id(id);
                return LRESULT(0);
            }
            WM_APP_MENU => {
                let id = wparam.0 as u32;
                show_menu(hwnd, id);
                return LRESULT(0);
            }
            WM_APP_RENAME_FENCE => {
                let id = wparam.0 as u32;
                if id != 0 {
                    show_rename(id, 0);
                }
                return LRESULT(0);
            }
            WM_APP_DESKTOP_MENU => {
                show_native_desktop_menu();
                return LRESULT(0);
            }
            WM_APP_CREATE_MENU => {
                show_create_menu(hwnd);
                return LRESULT(0);
            }
            WM_APP_TOGGLE_ICONS => {
                toggle_icons();
                return LRESULT(0);
            }
            WM_APP_SHOW_PANELS => {
                show_panels();
                return LRESULT(0);
            }
            WM_APP_PEEK_SYNC => {
                // Peek 浮空预览：低层鼠标钩子只投递，主线程按当前光标判定并应用显示切换
                peek::sync_from_cursor();
                return LRESULT(0);
            }
            WM_APP_SELECTION_PREVIEW => {
                // 右键拖框选区预览：低层钩子只投递矩形，主线程异步重绘
                flush_selection_preview();
                return LRESULT(0);
            }
            WM_APP_DELETE_FENCE => {
                let id = wparam.0 as u32;
                exec_cmd(hwnd, id, CMD_DELETE, None);
                return LRESULT(0);
            }
            WM_DISPLAYCHANGE => {
                // 独立模式 / 挂载态下围栏窗口也能收到广播：刷新显示器拓扑并重绘（幂等）
                crate::platform::handle_display_change();
                crate::platform::refresh_wallpaper_if_changed();
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

// ---------------------------------------------------------------- 应用入口

pub fn run() -> Result<()> {
    unsafe {
        let hinst = HINSTANCE(GetModuleHandleW(None)?.0);
        let cursor = LoadCursorW(None, IDC_ARROW)?;
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst,
            hCursor: cursor,
            lpszClassName: class_name(),
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            return Err(anyhow!("注册窗口类失败"));
        }
        // 右键拖框时的半透明选择框窗口类
        let swc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(select_proc),
            hInstance: hinst,
            lpszClassName: selection_class(),
            ..Default::default()
        };
        let _ = RegisterClassExW(&swc);
        // 深色命名弹窗容器
        let rwc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(rename_host_proc),
            hInstance: hinst,
            lpszClassName: rename_host_class(),
            ..Default::default()
        };
        let _ = RegisterClassExW(&rwc);

        let fences: Vec<FenceConfig> = app::app().borrow().cfg.fences.clone();
        // 启动即按已持久化的 per-fence locked 同步全局锁标志（全锁且非空 → LOCKED）
        refresh_locked_flag(&fences);
        // 托盘窗口先建好（接钩子回执），再初始化共享内存与绘制钩子，最后建围栏窗口发布面板帧
        create_tray_window();
        crate::startup_mark("托盘窗口");
        let has_desk = app::app().borrow().desk.is_some();
        if has_desk {
            crate::dock::init();
            // 后台桌面 I/O 线程：所有对 explorer 的跨进程读写都脱离主线程（钩子线程）
            crate::platform::reset_desk_io();
            // 立刻触发绘制钩子注入（内部是后台线程）：隐藏箭头与进程内落位都等它，越早越好
            crate::dock::heartbeat();
            crate::startup_mark("共享内存与注入");
            // 首次接管先于建围栏窗口提交：后台 desk-io 线程读图标 / 建 Shell 视图期间，
            // 主线程并行创建面板窗口；回执在消息循环里应用时围栏窗口已经齐备
            install_desk_runtime();
            // 首次接管：读桌面图标并摆放归属图标都交给后台 desk-io 线程（异步）。
            // 主线程启动路径绝不阻塞等 explorer 的 Shell 视图 / 跨进程读；后台读回后
            // 经 WM_APP_DESK_IO 应用并刷新全部围栏（初始同步会给所有围栏标脏）。
            sync_and_redraw(true, None);
            crate::startup_mark("首次同步已提交");
        }
        for f in &fences {
            match create_fence_window(f) {
                Ok(h) => {
                    app::app().borrow_mut().hwnds.insert(f.id, h.0 as isize);
                }
                Err(e) => log_error!("创建围栏窗口失败 ({}): {e:#}", f.title),
            }
        }
        crate::startup_mark("围栏窗口");
        // 允许零围栏启动（首次运行 / 删光围栏）：桌面保持原样，靠托盘与钩子随时拖框新建
        // `corral.exe --settings` 冷启动：主窗口就绪后打开设置
        if take_open_settings_on_start() {
            open_settings();
        }
        // 清理上次崩溃可能残留的桌面 ListView 裁剪 / 面板，再按当前折叠态重建一次
        clear_icon_clipping();
        update_icon_clipping();
        for f in &fences {
            refresh_by_id(f.id);
        }
        crate::dock::flush();
        crate::startup_mark("面板首帧");

        // 桌面未就绪（开机自启早于 explorer / 登出重登）：保持纯窗口模式但开 1s 一拍的
        // 延迟接入重试，explorer 就绪后由 reattach_desktop 自动接管
        if !has_desk {
            log_warn!("桌面图标层尚未就绪，暂以纯窗口模式运行，等待 Explorer 就绪后自动接入");
            start_attach_timer();
        }
        // 启动各阶段耗时汇总成一行（进程创建起，含增量）：下次开机直接看这一行定位瓶颈
        crate::startup_stages_log();

        let mut msg = MSG::default();
        let mut wall_poll: u32 = 0;
        loop {
            let r = GetMessageW(&mut msg, None, 0, 0);
            if r.0 <= 0 {
                break;
            }
            // 线程级定时器：轮询桌面图标变化 + 钩子看门狗 + 延迟接入重试
            if msg.hwnd.0.is_null() {
                if msg.message == WM_TIMER && msg.wParam.0 == WATCHDOG_TIMER_ID.load(Ordering::Relaxed) {
                    tick_hover_watchdog();
                    // Explorer 重启后桌面窗口失效：自动重连并重建围栏窗口（内部限频 1s）
                    reattach_desktop();
                    // 启动早期经 explorer 内 DLL 进程内落位的图标移动队列（200ms 一拍）
                    crate::platform::pump_bulk_moves();
                    // 绘制钩子刚变为可用（explorer 首次加载新 DLL 可能被杀软扫描拖慢）：
                    // 立刻把面板 / 裁剪 / 归属重新完整发布一次，结束窗口自绘降级，避免带着降级渲染操作
                    crate::dock::check_ready();
                    if crate::dock::take_activation() {
                        republish_panels();
                    }
                    continue;
                }
                if msg.message == WM_TIMER && msg.wParam.0 == SYNC_TIMER_ID.load(Ordering::Relaxed) {
                    let fast = crate::platform::any_desk_watch_active();
                    // 告诉 explorer 里的绘制钩子 Corral 还活着（它据此判断钉住的图标是否还有效）
                    crate::dock::heartbeat();
                    // Explorer 重启 / 登录早期 Shell 视图接口可能晚于桌面窗口就绪：每拍补拿一次
                    retry_desktop_view();
                    // 图标按下/拖放落位复核期间绝不跑全量轮询：否则轮询会抢在归属判定前
                    // 把刚拖出去的图标拽回围栏，或把刚拖进来的图标摆回旧位置。
                    if !desktop_drag_pending() {
                        // 拖动 / 缩放 / 卷帘 / 换行补间期间不做全量同步：跨进程读桌面图标
                        // 要几毫秒到十几毫秒，正好会卡在动画中间造成掉帧
                        let busy = app::app()
                            .try_borrow()
                            .map(|a| {
                                a.drag.is_some()
                                    || !a.reflows.is_empty()
                                    || !a.rollup_anims.is_empty()
                                    || a.sliding()
                                    || !a.avoid.is_empty()
                            })
                            .unwrap_or(false);
                        if !busy {
                            if crate::platform::desk_io_active() {
                                // 正常路径：轮询预检交给后台 I/O 线程，主线程不阻塞等 explorer。
                                // 这里只读内存并投一笔任务，耗时微秒级，用户刚动过鼠标（例如
                                // 点击空白结束重命名）也照常预检，不再白等 250ms
                                crate::platform::desk_io_poll_tick();
                            } else if !mouse_recently_active(250) {
                                // 后台线程不可用（启动早期 / 发送失败）退回主线程同步预检：
                                // 主线程同时承载低层鼠标钩子，跨进程查询会拖住点击，鼠标
                                // 刚动过就先跳过，绝不卡住输入
                                let need = match app::try_app().and_then(|c| c.try_borrow_mut().ok()) {
                                    Some(mut a) => {
                                        // 桌面事件（改名结束）可能不改变图标数量，一次性全量标记必须消费
                                        let force = crate::platform::take_desk_full_once();
                                        force || a.poll_sync_needed()
                                    }
                                    None => false,
                                };
                                if need {
                                    // 轮询 / 右键排序后的快速检测窗口允许识别 Explorer 原生排序：
                                    // 归属图标归位后顺带把自由图标按名称纵向补齐空位；
                                    // 桌面事件窗口内同样允许补位走滑行补间（与 on_desk_changed 兜底一致）
                                    {
                                        let mut a = app::app().borrow_mut();
                                        a.detect_external_sort = true;
                                        a.animate_rearrange =
                                            crate::platform::any_desk_watch_active();
                                    }
                                    sync_and_redraw(false, None);
                                    let handled = {
                                        let mut a = app::app().borrow_mut();
                                        a.animate_rearrange = false;
                                        a.detect_external_sort = false;
                                        let h = a.external_sort_handled;
                                        a.external_sort_handled = false;
                                        h
                                    };
                                    if handled {
                                        settle_sort_watch();
                                    }
                                }
                            }
                        }
                    }
                    ensure_mounted_zorder();
                    // 每 4 拍（约 6s）低频检查一次显示器拓扑 / 分辨率 / 工作区变化（WM_DISPLAYCHANGE 之外兜底），
                    // 以及壁纸是否更换；两者都要读注册表 / 枚举显示器，快速窗口内不跑
                    if !fast && wall_poll.is_multiple_of(4) {
                        crate::platform::handle_display_change();
                        crate::platform::refresh_wallpaper_if_changed();
                    }
                    if !fast {
                        wall_poll = wall_poll.wrapping_add(1);
                    }
                    apply_sync_timer_interval();
                }
                if msg.message == WM_TIMER && msg.wParam.0 == ATTACH_TIMER_ID.load(Ordering::Relaxed) {
                    // 纯窗口模式：Explorer 桌面就绪后延迟接入（限频 1s；成功接入后停表）
                    if reattach_desktop() {
                        stop_attach_timer();
                    }
                }
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // 消息循环结束（退出）时务必恢复桌面 ListView 的原始形状
        clear_icon_clipping();
        uninstall_desk_runtime();
        app::app().borrow().save();
    }
    Ok(())
}
