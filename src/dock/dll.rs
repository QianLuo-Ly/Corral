//! DLL 定位 / 物化、注入 explorer，以及 explorer 重启后的状态复位。

use super::*;

/// 源 DLL：默认是程序同目录的 `corral_dock.dll`；环境变量 `CORRAL_DOCK_DLL` 可指定别的文件
pub(super) fn dll_source() -> Result<std::path::PathBuf> {
    if let Some(p) = std::env::var_os("CORRAL_DOCK_DLL").filter(|p| !p.is_empty()) {
        return Ok(std::path::PathBuf::from(p));
    }
    let exe = std::env::current_exe().context("取不到自身路径")?;
    let dir = exe.parent().ok_or_else(|| anyhow!("自身路径没有父目录"))?;
    Ok(dir.join("corral_dock.dll"))
}

/// explorer 对已经加载过的 DLL 路径会直接复用旧模块（`LoadLibraryW` 不会重新读文件），
/// 所以升级程序后如果还按固定文件名 `corral_dock.dll` 注入，新代码永远进不了正在运行的
/// explorer，直到用户重启 explorer 才生效。这里把源 DLL 按内容哈希复制到数据目录下的
/// `dock\corral_dock_<hash>.dll`（默认 `<程序目录>\data\dock`）再注入：每次构建文件名不同，
/// explorer 必然加载新模块；旧模块的共享内存心跳过期后自动变成惰性（不再裁剪/绘制）。
pub(super) fn dll_path() -> Result<std::path::PathBuf> {
    static CACHED: std::sync::OnceLock<std::result::Result<std::path::PathBuf, String>> =
        std::sync::OnceLock::new();
    match CACHED.get_or_init(|| materialize_dll().map_err(|e| format!("{e:#}"))) {
        Ok(p) => Ok(p.clone()),
        Err(e) => Err(anyhow!("{e}")),
    }
}

pub(super) fn materialize_dll() -> Result<std::path::PathBuf> {
    let src = dll_source()?;
    let bytes = std::fs::read(&src).with_context(|| format!("读取 {}", src.display()))?;
    // FNV-1a 64 内容指纹（不引入额外依赖）
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in &bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    let tag = format!("{:012x}", h & 0xffff_ffff_ffff);
    let dir = crate::paths::dock_dir();
    std::fs::create_dir_all(&dir).with_context(|| format!("创建 {}", dir.display()))?;
    let dst = dir.join(format!("corral_dock_{tag}.dll"));
    let same = std::fs::read(&dst).map(|b| b == bytes).unwrap_or(false);
    if !same {
        let tmp = dir.join(format!("corral_dock_{tag}.dll.tmp"));
        std::fs::write(&tmp, &bytes).with_context(|| format!("写入 {}", tmp.display()))?;
        if let Err(e) = std::fs::rename(&tmp, &dst) {
            let _ = std::fs::remove_file(&tmp);
            // 目标已存在但读不到（极少见）：直接退回源文件，至少行为正确
            if !dst.exists() {
                return Err(anyhow!("缓存绘制钩子失败（{e}）"));
            }
        }
    }
    // 清理旧缓存与遗留临时文件；正在被 explorer 加载的旧 DLL 删不掉，忽略错误（下次重启后会被清）
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p == dst {
                continue;
            }
            let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
            let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if name.starts_with("corral_dock_") && (ext == "dll" || ext == "tmp") {
                let _ = std::fs::remove_file(&p);
            }
        }
    }
    Ok(dst)
}

/// 各类共享名字（与 DLL 内部按文件名推导的一致）
/// 后台预热：把 corral_dock.dll 物化到数据目录并算好共享内存名字（读 550KB + FNV 哈希 + 清旧缓存）。
/// 开机时这些文件 I/O 可能被磁盘争抢拖慢，放到后台线程与其它启动步骤并行，
/// `dock::init()` 取 `names()` 时基本已经就绪（OnceLock 也在等这个初始化完成）。
pub fn warm_up() {
    std::thread::spawn(|| {
        let _ = dll_path();
    });
}

pub fn names() -> Option<corral_dock_protocol::Names> {
    let path = dll_path().ok()?;
    let stem = path.file_stem()?.to_string_lossy().to_string();
    Some(names_for(&stem))
}

/// 缓存的 DLL 消息窗口句柄（0 = 未缓存）。`dll_window` 在拖动/卷帘每帧都会走到，
/// 之前每次都重新拼名字、`FindWindowExW` 枚举；窗口销毁（explorer 重启 / DLL 卸载）后
/// `IsWindow` 为假自动失效并重查。
static DLL_WND_CACHE: AtomicIsize = AtomicIsize::new(0);

/// explorer 里钩子 DLL 的消息窗口；不属于 explorer 进程的（不可能出现）不算
pub(super) unsafe fn dll_window() -> Option<HWND> {
    unsafe {
        let lv = explorer_listview()?;
        let mut lvpid = 0u32;
        GetWindowThreadProcessId(lv, Some(&mut lvpid));
        let cached = DLL_WND_CACHE.load(Ordering::Relaxed);
        if cached != 0 {
            let h = HWND(cached as *mut std::ffi::c_void);
            if IsWindow(Some(h)).as_bool() {
                let mut pid = 0u32;
                GetWindowThreadProcessId(h, Some(&mut pid));
                if pid == lvpid && pid != 0 {
                    return Some(h);
                }
            }
            DLL_WND_CACHE.store(0, Ordering::Relaxed);
        }
        let h = FindWindowExW(Some(HWND_MESSAGE), None, PCWSTR(wide(&names()?.wnd).as_ptr()), None).ok()?;
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if pid == lvpid && pid != 0 {
            DLL_WND_CACHE.store(h.0 as isize, Ordering::Relaxed);
            Some(h)
        } else {
            None
        }
    }
}

/// 注入目标：优先桌面 ListView 所属进程；桌面视图还没建时退而求其次找 explorer 的
/// 其他顶层窗口（Progman / 任务栏），把 DLL 提前送进 explorer —— DLL 自己会 100ms 重试
/// 子类化，等 DefView 建出来立刻挂上，箭头隐藏与图标落位不用等桌面连接完成。
fn explorer_target_pid() -> Option<u32> {
    unsafe {
        if let Some(lv) = explorer_listview() {
            let mut pid = 0u32;
            GetWindowThreadProcessId(lv, Some(&mut pid));
            if pid != 0 {
                return Some(pid);
            }
        }
        for cls in [w!("Progman"), w!("Shell_TrayWnd"), w!("WorkerW")] {
            if let Ok(h) = FindWindowExW(None, None, cls, None) {
                let mut pid = 0u32;
                GetWindowThreadProcessId(h, Some(&mut pid));
                if pid != 0 {
                    return Some(pid);
                }
            }
        }
        None
    }
}

pub(super) fn explorer_listview() -> Option<HWND> {
    if let Some(a) = crate::app::try_app()
        && let Ok(a) = a.try_borrow()
            && let Some(d) = a.desk.as_ref() {
                // Explorer 重启后旧桌面 ListView 已销毁：校验有效性，否则注入会一直拿失效句柄空转
                let lv = HWND(d.lv as *mut c_void);
                if unsafe { IsWindow(Some(lv)).as_bool() } {
                    return Some(lv);
                }
            }
    // 诊断进程（--dock-info）里没有 App：或者桌面已经换代，直接按窗口层级找
    unsafe {
        let pm = FindWindowExW(None, None, w!("Progman"), None).ok()?;
        let dv = FindWindowExW(Some(pm), None, w!("SHELLDLL_DefView"), None).ok()?;
        FindWindowExW(Some(dv), None, w!("SysListView32"), None).ok()
    }
}

/// 升级后 explorer 里可能同时挂着多个历史版本的绘制钩子：旧 Corral 进程注入的 DLL 不随
/// 旧进程退出，只随 explorer 退出才消失，新旧子类化层层叠加会拖慢每一次绘制 / 命中回调。
/// 钩子就绪时枚举 explorer 里其它 Corral 绘制钩子消息窗口，请它们自我卸载（旧版本不认识该消息则忽略）。
pub(super) unsafe fn unload_foreign_hooks() {
    unsafe {
        const WM_CORRAL_UNLOAD: u32 = 0x8000 + 0x0D;
        let Some(cur) = names() else { return };
        let Some(lv) = explorer_listview() else { return };
        let mut lv_pid = 0u32;
        GetWindowThreadProcessId(lv, Some(&mut lv_pid));
        if lv_pid == 0 {
            return;
        }
        let prefix: Vec<u16> = corral_dock_protocol::WND_SUFFIX.encode_utf16().collect();
        let cur_wnd: Vec<u16> = cur.wnd.encode_utf16().collect();
        let mut after: Option<HWND> = None;
        let mut count = 0usize;
        loop {
            let Ok(h) = FindWindowExW(Some(HWND_MESSAGE), after, None, None) else { break };
            if h.0.is_null() {
                break;
            }
            after = Some(h);
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid != lv_pid {
                continue;
            }
            let mut buf = [0u16; 128];
            let n = GetClassNameW(h, &mut buf);
            if n <= 0 {
                continue;
            }
            let cls = &buf[..n as usize];
            if cls == cur_wnd.as_slice() {
                continue;
            }
            let Some(rest) = cls.strip_prefix(prefix.as_slice()) else { continue };
            // 定格浮窗等派生命名（`...-Ghost`）不是绘制钩子的消息窗口
            if rest.contains(&(b'-' as u16)) {
                continue;
            }
            let _ = PostMessageW(Some(h), WM_CORRAL_UNLOAD, WPARAM(0), LPARAM(0));
            count += 1;
        }
        if count > 0 {
            crate::log_info!("已通知 {count} 个旧版绘制钩子退出");
        }
    }
}

/// Explorer 重启（旧 explorer 进程里的钩子随之消失）后重置对接状态：
/// 清掉旧裁剪 / 钉子 / 面板 / 脏区与注入退避，等新 explorer 加载 DLL 后按正常激活流程重新发布。
pub fn reset_after_explorer_restart() {
    if let Ok(mut guard) = DOCK.lock()
        && let Some(d) = guard.as_mut() {
            d.active = false;
            d.hidden.clear();
            d.pins.clear();
            d.pin_groups.clear();
            d.keep.clear();
            d.prev_pins.clear();
            d.pending_dirty.clear();
            d.pending_full = false;
            d.need_post = false;
            d.last_inject = None;
            d.inject_fails = 0;
            d.last_fail_log = None;
            d.painted = d.version;
            d.panels = [PanelSlot::EMPTY; MAX_PANELS];
            d.bulk_pending = None;
            unsafe {
                if !d.shared.is_null() {
                    // 旧 explorer 里的在途批量请求作废：把 done 拉齐到 req，避免新 DLL 永远看到「未处理」
                    std::ptr::write_volatile(std::ptr::addr_of_mut!((*d.shared).bulk_done), d.bulk_req);
                    std::ptr::write_volatile(std::ptr::addr_of_mut!((*d.shared).bulk_failed), 0);
                    (*d.shared).owner_pid = GetCurrentProcessId();
                    (*d.shared).hidden_count = 0;
                    (*d.shared).pin_count = 0;
                    (*d.shared).keep_count = 0;
                    (*d.shared).panel_count = 0;
                    (*d.shared).dirty_count = 0;
                    (*d.shared).dirty_full = 0;
                    std::ptr::write_volatile(&mut (*d.shared).hide_arrows, d.hide_arrows as u32);
                    std::ptr::write_volatile(&mut (*d.shared).version, d.version);
                }
            }
        }
    NEED_REPUBLISH.store(false, Ordering::Release);
}

/// 打开（没有就创建）共享内存并清零残留状态
pub fn init() {
    if DOCK.lock().ok().is_some_and(|g| g.is_some()) {
        return;
    }
    unsafe {
        let size = corral_dock_protocol::SHARED_TOTAL as u32;
        let Some(nm) = names() else { return };
        let shared_name = wide(&nm.shared);
        let map = match CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0, size, PCWSTR(shared_name.as_ptr())) {
            Ok(h) => h,
            Err(e) => {
                log_error!("绘制钩子共享内存创建失败: {e}");
                return;
            }
        };
        let p = MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, 0);
        if p.Value.is_null() {
            let _ = CloseHandle(map);
            log_error!("绘制钩子共享内存映射失败");
            return;
        }
        // 注意：map 句柄故意保留到进程退出（唯一一个），命名映射对象必须有句柄持有，
        // 否则 Corral 退出后新实例按同名重建可能拿到另一个映射，而 explorer 里的钩子还映射着旧对象
        let shared = p.Value as *mut SharedState;
        // 版本号接着上次的值往下数：Corral 重启后若从 0 重数，可能正好撞上钩子缓存的旧版本号
        let old_version = (*shared).magic == MAGIC;
        let mut version = if old_version { ((*shared).version / 2) * 2 + 2 } else { 2 };
        if version < 2 {
            version = 2;
        }
        // 上一个实例（崩溃/被强杀）可能留下裁剪 / 钉子 / 脏区 / 面板：新实例一开始就把头部整体清空
        // （只清头部，不清 1GB 图像区：那些页面按需提交，且没有描述符指向它们）
        std::ptr::write_bytes(shared as *mut u8, 0, std::mem::size_of::<SharedState>());
        (*shared).magic = MAGIC;
        // 启动时按配置决定是否隐藏快捷方式箭头（钩子就绪后读到这个标志即开始同步）。
        // 必须紧跟 magic 写入：清零后 magic 未写之前钩子把无效头当「共享状态未建立」按默认隐藏，
        // 若先写 magic 再写这里，配置为「关闭隐藏」的用户会在两次写入之间被短暂隐藏。
        let hide_arrows = crate::app::try_app()
            .and_then(|a| a.try_borrow().ok().map(|a| a.cfg.settings.hide_shortcut_arrows))
            .unwrap_or(true);
        std::ptr::write_volatile(&mut (*shared).hide_arrows, hide_arrows as u32);
        // 记录写入方 PID：钩子据此在 Corral 被强杀/停止后自动清理残留（裁剪、钉子、定格浮窗）
        (*shared).owner_pid = GetCurrentProcessId();
        // 记录可执行文件路径：被强杀/IDE 停止后钩子拉起 `corral --arrange` 自动整理桌面图标
        if let Ok(exe) = std::env::current_exe() {
            let w: Vec<u16> = exe
                .as_os_str()
                .to_string_lossy()
                .encode_utf16()
                .take(259)
                .collect();
            let dst = &mut (*shared).owner_exe;
            dst[..w.len()].copy_from_slice(&w);
        }
        (*shared).keep_pos = [[i32::MIN; 2]; MAX_KEEP];
        std::ptr::write_volatile(&mut (*shared).version, version);
        let msg = RegisterWindowMessageW(PCWSTR(wide(&nm.msg).as_ptr()));
        let ack = RegisterWindowMessageW(PCWSTR(wide(&nm.ack).as_ptr()));
        let changed = RegisterWindowMessageW(PCWSTR(wide(&nm.changed).as_ptr()));
        // 缓存桌面图标层几何（之后在 App 被借用时也能算出正确的坐标 / 包围盒）
        if let Some(a) = crate::app::try_app()
            && let Ok(a) = a.try_borrow() {
                if let Ok(mut c) = LAST_CELL.lock() {
                    *c = (
                        a.cell_w.max(a.fence_cell_w).max(1),
                        a.cell_h.max(a.fence_cell_h).max(1),
                    );
                }
                if let Some(d) = a.desk.as_ref()
                    && let Ok(mut o) = LAST_LV_ORIGIN.lock() {
                        *o = d.lv_origin;
                    }
            }
        if let Ok(mut d) = DOCK.lock() {
            *d = Some(Dock {
                shared,
                version,
                msg,
                last_inject: None,
                inject_fails: 0,
                last_fail_log: None,
                active: false,
                hidden: Vec::new(),
                pins: Vec::new(),
                keep: Vec::new(),
                hide_arrows,
                pin_groups: HashMap::new(),
                prev_pins: Vec::new(),
                merged_scratch: Vec::new(),
                group_keys_scratch: Vec::new(),
                changed_old_scratch: Vec::new(),
                changed_new_scratch: Vec::new(),
                expect_scratch: HashMap::new(),
                hidden_old_scratch: Vec::new(),
                hidden_new_scratch: Vec::new(),
                hidden_diffs_scratch: Vec::new(),
                diff_cur_scratch: Vec::new(),
                diff_next_scratch: Vec::new(),
                pending_dirty: Vec::new(),
                pending_full: false,
                need_post: false,
                drive_dirty: false,
                painted: version,
                ack,
                changed,
                drive_seq: 0,
                drive_last: Vec::new(),
                drive_clear_since: None,
                drive_disabled: false,
                drive_retry_at: None,
                drive_retries: 0,
                move_grace_until: None,
                panels: [PanelSlot::EMPTY; MAX_PANELS],
                bulk_req: 0,
                bulk_pending: None,
            });
        }
    }
}

/// 把 DLL 注入 explorer.exe（远程 LoadLibraryW）
pub(super) unsafe fn inject(pid: u32) -> Result<()> {
    unsafe {
        let path = dll_path()?;
        if !path.exists() {
            return Err(anyhow!("找不到 {}", path.display()));
        }
        let wide: Vec<u16> = path
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let hproc = OpenProcess(
            PROCESS_CREATE_THREAD | PROCESS_VM_OPERATION | PROCESS_VM_WRITE | PROCESS_VM_READ | PROCESS_QUERY_INFORMATION,
            false,
            pid,
        )
        .map_err(|e| anyhow!("OpenProcess(explorer) 失败: {e}"))?;
        let result = inject_into(hproc, &wide);
        let _ = CloseHandle(hproc);
        result
    }
}

pub(super) unsafe fn inject_into(hproc: HANDLE, wide: &[u16]) -> Result<()> {
    unsafe {
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::System::LibraryLoader::GetProcAddress;
        // kernel32 在同位数进程里地址一致：把本进程的 LoadLibraryW 地址交给 explorer 的远程线程调用
        let k32 = GetModuleHandleW(windows::core::w!("kernel32.dll"))?;
        let load = GetProcAddress(k32, windows::core::s!("LoadLibraryW"))
            .ok_or_else(|| anyhow!("找不到 LoadLibraryW"))?;
        let n = wide.len() * 2;
        let remote = VirtualAllocEx(hproc, None, n, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
        if remote.is_null() {
            return Err(anyhow!("VirtualAllocEx 失败"));
        }
        let r = WriteProcessMemory(hproc, remote, wide.as_ptr() as *const c_void, n, None);
        if let Err(e) = r {
            let _ = VirtualFreeEx(hproc, remote, 0, MEM_RELEASE);
            return Err(anyhow!("WriteProcessMemory 失败: {e}"));
        }
        let start: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(load);
        let Ok(thread) = CreateRemoteThread(
            hproc,
            None,
            0,
            Some(start),
            Some(remote as *const c_void),
            0,
            None,
        ) else {
            let _ = VirtualFreeEx(hproc, remote, 0, MEM_RELEASE);
            return Err(anyhow!("CreateRemoteThread 失败"));
        };
        let waited = WaitForSingleObject(thread, 3000);
        let exited = waited.0 == 0; // WAIT_OBJECT_0
        let mut code = 0u32;
        let code_ok = exited && GetExitCodeThread(thread, &mut code).is_ok();
        let _ = CloseHandle(thread);
        if exited {
            let _ = VirtualFreeEx(hproc, remote, 0, MEM_RELEASE);
        }
        if !exited {
            // 超时后远程线程可能还在读路径缓冲，不能立刻释放（否则 UAF）；留待 explorer 退出回收
            return Err(anyhow!("远程 LoadLibraryW 超时未返回"));
        }
        if !code_ok || code == 0 {
            return Err(anyhow!("远程 LoadLibraryW 返回 0"));
        }
        Ok(())
    }
}

pub(super) unsafe fn inject_if_needed(d: &mut Dock) -> bool {
    unsafe {
        if dll_window().is_some() {
            if !d.active {
                d.active = true;
                NEED_REPUBLISH.store(true, Ordering::Release);
                unload_foreign_hooks();
            }
            d.inject_fails = 0;
            d.last_fail_log = None;
            return true;
        }
        d.active = false;
        // 注入放到后台线程：explorer 首次加载新 DLL 可能被杀毒扫描拖慢几百毫秒甚至数秒，
        // 绝不能卡住主线程（否则启动阶段鼠标钩子/窗口创建被拖后，用户一开始操作就落在降级渲染上）
        if INJECTING.load(Ordering::Acquire) {
            return false;
        }
        let now = Instant::now();
        // 连续失败时指数退避（1/2/4/8s），不让注入失败拖慢主循环、也避免无意义地反复 OpenProcess
        let backoff_secs = match d.inject_fails {
            0 => 1,
            1 => 2,
            2 => 4,
            _ => 8,
        };
        if d.last_inject.is_some_and(|t| now.duration_since(t).as_secs() < backoff_secs) {
            return false;
        }
        d.last_inject = None;
        let Some(pid) = explorer_target_pid() else { return false };
        // 只有真正拿到 explorer 目标才记录注入时刻：开机时 explorer 进程 / 窗口还没起来时
        // 找不到目标不能消耗掉 1s 退避，否则刚起来的窗口要再白等一拍才送得进 DLL
        d.last_inject = Some(now);
        d.inject_fails = d.inject_fails.saturating_add(1);
        INJECTING.store(true, Ordering::Release);
        std::thread::spawn(move || {
            let r = inject(pid);
            if let Err(e) = &r {
                let show = match INJECT_FAIL_LOG.lock() {
                    Ok(mut t) => {
                        let show = t.is_none_or(|x| x.elapsed().as_secs() >= 60);
                        if show {
                            *t = Some(Instant::now());
                        }
                        show
                    }
                    Err(_) => true,
                };
                if show {
                    log_error!("注入绘制钩子失败: {e:#}");
                }
            }
            INJECTING.store(false, Ordering::Release);
        });
        false
    }
}

/// 只看绘制钩子是否就绪（不触发注入、不阻塞）：由主循环看门狗每 200ms 调用。
/// 从降级（窗口自绘 / region 裁剪）切到钩子绘制时把 `NEED_REPUBLISH` 置位，由调用方补发全量面板。
pub fn check_ready() -> bool {
    let Ok(mut guard) = DOCK.lock() else { return false };
    let Some(d) = guard.as_mut() else { return false };
    unsafe {
        if dll_window().is_some() {
            if !d.active {
                d.active = true;
                d.inject_fails = 0;
                d.last_fail_log = None;
                NEED_REPUBLISH.store(true, Ordering::Release);
                unload_foreign_hooks();
            }
            true
        } else {
            d.active = false;
            false
        }
    }
}

/// 是否刚刚从降级切到钩子绘制（取走标志）
pub fn take_activation() -> bool {
    NEED_REPUBLISH.swap(false, Ordering::AcqRel)
}