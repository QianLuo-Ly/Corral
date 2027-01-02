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

/// 后台线程自己的 explorer 连接：LVM 通道（独立进程句柄 / 远程缓冲）+ STA Shell 视图接口。
/// 只在 I/O 线程内部使用；阻塞（COM / SendMessageTimeout）都发生在这里，绝不占主线程。
struct IoConn {
    channel: LvmChannel,
    view: Option<ShellView>,
}

impl IoConn {
    fn open(link: DeskLink) -> Option<IoConn> {
        let lv = HWND(link.lv as *mut c_void);
        let channel = LvmChannel::open(lv, link.lv_origin)?;
        // 不在这里打开 Shell 视图：开机登录早期 explorer 的 UI 线程很忙，跨进程
        // CoCreateInstance(ShellWindows) 可能被卡十几秒；先建立 LVM 通道读图标，
        // 视图改由 io_thread 在首轮读取回执之后（不阻塞初始同步）再建立。
        Some(IoConn { channel, view: None })
    }

    fn icon_count(&self) -> Option<usize> {
        self.channel.icon_count(SEND_TIMEOUT_MS)
    }

    fn is_editing(&self) -> bool {
        self.channel.is_editing()
    }

    /// 单个图标屏幕坐标：统一走 LVM（视图接口自己也要逐项 GetItemPosition，没有优势，
    /// 且视图可能在启动早期尚未建立）
    fn position(&self, index: i32) -> Option<(i32, i32)> {
        let p = unsafe { self.channel.lvm_position(index, SEND_TIMEOUT_MS)? };
        Some(self.channel.to_screen(p))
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
                            let need = if count != known_len || force_full || immediate {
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
                        let icons = c.channel.read_icons(false, SEND_TIMEOUT_MS, None);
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
                    unsafe { c.channel.apply_moves(&moves, c.view.as_ref()) };
                }
                io_push_reply(DeskReply::MovesDone { epoch, tag });
            }
            DeskJob::PressSnapshot { epoch, tick, x, y } => {
                let (name, selected, ok) = match conn.as_ref() {
                    Some(c) => unsafe {
                        (c.channel.icon_name_at(x, y), c.channel.selected_icon_names(), true)
                    },
                    None => (None, Vec::new(), false),
                };
                io_push_reply(DeskReply::PressSnapshot { epoch, tick, name, selected, ok });
            }
        }
    }
}
