use super::*;
use std::sync::atomic::AtomicBool;

// ---------------------------------------------------------------- 后台桌面 I/O 线程
//
// 主线程同时承载全局低层鼠标钩子：只要它阻塞在等 explorer 的跨进程 SendMessage / COM 返回，
// 全系统鼠标输入都会被拖住（Explorer 忙时点击 / 双击直接丢拍）。所以对 explorer 的跨进程
// 读取 / 写入统一交给这条后台 STA 线程；主线程只收结果、改内存状态，永远不等 explorer。

/// 主线程交给后台线程的桌面连接信息（hwnd 转成 isize 便于跨线程传递）
#[derive(Clone, Copy)]
pub(crate) struct DeskLink {
    pub lv: isize,
    pub lv_origin: (i32, i32),
}

/// 后台桌面 I/O 线程回传主线程的结果
pub(crate) enum DeskReply {
    /// 轮询预检结果：need = 本轮是否需要全量同步；editing = 桌面图标正在内联重命名
    /// （新建文件夹 / F2 改名），此时不搬图标，等编辑结束再同步
    Probe { epoch: u32, seq: u64, need: bool, editing: bool },
    /// 全量读取结果：icons / flags 为 None 表示后台连接尚不可用
    ReadAll {
        epoch: u32,
        seq: u64,
        icons: Option<Vec<IconInfo>>,
        flags: Option<(u32, bool)>,
    },
    /// 一批图标移动已提交完成（主线程据此撤掉延后的钉子）
    MovesDone { epoch: u32, tag: u64 },
    /// 后台 Shell 视图就绪后同步「关闭自动排列 / 对齐网格」的结果
    ViewFlags { epoch: u32, orig: u32, ok: bool },
    /// 拖动开始时的权威按下快照（命中图标名 + Explorer 当前选中集合）
    PressSnapshot {
        epoch: u32,
        tick: u64,
        name: Option<String>,
        selected: Vec<String>,
        ok: bool,
    },
}

enum DeskJob {
    Reset(DeskLink, u32),
    Probe {
        epoch: u32,
        seq: u64,
        known_len: usize,
        immediate: bool,
        force_full: bool,
        owned: Vec<(i32, i32, i32)>,
    },
    ReadAll {
        epoch: u32,
        seq: u64,
        saved_flags: u32,
    },
    Moves {
        epoch: u32,
        tag: u64,
        moves: Vec<(i32, i32, i32)>,
    },
    PressSnapshot {
        epoch: u32,
        tick: u64,
        x: i32,
        y: i32,
    },
}

/// 后台线程是否已经拿到跨进程 Shell 视图（IFolderView2）。
/// 未就绪时主程序把真实图标移动交给 explorer 内的 dock DLL 进程内完成（见 `dock::bulk_submit`），
/// 不再等启动早期可能被拖住十几秒的 `CoCreateInstance(ShellWindows)`。
static VIEW_READY: AtomicBool = AtomicBool::new(false);
/// 当前桌面连接代次（与 platform::desk_io::SYNC_EPOCH 同步）：旧代次线程迟到的视图就绪不能作数
static CURRENT_IO_EPOCH: AtomicU32 = AtomicU32::new(0);

pub(crate) fn io_view_ready() -> bool {
    VIEW_READY.load(Ordering::Acquire)
}

static IO_TX: OnceLock<Mutex<Option<mpsc::Sender<DeskJob>>>> = OnceLock::new();
static IO_REPLIES: Mutex<VecDeque<DeskReply>> = Mutex::new(VecDeque::new());
static IO_WAKE_HWND: AtomicIsize = AtomicIsize::new(0);
static IO_WAKE_MSG: AtomicU32 = AtomicU32::new(0);

fn io_push_reply(reply: DeskReply) {
    if let Ok(mut q) = IO_REPLIES.lock() {
        q.push_back(reply);
    }
    let hwnd = IO_WAKE_HWND.load(Ordering::Relaxed);
    let msg = IO_WAKE_MSG.load(Ordering::Relaxed);
    if hwnd != 0 && msg != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(hwnd as *mut c_void)), msg, WPARAM(0), LPARAM(0));
        }
    }
}

fn io_send(job: DeskJob) -> bool {
    let Some(cell) = IO_TX.get() else { return false };
    let Ok(guard) = cell.lock() else { return false };
    match guard.as_ref() {
        Some(tx) => tx.send(job).is_ok(),
        None => false,
    }
}

/// 启动（或复用）后台桌面 I/O 线程，并把桌面连接切到 `link`（旧连接与在途任务作废）
pub(crate) fn io_start(epoch: u32, link: DeskLink, wake_hwnd: isize, wake_msg: u32) {
    IO_WAKE_HWND.store(wake_hwnd, Ordering::Relaxed);
    IO_WAKE_MSG.store(wake_msg, Ordering::Relaxed);
    CURRENT_IO_EPOCH.store(epoch, Ordering::Release);
    VIEW_READY.store(false, Ordering::Release);
    let cell = IO_TX.get_or_init(|| Mutex::new(None));
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        let (tx, rx) = mpsc::channel::<DeskJob>();
        let spawned = std::thread::Builder::new()
            .name("corral-desk-io".into())
            .spawn(move || io_thread(rx))
            .is_ok();
        if spawned {
            *guard = Some(tx);
        }
    }
    if let Some(tx) = guard.as_ref() {
        let _ = tx.send(DeskJob::Reset(link, epoch));
    }
}

/// 后台线程是否已启动
pub(crate) fn io_active() -> bool {
    IO_TX
        .get()
        .map(|c| c.lock().map(|g| g.is_some()).unwrap_or(false))
        .unwrap_or(false)
}

/// 清空主线程尚未取走的回执（重连时丢弃旧连接的残留结果）
pub(crate) fn io_drop_replies() {
    if let Ok(mut q) = IO_REPLIES.lock() {
        q.clear();
    }
}

/// 取走后台线程产生的全部回执
pub(crate) fn io_take_replies() -> Vec<DeskReply> {
    match IO_REPLIES.lock() {
        Ok(mut q) => q.drain(..).collect(),
        Err(_) => Vec::new(),
    }
}

/// 把一批图标移动交给后台线程提交（FIFO，完成后回 MovesDone）
pub(crate) fn io_apply_moves(epoch: u32, tag: u64, moves: Vec<(i32, i32, i32)>) -> bool {
    io_send(DeskJob::Moves { epoch, tag, moves })
}

/// 请求后台线程读回全部桌面图标（并顺带关掉桌面自动排列 / 对齐网格标志）
pub(crate) fn io_read_all(epoch: u32, seq: u64, saved_flags: u32) -> bool {
    io_send(DeskJob::ReadAll { epoch, seq, saved_flags })
}

/// 请求后台线程做一次轻量轮询预检
pub(crate) fn io_probe(
    epoch: u32,
    seq: u64,
    known_len: usize,
    immediate: bool,
    force_full: bool,
    owned: Vec<(i32, i32, i32)>,
) -> bool {
    io_send(DeskJob::Probe { epoch, seq, known_len, immediate, force_full, owned })
}

/// 请求后台线程抓一次图标按下快照（LVM_HITTEST + 文本 + 当前选中集合）
pub(crate) fn io_press_snapshot(epoch: u32, tick: u64, x: i32, y: i32) -> bool {
    io_send(DeskJob::PressSnapshot { epoch, tick, x, y })
}

/// 后台线程自己的 explorer 连接：独立进程句柄、远程缓冲与 STA Shell 视图接口。
/// 只在 I/O 线程内部使用；阻塞（COM / SendMessageTimeout）都发生在这里，绝不占主线程。
struct IoConn {
    lv: HWND,
    proc_handle: HANDLE,
    remote: *mut c_void,
    lv_origin: (i32, i32),
    view: Option<ShellView>,
}

impl Drop for IoConn {
    fn drop(&mut self) {
        unsafe {
            let _ = VirtualFreeEx(self.proc_handle, self.remote, 0, MEM_RELEASE);
            let _ = CloseHandle(self.proc_handle);
        }
    }
}

impl IoConn {
    fn open(link: DeskLink) -> Option<IoConn> {
        unsafe {
            let lv = HWND(link.lv as *mut c_void);
            if lv.0.is_null() {
                return None;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(lv, Some(&mut pid));
            if pid == 0 {
                return None;
            }
            let proc_handle = OpenProcess(
                PROCESS_VM_OPERATION | PROCESS_VM_READ | PROCESS_VM_WRITE | PROCESS_QUERY_INFORMATION,
                false,
                pid,
            )
            .ok()?;
            let remote = VirtualAllocEx(
                proc_handle,
                None,
                REMOTE_SIZE,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            );
            if remote.is_null() {
                let _ = CloseHandle(proc_handle);
                return None;
            }
            // 不在这里打开 Shell 视图：开机登录早期 explorer 的 UI 线程很忙，跨进程
            // CoCreateInstance(ShellWindows) 可能被卡十几秒；先建立 LVM 通道读图标，
            // 视图改由 io_thread 在首轮读取回执之后（不阻塞初始同步）再建立。
            Some(IoConn { lv, proc_handle, remote, lv_origin: link.lv_origin, view: None })
        }
    }

    fn icon_count(&self) -> Option<usize> {
        send_timeout_for(self.lv, LVM_GETITEMCOUNT, WPARAM(0), LPARAM(0), SEND_TIMEOUT_MS)
            .map(|v| v as usize)
    }

    /// 桌面图标是否正处于内联重命名编辑（新建文件夹 / F2）：`LVM_GETEDITCONTROL` 在非编辑态
    /// 可能返回一个并非窗口的句柄，所以必须用 `IsWindow` 确认编辑框真实存在。
    fn is_editing(&self) -> bool {
        match send_timeout_for(self.lv, LVM_GETEDITCONTROL, WPARAM(0), LPARAM(0), PROBE_TIMEOUT_MS) {
            Some(h) if h != 0 => unsafe { IsWindow(Some(HWND(h as *mut c_void))).as_bool() },
            _ => false,
        }
    }

    unsafe fn lvm_position(&self, index: i32) -> Option<(i32, i32)> {
        unsafe {
            let pt_ptr = (self.remote as *mut u8).add(OFF_POINT);
            let ok = send_timeout_for(
                self.lv,
                LVM_GETITEMPOSITION,
                WPARAM(index as usize),
                LPARAM(pt_ptr as isize),
                SEND_TIMEOUT_MS,
            )?;
            if ok == 0 {
                return None;
            }
            let mut pt = POINT::default();
            ReadProcessMemory(
                self.proc_handle,
                pt_ptr as *const c_void,
                &mut pt as *mut POINT as *mut c_void,
                size_of::<POINT>(),
                None,
            )
            .ok()?;
            Some((pt.x, pt.y))
        }
    }

    /// 单个图标屏幕坐标：统一走 LVM（视图接口自己也要逐项 GetItemPosition，没有优势，
    /// 且视图可能在启动早期尚未建立）
    fn position(&self, index: i32) -> Option<(i32, i32)> {
        let (x, y) = unsafe { self.lvm_position(index)? };
        Some((x + self.lv_origin.0, y + self.lv_origin.1))
    }

    unsafe fn read_icons(&self, with_lvm: bool) -> Option<Vec<IconInfo>> {
        unsafe {
            let count = send_timeout_for(
                self.lv,
                LVM_GETITEMCOUNT,
                WPARAM(0),
                LPARAM(0),
                SEND_TIMEOUT_MS,
            )? as i32;
            let item_ptr = (self.remote as *mut u8).add(OFF_ITEM);
            let text_ptr = (self.remote as *mut u8).add(OFF_TEXT);
            let mut out = Vec::with_capacity(count.max(0) as usize);
            for i in 0..count {
                let item = LvItemW {
                    mask: LVIF_TEXT,
                    i_item: i,
                    i_sub_item: 0,
                    state: 0,
                    state_mask: 0,
                    psz_text: text_ptr as *mut u16,
                    cch_text_max: 260,
                    i_image: 0,
                    l_param: 0,
                    i_indent: 0,
                    i_group_id: 0,
                    c_groups: 0,
                    psz_columns: std::ptr::null(),
                    c_columns: 0,
                    pu_columns: std::ptr::null(),
                    pi_col_fmt: std::ptr::null(),
                    i_group: 0,
                };
                if WriteProcessMemory(
                    self.proc_handle,
                    item_ptr as *const c_void,
                    &item as *const LvItemW as *const c_void,
                    size_of::<LvItemW>(),
                    None,
                )
                .is_err()
                {
                    return None;
                }
                send_timeout_for(
                    self.lv,
                    LVM_GETITEMTEXTW,
                    WPARAM(i as usize),
                    LPARAM(item_ptr as isize),
                    SEND_TIMEOUT_MS,
                )?;
                let mut buf = [0u16; 260];
                if ReadProcessMemory(
                    self.proc_handle,
                    text_ptr as *const c_void,
                    buf.as_mut_ptr() as *mut c_void,
                    buf.len() * 2,
                    None,
                )
                .is_err()
                {
                    return None;
                }
                let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                let name = String::from_utf16_lossy(&buf[..len]);
                if name.is_empty() {
                    return None;
                }
                let (x, y) = self.lvm_position(i)?;
                let lvm = with_lvm.then_some((x, y));
                out.push(IconInfo { index: i, name, x, y, lvm });
            }
            Some(out)
        }
    }

    unsafe fn item_text(&self, index: i32) -> Option<String> {
        unsafe {
            let item_ptr = (self.remote as *mut u8).add(OFF_ITEM);
            let text_ptr = (self.remote as *mut u8).add(OFF_TEXT);
            let item = LvItemW {
                mask: LVIF_TEXT,
                i_item: index,
                i_sub_item: 0,
                state: 0,
                state_mask: 0,
                psz_text: text_ptr as *mut u16,
                cch_text_max: 260,
                i_image: 0,
                l_param: 0,
                i_indent: 0,
                i_group_id: 0,
                c_groups: 0,
                psz_columns: std::ptr::null(),
                c_columns: 0,
                pu_columns: std::ptr::null(),
                pi_col_fmt: std::ptr::null(),
                i_group: 0,
            };
            if WriteProcessMemory(
                self.proc_handle,
                item_ptr as *const c_void,
                &item as *const LvItemW as *const c_void,
                size_of::<LvItemW>(),
                None,
            )
            .is_err()
            {
                return None;
            }
            send_timeout_for(
                self.lv,
                LVM_GETITEMTEXTW,
                WPARAM(index as usize),
                LPARAM(item_ptr as isize),
                SEND_TIMEOUT_MS,
            )?;
            let mut buf = [0u16; 260];
            if ReadProcessMemory(
                self.proc_handle,
                text_ptr as *const c_void,
                buf.as_mut_ptr() as *mut c_void,
                buf.len() * 2,
                None,
            )
            .is_err()
            {
                return None;
            }
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            let name = String::from_utf16_lossy(&buf[..len]);
            (!name.is_empty()).then_some(name)
        }
    }

    unsafe fn hit_index(&self, sx: i32, sy: i32) -> Option<i32> {
        unsafe {
            let info = LvHitTestInfo {
                pt: POINT {
                    x: sx - self.lv_origin.0,
                    y: sy - self.lv_origin.1,
                },
                ..Default::default()
            };
            let ptr = (self.remote as *mut u8).add(OFF_POINT);
            if WriteProcessMemory(
                self.proc_handle,
                ptr as *const c_void,
                &info as *const LvHitTestInfo as *const c_void,
                size_of::<LvHitTestInfo>(),
                None,
            )
            .is_err()
            {
                return None;
            }
            let r = send_timeout_for(
                self.lv,
                LVM_HITTEST,
                WPARAM(0),
                LPARAM(ptr as isize),
                SEND_TIMEOUT_MS,
            )? as i32;
            (r >= 0).then_some(r)
        }
    }

    unsafe fn icon_name_at(&self, sx: i32, sy: i32) -> Option<String> {
        unsafe {
            let idx = self.hit_index(sx, sy)?;
            self.item_text(idx)
        }
    }

    unsafe fn selected_icon_names(&self) -> Vec<String> {
        unsafe {
            let Some(count) = send_timeout_for(
                self.lv,
                LVM_GETSELECTEDCOUNT,
                WPARAM(0),
                LPARAM(0),
                SEND_TIMEOUT_MS,
            ) else {
                return Vec::new();
            };
            if count == 0 {
                return Vec::new();
            }
            let mut out = Vec::new();
            let mut idx = match send_timeout_for(
                self.lv,
                LVM_GETNEXTITEM,
                WPARAM(usize::MAX),
                LPARAM(LVNI_SELECTED),
                SEND_TIMEOUT_MS,
            ) {
                Some(v) => v as i32,
                None => return out,
            };
            while idx >= 0 && out.len() < 64 {
                if let Some(name) = self.item_text(idx)
                    && !out.contains(&name)
                {
                    out.push(name);
                }
                let next = match send_timeout_for(
                    self.lv,
                    LVM_GETNEXTITEM,
                    WPARAM(idx as usize),
                    LPARAM(LVNI_SELECTED),
                    SEND_TIMEOUT_MS,
                ) {
                    Some(v) => v as i32,
                    None => break,
                };
                if next == idx {
                    break;
                }
                idx = next;
            }
            out
        }
    }

    unsafe fn apply_moves(&self, moves: &[(i32, i32, i32)]) {
        if moves.is_empty() {
            return;
        }
        if let Some(v) = self.view.as_ref() {
            let local: Vec<(i32, i32, i32)> = moves
                .iter()
                .map(|&(idx, sx, sy)| (idx, sx - self.lv_origin.0, sy - self.lv_origin.1))
                .collect();
            unsafe { v.apply(&local) };
            return;
        }
        for &(index, sx, sy) in moves {
            let lx = sx - self.lv_origin.0;
            let ly = sy - self.lv_origin.1;
            let lparam = ((ly as u16 as isize) << 16) | (lx as u16 as isize);
            let _ = send_timeout_for(
                self.lv,
                LVM_SETITEMPOSITION,
                WPARAM(index as usize),
                LPARAM(lparam),
                SEND_TIMEOUT_MS,
            );
        }
    }

}

fn io_thread(rx: mpsc::Receiver<DeskJob>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let mut link: Option<DeskLink> = None;
    let mut conn: Option<IoConn> = None;
    while let Ok(job) = rx.recv() {
        match job {
            DeskJob::Reset(l, epoch) => {
                // 旧 explorer 连接作废：释放旧句柄重新连接，旧任务的结果由主线程按 epoch 丢弃
                CURRENT_IO_EPOCH.store(epoch, Ordering::Release);
                VIEW_READY.store(false, Ordering::Release);
                drop(conn.take());
                link = Some(l);
                conn = IoConn::open(l);
            }
            DeskJob::Probe { epoch, seq, known_len, immediate, force_full, owned } => {
                if conn.is_none()
                    && let Some(l) = link
                {
                    conn = IoConn::open(l);
                }
                let (need, editing) = match conn.as_ref() {
                    Some(c) if c.is_editing() => (false, true),
                    Some(c) => match c.icon_count() {
                        None => (false, false),
                        Some(count) => {
                            let need = if count != known_len {
                                true
                            } else if force_full || immediate {
                                true
                            } else {
                                let mut dev = false;
                                for &(idx, ex, ey) in &owned {
                                    match c.position(idx) {
                                        Some((px, py)) => {
                                            if (px - ex).abs() > 2 || (py - ey).abs() > 2 {
                                                dev = true;
                                                break;
                                            }
                                        }
                                        None => {
                                            dev = true;
                                            break;
                                        }
                                    }
                                }
                                dev
                            };
                            (need, false)
                        }
                    },
                    None => (false, false),
                };
                io_push_reply(DeskReply::Probe { epoch, seq, need, editing });
            }
            DeskJob::ReadAll { epoch, seq, saved_flags } => {
                if conn.is_none()
                    && let Some(l) = link
                {
                    conn = IoConn::open(l);
                }
                // 先把本轮图标快照回执出去：后面的 Shell 视图建立可能阻塞很久，不能让初始
                // 同步等它（图标位置在这期间由 explorer 内的 dock DLL 进程内落位）
                let (icons, flags) = match conn.as_ref() {
                    Some(c) => unsafe {
                        let flags = c.view.as_ref().map(|v| v.ensure_free_positioning(saved_flags));
                        let icons = c.read_icons(false);
                        (icons, flags)
                    },
                    None => (None, None),
                };
                io_push_reply(DeskReply::ReadAll { epoch, seq, icons, flags });
                // 首轮读取后（或此前打开失败时）再补拿 Shell 视图：成功后立刻关闭自动排列 /
                // 对齐网格，并把原始标志回执给主线程持久化
                if let Some(c) = conn.as_mut()
                    && c.view.is_none()
                {
                    // 测试用环境变量：模拟「开机早期跨进程 COM 被拖住」，验证进程内批量移动路径
                    if let Some(ms) = std::env::var("CORRAL_TEST_VIEW_DELAY_MS")
                        .ok()
                        .and_then(|v| v.trim().parse::<u64>().ok())
                    {
                        std::thread::sleep(std::time::Duration::from_millis(ms));
                    }
                    let t0 = std::time::Instant::now();
                    let opened = unsafe {
                        ShellView::open().ok().map(|v| {
                            let res = v.ensure_free_positioning(saved_flags);
                            (v, res)
                        })
                    };
                    if let Some((v, (orig, ok))) = opened {
                        c.view = Some(v);
                        if CURRENT_IO_EPOCH.load(Ordering::Acquire) == epoch {
                            VIEW_READY.store(true, Ordering::Release);
                        }
                        crate::log_info!(
                            "后台 Shell 视图接口已就绪（等待 {}ms）",
                            t0.elapsed().as_millis()
                        );
                        io_push_reply(DeskReply::ViewFlags { epoch, orig, ok });
                    }
                }
            }
            DeskJob::Moves { epoch, tag, moves } => {
                if let Some(c) = conn.as_ref() {
                    unsafe { c.apply_moves(&moves) };
                }
                io_push_reply(DeskReply::MovesDone { epoch, tag });
            }
            DeskJob::PressSnapshot { epoch, tick, x, y } => {
                let (name, selected, ok) = match conn.as_ref() {
                    Some(c) => unsafe { (c.icon_name_at(x, y), c.selected_icon_names(), true) },
                    None => (None, Vec::new(), false),
                };
                io_push_reply(DeskReply::PressSnapshot { epoch, tick, name, selected, ok });
            }
        }
    }
}
