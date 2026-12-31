//! 桌面图标同步：把归属图标摆到围栏格子、拖动围栏时钉子跟随、还原桌面位置。

use super::*;

/// 同目标图标移动提交后的宽限期（毫秒）：Explorer 的移动补间还没走完时不要重复提交
const MOVE_GRACE_MS: u64 = 900;
/// 自由图标提交目标位置后，真实位置被回滚时的最大重新提交次数；超过后认领真实位置
const FREE_MOVE_MAX_RETRIES: u8 = 3;
/// 周期兜底全量复核的最小间隔（毫秒）：按时间节流而不是拍数。右键后的快速警戒窗口
/// 每 120ms 一拍，按拍数（每 4 拍）会变成每 0.48s 全量跨进程读一次整桌图标，
/// 把 explorer UI 线程打满导致桌面整体发卡；
/// 兜底复核只需要覆盖 Shell 复位 / 改名这类低频变化，6s 足够。
const FULL_POLL_INTERVAL_MS: u64 = 6000;
/// 新自由图标观察窗口内两次全量复核的最小间隔（毫秒）：新建文件夹会立刻进入
/// 重命名编辑，用户敲完名字几乎不会再收到桌面事件；改名结束现由预检的编辑态翻转 /
/// 改名通知立即触发全量同步，这里作为事件全丢时的兜底，保留 0.3s 节流避免连续多次
/// 全量跨进程读取压住 explorer。
const FREE_WATCH_INTERVAL_MS: u64 = 300;
/// 新自由图标出现后最多再做几次全量复核（捕捉改名 / 再次变化）
const FREE_WATCH_TICKS: u8 = 2;
/// 新自由图标插入后的观察窗口（毫秒）：桌面「新建文件夹」插入项后会紧接着进入内联重命名，
/// 命名框按 Explorer 里的原始位置放置——这一小段时间内先不归位，确认不在编辑（或超时）再排
const FREE_NEW_SETTLE_MS: u64 = 200;
/// 拖到回收站后等待 Explorer 完成删除的最长时间（毫秒）：期间该图标不吸附、不被拉回围栏、
/// 不参与补位；删除完成后随缺失清理消失，超时仍存在则视为删除被取消，恢复成普通图标处理
const RECYCLE_HOLD_MS: u64 = 4000;

/// 把一次拖放要提交的图标移动拆成两组：
/// - `slides`：需要滑行补间的（从桌面当前位置滑到目标格）；
/// - `direct`：直接落位提交的（溢出隐藏行的停放点不做滑行，以及实际位置缺失/已到位的保守项）。
///
/// `stagger=true` 用于桌面增删事件引起的围栏内压缩（无拖放）：按目标行从上到下错峰起步、
/// 用 ease-in-out-cubic 并按位移微调时长，和自由图标的自动补位波浪保持同一套观感；
/// 拖放落位仍用 180ms ease-out-cubic 即时起步，保持原有跟手节奏。
///
/// 关键：即使有图标在滑行，直接落位的那部分也必须立刻提交，不能跟着补间一起丢到下一拍轮询。
fn split_slide_moves(
    moves: &[(i32, i32, i32)],
    actual: &[(i32, String, i32, i32)],
    is_park: impl Fn(i32, i32) -> bool,
    now: Instant,
    stagger: bool,
) -> (Vec<SlideItem>, Vec<(i32, i32, i32)>) {
    let mut slides: Vec<SlideItem> = Vec::new();
    let mut direct: Vec<(i32, i32, i32)> = Vec::new();
    for &(idx, hx, hy) in moves {
        // 停放点在围栏左上角：直接从桌面当前位置提交，不做滑行补间（从桌面滑到角落很怪）
        if is_park(hx, hy) {
            direct.push((idx, hx, hy));
            continue;
        }
        match actual.iter().find(|(i, _, _, _)| *i == idx) {
            Some(&(_, _, ax, ay)) if (ax - hx).abs() > 2 || (ay - hy).abs() > 2 => {
                slides.push(SlideItem {
                    idx,
                    from: (ax, ay),
                    to: (hx, hy),
                    start: now,
                    ms: SLIDE_MS,
                    ease: Ease::Cubic,
                });
            }
            _ => direct.push((idx, hx, hy)),
        }
    }
    if stagger && !slides.is_empty() {
        // 目标行越靠上越先动，形成自上而下依次滑动的波浪；跨格大跳只错峰两步并略加时长
        slides.sort_by_key(|s| (s.to.1, s.to.0));
        for (k, s) in slides.iter_mut().enumerate() {
            let dist = (((s.to.0 - s.from.0) as f64).powi(2) + ((s.to.1 - s.from.1) as f64).powi(2)).sqrt();
            let steps = auto_sort_steps(k, dist, 240.0);
            s.start = now + std::time::Duration::from_millis(steps as u64 * AUTO_SORT_STAGGER_MS);
            s.ms = auto_sort_ms(dist);
            s.ease = Ease::InOutCubic;
        }
    }
    (slides, direct)
}

/// 清理桌面已不存在的归属图标。
/// - `actual` 为空（Explorer 刷新 / 重建桌面视图瞬间偶发读到 0 项）直接跳过，绝不清归属；
/// - 某颗图标这一拍没读到先记入 `pending` 保留归属，连续两拍都缺失才真正移除；
/// - 重新读到则从 `pending` 移出。返回是否真的移除了图标。
fn prune_missing_icons(
    fences: &mut [FenceConfig],
    actual: &[(i32, String, i32, i32)],
    pending: &mut HashSet<String>,
) -> bool {
    if actual.is_empty() {
        pending.clear();
        return false;
    }
    // 桌面图标名单建哈希集合：归属图标再多也只查一次，不再对每个图标线性扫一遍 actual
    let present: HashSet<&str> = actual.iter().map(|(_, name, _, _)| name.as_str()).collect();
    let mut still_pending = HashSet::new();
    let mut changed = false;
    for f in fences.iter_mut() {
        let before = f.icons.len();
        f.icons.retain(|n| {
            if present.contains(n.as_str()) {
                return true;
            }
            if pending.contains(n) {
                return false;
            }
            still_pending.insert(n.clone());
            true
        });
        if f.icons.len() != before {
            changed = true;
        }
    }
    *pending = still_pending;
    changed
}

/// 按最新桌面快照更新「拖向回收站等待删除」名单。返回是否应当触发自由图标补位
/// （等待超时但图标仍在桌面 = 删除被取消 / 失败，需要把它放回普通流程重排）。
/// - 名字已不在桌面：删除完成（或已改名），直接移除；
/// - 超时仍在桌面：移除并返回 true；
/// - `actual` 为空快照（Explorer 刷新 / 重建视图瞬间偶发读到 0 项）：不能据此认定删除完成或取消，
///   但已到期的等待项必须清掉，否则 `recycling_due` 永远为真、预检会每拍强制全量同步。
fn update_recycling(
    recycling: &mut HashMap<String, Instant>,
    actual: &[(i32, String, i32, i32)],
    now: Instant,
) -> bool {
    if recycling.is_empty() {
        return false;
    }
    if actual.is_empty() {
        recycling.retain(|_, until| now < *until);
        return false;
    }
    let mut cancelled = false;
    recycling.retain(|name, until| {
        if !actual.iter().any(|(_, n, _, _)| n == name) {
            return false;
        }
        if now >= *until {
            cancelled = true;
            return false;
        }
        true
    });
    cancelled
}

/// 识别「围栏内图标被 Explorer 原地改名」：某个归属图标名从桌面消失，同时出现一个
/// 之前不在预期名单里的新名字，且它仍是同一个 ListView 项（索引一致）、屏幕位置仍在
/// 旧名期望格附近（±4px）。返回 (旧名, 新名) 对。
/// 只在普通同步（非拖放落位 / 非预认领）调用，拖放改归属按原逻辑处理。
fn detect_owned_renames(
    fences: &[FenceConfig],
    old_indices: &HashMap<String, i32>,
    expected: &HashMap<String, (i32, i32)>,
    actual: &[(i32, String, i32, i32)],
) -> Vec<(String, String)> {
    let present: HashSet<&str> = actual.iter().map(|(_, n, _, _)| n.as_str()).collect();
    let owned: HashSet<&str> =
        fences.iter().flat_map(|f| f.icons.iter().map(String::as_str)).collect();
    // 候选：桌面上新出现的未归属名字（上一拍 expected 里没有它，排除原本就存在的自由图标）
    let mut candidates: Vec<(i32, &str, i32, i32)> = actual
        .iter()
        .filter(|(_, n, _, _)| !owned.contains(n.as_str()) && !expected.contains_key(n.as_str()))
        .map(|(idx, n, x, y)| (*idx, n.as_str(), *x, *y))
        .collect();
    let mut out = Vec::new();
    for old in owned {
        if present.contains(old) {
            continue;
        }
        let Some(&old_idx) = old_indices.get(old) else { continue };
        let Some(&(ex, ey)) = expected.get(old) else { continue };
        if let Some(pos) = candidates.iter().position(|(idx, _, x, y)| {
            *idx == old_idx && (*x - ex).abs() <= 4 && (*y - ey).abs() <= 4
        }) {
            let (_, new_name, _, _) = candidates.remove(pos);
            out.push((old.to_string(), new_name.to_string()));
        }
    }
    out
}

/// 本轮 moves 是否走 180ms pins 滑行补间，而不是瞬间提交真实位置。
/// 拖放落位与桌面图标增删（回收站 / 新建 / 粘贴）引发的补位都要补间；
/// 启动接管、Explorer 原生排序、还原 / 重连等仍保持瞬移，避免与系统补间打架。
fn should_slide(
    initial: bool,
    from_drop: bool,
    from_desk_change: bool,
    external_sort: bool,
    hook_ready: bool,
) -> bool {
    !initial && !external_sort && (from_drop || from_desk_change) && hook_ready
}

impl App {
    /// 判断这次同步是否撞上 Explorer 原生「排序方式」：
    /// 排序会把全部图标（含归属图标）一起重排，过半归属图标同时偏离期望位置且不在移动宽限期内。
    /// 仅在轮询 / 右键排序后的快速检测窗口启用，拖动围栏松手 / 拖放落位等主动同步不会误判。
    fn external_sort_detected(&self, actual: &[(i32, String, i32, i32)]) -> bool {
        if !self.detect_external_sort || self.drag.is_some() || self.sliding() {
            return false;
        }
        let owned: HashSet<&str> = self
            .cfg
            .fences
            .iter()
            .flat_map(|f| f.icons.iter().map(String::as_str))
            .collect();
        let mut total = 0usize;
        let mut displaced = 0usize;
        for (_, name, x, y) in actual {
            if !owned.contains(name.as_str()) {
                continue;
            }
            let Some(&(ex, ey)) = self.expected.get(name.as_str()) else {
                continue;
            };
            total += 1;
            if (x - ex).abs() <= 2 && (y - ey).abs() <= 2 {
                continue;
            }
            let grace = self
                .move_pending
                .get(name)
                .map(|&((tx, ty), t)| {
                    (tx, ty) == (ex, ey) && t.elapsed().as_millis() < MOVE_GRACE_MS as u128
                })
                .unwrap_or(false);
            if !grace {
                displaced += 1;
            }
        }
        displaced >= 2 && displaced * 2 >= total
    }

    /// 把真实桌面图标与围栏布局对齐。返回 (需要重绘/改尺寸的围栏 id, 配置是否变化)
    /// drop 只在用户把桌面图标拖放结束时传入：(按下时锁定的图标名, 松手屏幕坐标)。
    /// 1500ms 轮询传 None，只允许重排，不允许修改归属。
    ///
    /// 图标始终是 Explorer 的**真实项**，归属围栏的图标被摆到围栏展开态的
    /// 真实桌面坐标上且固定不动。卷帘靠裁剪 SysListView32 的绘制区域隐藏图标，绝不把图标
    /// 搬到屏幕外、也绝不由面板自绘 —— 这样图标与面板动画天然同帧，不受 Explorer 补间影响。
    /// 归属判定：被拖图标在按下那一刻就已锁定。
    pub fn sync_icons(
        &mut self,
        initial: bool,
        drop: Option<IconDrop>,
    ) -> (Vec<u32>, bool) {
        // 同步路径只用于启动 / 退出 / 重连桌面（此时未装钩子或本来就在收尾）：
        // 正常运行时的同步全部走后台 I/O 线程（读回结果后调用 apply_sync_icons）
        let Some(d) = self.desk.as_ref() else { return (Vec::new(), false) };
        let saved = self.cfg.desktop_folder_flags.unwrap_or(0);
        let flags = d.ensure_free_positioning(saved);
        let icons = d.read_icons();
        self.apply_sync_icons(initial, drop, icons, Some(flags))
    }

    /// 同步应用阶段：桌面图标快照与视图标志结果由调用方提供（运行时来自后台 I/O 线程，
    /// 启动 / 退出走 `sync_icons`）。这里只做内存计算与移动提交，绝不跨进程读 explorer。
    pub fn apply_sync_icons(
        &mut self,
        initial: bool,
        drop: Option<IconDrop>,
        icons: Option<Vec<crate::desktop::IconInfo>>,
        flags: Option<(u32, bool)>,
    ) -> (Vec<u32>, bool) {
        self.drop_watch_settled = false;
        let mut changed = initial;
        // 松手瞬间乐观预认领的图标（见 preclaim_drop）：归属已经在内存里，本次同步视为已改变并保存
        let preclaimed = std::mem::take(&mut self.preclaimed);
        if !preclaimed.is_empty() {
            changed = true;
        }
        // 消费「桌面增删事件触发的补位动画」标记：只作用于这一次同步，不污染后续轮询
        let animate = self.animate_rearrange;
        self.animate_rearrange = false;
        // 回收站等待登记（即使本拍读回失败 / 桌面暂时断开，也不能把「拖入回收站」丢掉）
        self.register_recycle_watch(drop.as_ref());
        // （旧图标位置快照在下方重建 icon_screen 时用 swap 换出，见 `last_icon_screen`）
        // 拖放后的图标滑动补间还在跑（极快的连续拖放 / 其他同步触发）：先落定上一段动画，
        // 再按最新桌面状态继续同步，不能直接跳过这次同步（会丢掉新的归属变更）
        if !initial && self.sliding() {
            self.finish_slides();
        }
        // 提交真实图标位置时绝不能残留换行补间，否则下一帧 pins 会把图标又拉回插值位置
        self.stop_reflows();
        // 拖放落位优先：自由图标自动整理补间若还在跑，先取消（只撤绘制定位，真实位置没动过），
        // 否则它稍后收尾提交时会把刚落位的图标又按旧目标格搬走
        if drop.is_some() && !self.avoid.is_empty() {
            self.cancel_free_avoidance();
        }
        // 用户在桌面上重新打开了「自动排列图标 / 对齐网格」也要及时关掉，否则图标摆不动；
        // 原始标志持久化到配置里，崩溃/强杀后下次启动仍能还原（读取/设置由 I/O 线程完成）
        let saved = self.cfg.desktop_folder_flags.unwrap_or(0);
        if let Some((orig, _ok)) = flags
            && orig != saved
        {
            self.cfg.desktop_folder_flags = (orig != 0).then_some(orig);
            changed = true;
        }
        let Some(lv_o) = self.desk.as_ref().map(|d| d.lv_origin) else {
            // 桌面连接没了：避让钉子没有目标坐标系，必须撤掉；乐观预认领留到下次成功同步
            self.preclaimed = preclaimed;
            self.cancel_free_avoidance();
            return (Vec::new(), changed);
        };
        // 跨进程读取超时/失败：跳过本轮同步（不能当成桌面没图标去清归属）；
        // 若刚才修正了桌面标志持久化仍需落盘，避免这次变化丢掉
        let Some(icons) = icons else {
            // 预认领已改过归属，这次没读回结果不能当成已经同步过，留给下一拍继续消费
            self.preclaimed = preclaimed;
            // 避让补间可能正被拖动松手后的本轮同步接管（动画定时器已被收尾流程停掉）：
            // 读回失败也必须让定时器继续跑，否则 avoid 永远非空、轮询被 busy 永久挡住
            if !self.avoid.is_empty()
                && let Some(hook) = self.on_need_anim_timer
            {
                hook();
            }
            if changed {
                self.save();
            }
            return (Vec::new(), changed);
        };
        // 记下这次全量读取完成（应用）的时刻：兜底复核 / 新图标观察窗口都按它做时间节流
        self.last_full_sync = Some(Instant::now());
        let actual: Vec<(i32, String, i32, i32)> = icons
            .into_iter()
            .map(|i| (i.index, i.name, i.x + lv_o.0, i.y + lv_o.1))
            .collect();
        // 拖向回收站等待删除的名单：删除完成（名字已不在桌面）即移除；超时仍在桌面视为删除被取消 /
        // 失败，放回普通图标流程并触发自由图标补位；空快照不误判取消但会清掉已到期的项
        if update_recycling(&mut self.recycling, &actual, Instant::now()) {
            self.reflow_free_on_sync = true;
        }
        let external_sort = self.external_sort_detected(&actual);
        self.external_sort_handled = external_sort;
        // 归属是否与上一拍不同（图标消失 / 拖放改归属 / 围栏内调整顺序 / 围栏内图标改名）：
        // 变化后设置了自动排序的围栏需要立刻重排
        let mut ownership_changed = false;
        // 围栏内图标被 Explorer 原地改名（F2）：名字变了但仍是同一个 ListView 项、仍在同一格。
        // 必须在清理缺失图标之前把归属改名接过来，否则旧名两拍后被当成删除、
        // 新名被当成新自由图标，图标会被踢出围栏。
        if !initial
            && drop.is_none()
            && preclaimed.is_empty()
            && self.absorb_owned_renames(&actual)
        {
            changed = true;
            ownership_changed = true;
        }
        // 缓存图标名到 ListView 索引，供拖动围栏时实时搬图标复用
        self.icon_indices = actual
            .iter()
            .map(|(idx, name, _, _)| (name.clone(), *idx))
            .collect();
        let mut dirty: Vec<u32> = Vec::new();

        // 1. 清理已经不存在的图标（空列表 / 残缺读取不清归属，缺失项连续两拍确认才移除）
        if prune_missing_icons(&mut self.cfg.fences, &actual, &mut self.ownership_missing) {
            changed = true;
            ownership_changed = true;
            // 归属图标确认被删除（含拖入回收站 / 资源管理器删除）：和拖出围栏改归属一样，
            // 剩下的自由图标自动补位填回空出来的格子，不能只压缩围栏内部
            if !initial {
                self.reflow_free_on_sync = true;
            }
        }

        // 2. 首次接管：备份原始布局
        if self.cfg.desktop_backup.is_none() && !actual.is_empty() {
            self.cfg.desktop_backup = Some(
                actual
                    .iter()
                    .map(|(_, n, x, y)| IconPos { name: n.clone(), x: *x, y: *y })
                    .collect(),
            );
            changed = true;
        }

        // 启动时不做自动分组；运行中只在「用户松手」时处理被拖的那一颗图标。
        // 按下时已通过 LVM_HITTEST 锁定图标名，这里直接用 ptDrop 判定归属，
        // 完全不依赖 Explorer 是否已把图标写到最终坐标（它常延迟写入，反推会漏判）。
        if !initial {
            // 一次拖放可能带着整组选中图标（多选拖动），逐个按同一个松手点判定归属。
            // 松手后连续几拍复核都会走到这里，逻辑必须幂等（已转移的图标重复判定不会再动）。
            if let Some(drop) = drop.as_ref() {
                // 回收站等待期内的图标又被拖走（删除被取消 / 失败，或用户中途把它拖进围栏）：
                // 新的拖放立即接管，不能再按等待名单跳过它的落位与补位
                if !drop.to_recycle_bin {
                for name in &drop.names {
                    self.recycling.remove(name);
                    // 用户这次拖放的结果说了算：清掉旧的自由图标目标核验记录与重试计数，
                    // 别让旧目标的补交把刚拖走的图标又拉回去
                    self.move_pending.remove(name);
                    self.free_move_tries.remove(name);
                }
                }
                // 落在同一围栏内的拖动 = 调整图标排列顺序（拖到第几格就插到第几格）；
                // 必须先在原归属上判断，外部图标拖进来仍然按原逻辑收编到末尾
                // 预认领已经把它们写进目标围栏，这时再当「围栏内排序」会把外部图标插到落点格，
                // 所以有预认领时跳过排序、只走归属判定
                if !preclaimed.is_empty() {
                    ownership_changed = true;
                } else if self.apply_internal_reorder(drop) {
                    changed = true;
                    ownership_changed = true;
                }
                if self.apply_drop_ownership(drop, &actual) {
                    changed = true;
                    ownership_changed = true;
                }
            }
        }
        // 归属变化后自动重排：只处理 sort_mode != None 的围栏；
        // 手动顺序（None）由用户在围栏内拖拽调整，绝不被覆盖
        if ownership_changed && self.resort_sorted_fences() {
            changed = true;
        }

        // 3. 把归属图标摆回围栏格子的真实桌面坐标（位置固定，与折叠/动画无关）。
        // 名称 -> (索引, 屏幕x, 屏幕y) 建一次哈希索引：不再对每个归属图标线性扫 actual 列表（O(n²)）
        let pos_by_name: HashMap<&str, (i32, i32, i32)> = actual
            .iter()
            .map(|(idx, n, x, y)| (n.as_str(), (*idx, *x, *y)))
            .collect();
        // 驱动槽位里还有没被 DLL 消费的目标帧时，该帧涉及的归属图标马上会被 DLL 推进到位：
        // 本轮同步不再为它们提交重复的真实移动（explorer 正忙时既会超时失败，还会让在途宽限
        // 撤掉错位隐藏保护，把仍停在旧位置的图标露在围栏外）。
        let drive_pending: Vec<i32> = crate::dock::drive_pending_items();
        // 各标签组成员数预计算，避免每个围栏都重新数一遍
        let mut group_sizes: HashMap<u32, usize> = HashMap::new();
        for g in &self.cfg.fences {
            if g.tab_group != 0 {
                *group_sizes.entry(g.tab_group).or_insert(0) += 1;
            }
        }
        let mut moves: Vec<(i32, i32, i32)> = Vec::new(); // (ListView 项索引, 屏幕 x, 屏幕 y)
        let mut new_expected: HashMap<String, (i32, i32)> = HashMap::new();

        for fi in 0..self.cfg.fences.len() {
            let mut f = self.cfg.fences[fi].clone();
            let cols = self.cols_for(&f);
            // 行高按该围栏的有效格子步进（含 spacing_scale）
            let (cw, ch) = self.cell_for(&f);
            let n = f.icons.len() as i32;
            let rows = if n == 0 { 0 } else { (n + cols - 1) / cols };
            let need_h = TITLE_H + CELL_PAD_TOP + rows * ch + CELL_PAD_BOTTOM;
            // Tab 组共享几何：只有激活成员按自己的图标行数长高，并把新几何同步给全组；
            // 非激活成员不能按自己的行数改共享矩形（否则几何不一致 / 切标签时面板变形）。
            let group = f.tab_group;
            let in_group = group != 0 && group_sizes.get(&group).copied().unwrap_or(0) >= 2;
            let active_in_group = in_group && self.tab_active_id(group, &self.cfg.fences) == f.id;
            if f.h < need_h && (!in_group || active_in_group) {
                // 图标多了自动长高，但长高上限与上移回退按围栏所在显示器的工作区算
                // （副屏在左 / 下 / 不同高度时，不能被主屏工作区钳错）；
                // 被屏幕/任务栏挡住时先整体上移，保证面板完整可见
                let (_, wt, _, wb) = self.work_for_rect_xywh(f.x, f.y, f.w, need_h);
                let max_h = (wb - wt).max(MIN_H);
                f.h = need_h.min(max_h);
                if f.y + f.h > wb {
                    f.y = (wb - f.h).max(wt);
                }
                if in_group {
                    // 全组共享新几何（所有成员一起长高 / 上移），刷新时由激活成员代表
                    for g in self.cfg.fences.iter_mut() {
                        if g.tab_group == group {
                            g.h = f.h;
                            g.y = f.y;
                        }
                    }
                } else {
                    self.cfg.fences[fi].h = f.h;
                    self.cfg.fences[fi].y = f.y;
                }
                changed = true;
                dirty.push(f.id);
            }
            // 溢出滚动：图标多到超过工作区高度时 f.h 停在可见上限，按最终高度夹紧滚动行
            // （图标变多 / 围栏变矮后不让 scroll_row 越过底部），只改配置并在真的变化时落盘
            {
                let (_, total_rows, vis_rows, _max_scroll) = scroll_metrics(&f, cw, ch);
                let scroll = clamp_scroll_row(f.scroll_row, total_rows, vis_rows);
                if scroll != f.scroll_row {
                    f.scroll_row = scroll;
                    self.cfg.fences[fi].scroll_row = scroll;
                    changed = true;
                    if !dirty.contains(&f.id) {
                        dirty.push(f.id);
                    }
                }
            }
            // 图标就是真实桌面项，坐标 = 围栏展开态格子（含溢出滚动偏移：
            // 可见行映射到滚动后的行、滚出可见区的行停在围栏左上角停放点），滚动/拖动时随之更新。
            let cells = self.icon_cell_positions(&f);
            for (name, (hx, hy)) in f.icons.iter().zip(cells) {
                // 真实图标落位后，换行补间的绘制锚点也回到格子本身
                self.drawn_local.insert(name.clone(), (hx - f.x, hy - f.y));
                if self.recycling.contains_key(name.as_str()) {
                    // 正被拖向回收站、等待 Explorer 删除：不把真实图标拉回围栏格；
                    // 期望位置也不能写成格子——否则这 4 秒内 expected / icon_screen 缓存
                    // 仍指向围栏格（与真实位置不符），拖放命中回收站 / 右键图标会判到错的图标上
                    let real = pos_by_name
                        .get(name.as_str())
                        .map(|&(_, ax, ay)| (ax, ay))
                        .unwrap_or((hx, hy));
                    new_expected.insert(name.clone(), real);
                    continue;
                }
                new_expected.insert(name.clone(), (hx, hy));
                if let Some(&(idx, ax, ay)) = pos_by_name.get(name.as_str()) {
                    // 已经对齐就别再写：1500ms 轮询反复 SelectAndPositionItems 会触发
                    // Explorer 的图标移动补间，也会抹掉用户在围栏里的手动微调。
                    if (ax - hx).abs() > 2 || (ay - hy).abs() > 2 {
                        // 该图标在驱动待落地帧的目标里：DLL 马上会把它挪到目标格，不重复提交真移动
                        if !drive_pending.is_empty() && drive_pending.contains(&idx) {
                            continue;
                        }
                        // Explorer 的移动补间期间 LVM_GETITEMPOSITION / Shell 视图读到的仍是
                        // 过渡位置：目标没变且在宽限期内不重复提交，否则连续复核拍会把补间
                        // 一次次重新触发（图标来回抖 / 整格闪烁）。
                        // Explorer 原生排序自带一段移动动画：它会在接下来几百毫秒里把刚摆好的
                        // 归属图标又拉回排序后的位置。此时跳过宽限、也不记 move_pending，让后续
                        // 快速预检拍能持续把图标压回围栏格，直到动画结束。
                        let grace = !external_sort
                            && self
                                .move_pending
                                .get(name)
                                .map(|&((tx, ty), t)| {
                                    (tx, ty) == (hx, hy)
                                        && t.elapsed().as_millis() < MOVE_GRACE_MS as u128
                                })
                                .unwrap_or(false);
                        if !grace {
                            if !external_sort {
                                self.move_pending.insert(name.clone(), ((hx, hy), Instant::now()));
                            }
                            moves.push((idx, hx, hy));
                        }
                    } else {
                        self.move_pending.remove(name);
                    }
                }
            }
        }

        // 3.5 桌面自由图标自动排布：列优先（纵向）填满空网格，跳过围栏覆盖区与任务栏
        // 网格锚点在此算一次并缓存，拖动围栏热路径直接复用（不每帧算众数 / 分配 HashMap）
        // 注意 grid_anchor 的谓词是「是否归属围栏」：此刻 new_expected 里只有归属图标
        self.free_anchor = self.grid_anchor(
            &actual,
            |n| new_expected.contains_key(n) || self.recycling.contains_key(n),
            self.cell_w.max(1),
            self.cell_h.max(1),
        );
        let mut snap_override: HashMap<String, (i32, i32)> = HashMap::new();
        // 自由图标名单相对上一拍变化（桌面新建文件夹 / 复制粘贴到桌面 / 从资源管理器拖入 /
        // 删除或改名）：Explorer 只会把新图标随手丢在落点或末尾，不能等用户手动排序，
        // 直接按名称把它们自动排进自由图标队列
        let free_names: HashSet<String> = actual
            .iter()
            .filter(|(_, n, _, _)| !new_expected.contains_key(n))
            .map(|(_, n, _, _)| n.clone())
            .collect();
        let free_changed = !initial && !actual.is_empty() && free_names != self.free_seen;
        let free_added = drop.is_none()
            && free_changed
            && free_names.iter().any(|n| !self.free_seen.contains(n));
        // 自由图标名单变大（桌面新建 / 粘贴 / 拖入新图标）：这一拍先不归位。
        // Explorer 的「新建文件夹」插入项后紧接着进入内联重命名，命名框按图标在 ListView
        // 里的原始位置放置；若同拍就把新图标 pins / 搬进自由队列，图标会跑掉、命名框留在原地。
        // 先观察一小段（FREE_NEW_SETTLE_MS）：进了编辑就一直等到编辑结束再排；
        // 普通粘贴到期后照常归位（只晚一两拍）。
        let pending_before = self.free_sort_pending;
        let free_grew =
            drop.is_none() && free_changed && free_names.len() > self.free_seen.len();
        let skip_settle = std::mem::take(&mut self.free_settle_skip_once);
        let defer_new_free =
            free_grew && pending_before.is_none() && !self.desk_editing && !skip_settle;
        if defer_new_free {
            self.free_sort_pending =
                Some(Instant::now() + std::time::Duration::from_millis(FREE_NEW_SETTLE_MS));
        }
        self.free_seen = free_names;
        if free_added {
            // 新建 / 拖入的图标往往还要改名（如「新建文件夹」）：短时内继续做全量复核，
            // 改名后能按新名字把它排到正确的位置（次数有限且按时间节流，避免连续全量读）
            self.free_watch_ticks = self.free_watch_ticks.max(FREE_WATCH_TICKS);
        }
        let pending_ready = !self.desk_editing
            && self.free_sort_pending.is_some_and(|at| Instant::now() >= at);
        // 接管 / 拖放改归属 / 拖动围栏松手 / 桌面自由图标增删改名后，剩下的快捷方式自动纵向排好；
        // 纯桌面内拖动自由图标（名单未变）仍走最近空格吸附，不强制重排全桌面
        let auto_sort = initial
            || (ownership_changed && drop.is_some())
            || self.reflow_free_on_sync
            || (free_changed && !defer_new_free && !self.desk_editing)
            || pending_ready;
        self.reflow_free_on_sync = false;
        if auto_sort && !self.desk_editing {
            self.free_sort_pending = None;
        }
        // 非首次接管且绘制钩子可用：自由图标的重排走避让补间平滑滑过去，不在这里直接瞬移提交
        let can_avoid = !initial
            && !external_sort
            && crate::dock::active()
            && self.desk.is_some()
            && !self.sliding();
        let avoid_mode = auto_sort && can_avoid;
        if !initial && !auto_sort
            && let Some(drop) = drop.as_ref()
                && drop.over_desktop
                && !drop.to_recycle_bin
                {
                    self.snap_dropped_free_icons(drop, &actual, &mut moves, &mut snap_override);
                }
        if external_sort || (auto_sort && !avoid_mode) {
            // 全局名称序（系统项最前，其余与 Explorer「按名称」一致）+ 列优先纵向排布
            self.reflow_free_icons(&actual, &new_expected, &mut moves, &mut snap_override);
        }

        // 自由图标（不属于任何围栏）：默认记录真实位置作为下次识别「是否被拖动」的基准。
        // 已经提交过目标位置、还在核验期的自由图标不能盲目认领被 Explorer 回滚后的位置，
        // 否则目标被悄悄改成旧格、自由队列留下空洞且再也不会自动回来（见 reconcile_free_position）
        for &(idx, ref name, sx, sy) in &actual {
            if !new_expected.contains_key(name) {
                let pos = if let Some(p) = snap_override.get(name).copied() {
                    p
                } else if !auto_sort {
                    // 非自动排序（包括用户正在桌面上拖动别的自由图标）：待核验的自由图标
                    // 仍然按已提交目标核验 / 补交，不能借这次拖放把它的期望改成被回滚的旧位置
                    self.reconcile_free_position(name, idx, sx, sy, &mut moves)
                } else {
                    (sx, sy)
                };
                // 期望位置与待核验目标对不上（被自动排序 / 吸附改写）：旧记录当场作废，
                // 不能留一条永远对不上的 pending 拖到下一次全量同步
                self.clear_stale_free_pending(name, pos);
                new_expected.insert(name.clone(), pos);
            }
        }
        // snap / 非避让重排里真正挪了位置的自由图标：记下目标，后续同步核验真实位置是否落位
        for (name, &(tx, ty)) in &snap_override {
            if new_expected.get(name) == Some(&(tx, ty))
                && actual
                    .iter()
                    .any(|(_, n, x, y)| n == name && ((x - tx).abs() > 2 || (y - ty).abs() > 2))
            {
                self.move_pending.insert(name.clone(), ((tx, ty), Instant::now()));
                self.free_move_tries.remove(name);
            }
        }
        self.known = actual.iter().map(|(_, n, _, _)| n.clone()).collect();
        if !moves.is_empty() {
            // 拖放落位 / 桌面图标增删补位：先不提交真实位置，改由 pins 把图标从当前位置平滑滑到
            // 目标格子（180ms ease-out-cubic），动画结束再一次性提交并交给定格像素盖住
            // Explorer 的移动补间——拖入/拖出/跨围栏换位/删图标补空位都不瞬移或空窗闪烁。
            let can_slide = should_slide(
                initial,
                drop.is_some(),
                animate,
                external_sort,
                crate::dock::active() && self.desk.is_some(),
            );
            let mut started = false;
            if can_slide {
                let now = Instant::now();
                let (slides, direct) = split_slide_moves(&moves, &actual, |x, y| {
                    self.cfg.fences.iter().any(|ff| (x, y) == icon_park_pos(ff))
                }, now, animate);
                if !slides.is_empty() {
                    self.slides = slides;
                    self.slides_hold = None;
                    self.publish_slide_pins(now);
                    if let Some(hook) = self.on_need_anim_timer {
                        hook();
                    }
                    started = true;
                    // 不滑行的项（如被挤到停放点的隐藏行图标）必须立即落位：
                    // 不能因为别的图标在滑行就丢给 1500ms 轮询，那会让它停在旧位置一会儿
                    if !direct.is_empty() {
                        self.submit_moves(&direct);
                    }
                }
            }
            if !started {
                self.submit_moves(&moves);
            }
        }
        self.expected = new_expected;
        // 已不属于任何围栏的旧图标不再需要移动宽限期记录，别让表随拖入拖出一直变大
        self.move_pending.retain(|name, _| self.expected.contains_key(name));
        self.free_move_tries.retain(|name, _| self.move_pending.contains_key(name));
        // 留一份上一拍的图标位置：归属状态变化时旧格也要一起标脏，避免残影。
        // 用 swap 把旧列表整份换给 last_icon_screen，再复用它的容量重建本拍列表，避免整列 String 克隆
        std::mem::swap(&mut self.last_icon_screen, &mut self.icon_screen);
        self.icon_screen.clear();
        self.icon_screen.extend(
            self.expected
                .iter()
                .map(|(n, &(x, y))| (n.clone(), x, y)),
        );
        self.rebuild_icon_screen_index();
        if avoid_mode {
            self.plan_free_avoidance(Instant::now());
            if !self.avoid.is_empty()
                && let Some(hook) = self.on_need_anim_timer
            {
                hook();
            }
        } else if !self.avoid.is_empty() {
            if can_avoid {
                // 本次同步不是自由图标整理触发的，但上一段避让补间还在飞：按当前布局
                // 重算目标让它继续滑完，别半路把钉子撤掉让图标弹回旧位置
                self.plan_free_avoidance(Instant::now());
                if !self.avoid.is_empty()
                    && let Some(hook) = self.on_need_anim_timer
                {
                    hook();
                }
            } else {
                // 原生排序 / 钩子不可用 / 滑动中 / 启动接管：本次已经把自由图标直接提交到新位置，
                // 旧的避让钉子还按旧目标钉着，继续补间收尾会把刚提交的图标又搬回旧目标格
                self.cancel_free_avoidance();
            }
        }
        // 回收站等待已全部收尾（等待项清空且缺失归属的两拍确认也完成）：允许平台提前结束拖放观察窗。
        // 只等 recycling 清空还不够——围栏内被删图标的第一拍缺失只是登记 pending，
        // 第二拍才会真正移除归属，期间必须保持快速预检节拍，否则会掉回 1.5s 兜底轮询
        self.settle_recycle_watch();
        if changed {
            self.save();
        }
        (dirty, changed)
    }

    /// 回收站等待收尾判定：等待名单清空且缺失归属的两拍确认完成 → 置位 `drop_watch_settled`
    fn settle_recycle_watch(&mut self) {
        if self.recycle_watch_pending
            && self.recycling.is_empty()
            && self.ownership_missing.is_empty()
        {
            self.recycle_watch_pending = false;
            self.drop_watch_settled = true;
        }
    }

    /// 消费「回收站等待已全部收尾」标记（见 `drop_watch_settled`）。每拍同步开头清零，
    /// 平台层在应用完同步后调用；返回 true 时结束拖放快速观察窗
    pub fn take_drop_watch_settled(&mut self) -> bool {
        std::mem::take(&mut self.drop_watch_settled)
    }

    /// 轻量落位复核：只看归属图标 / 有目标待核验的自由图标的实时位置是否偏离期望
    /// （且不在 Explorer 补间宽限期内），不读图标名 / 文字。落位复核拍用它决定要不要再做一次全量同步。
    pub fn owned_sync_needed(&self) -> bool {
        if self.sliding() {
            return false;
        }
        let Some(d) = self.desk.as_ref() else { return false };
        let now = Instant::now();
        for f in &self.cfg.fences {
            for name in &f.icons {
                // 拖向回收站等待删除中的图标：位置本来就不在格子上，不算异常
                if self.recycling.contains_key(name) {
                    continue;
                }
                let Some(&idx) = self.icon_indices.get(name) else { return true };
                let Some(&(ex, ey)) = self.expected.get(name) else { continue };
                let Some((px, py)) = d.icon_position(idx) else { return true };
                if (px - ex).abs() > 2 || (py - ey).abs() > 2 {
                    let grace = self
                        .move_pending
                        .get(name)
                        .map(|&((tx, ty), t)| {
                            (tx, ty) == (ex, ey)
                                && now.saturating_duration_since(t).as_millis() < MOVE_GRACE_MS as u128
                        })
                        .unwrap_or(false);
                    if !grace {
                        return true;
                    }
                }
            }
        }
        // 提交过目标位置的自由图标同样要复核：被 Explorer 回滚后必须能被发现并重新落位
        let owned: HashSet<&str> = self
            .cfg
            .fences
            .iter()
            .flat_map(|f| f.icons.iter().map(String::as_str))
            .collect();
        for (name, &((tx, ty), t)) in &self.move_pending {
            if owned.contains(name.as_str())
                || self.recycling.contains_key(name.as_str())
                || self.expected.get(name) != Some(&(tx, ty))
            {
                continue;
            }
            // 宽限期内的偏离交给 Explorer 自己走完补间，不算异常
            if now.saturating_duration_since(t).as_millis() < MOVE_GRACE_MS as u128 {
                continue;
            }
            let Some(&idx) = self.icon_indices.get(name) else { continue };
            let Some((px, py)) = d.icon_position(idx) else { return true };
            if (px - tx).abs() > 2 || (py - ty).abs() > 2 {
                return true;
            }
        }
        false
    }

    /// 期望位置已不再是待核验自由图标提交过的目标：作废旧核验记录与重试次数
    fn clear_stale_free_pending(&mut self, name: &str, pos: (i32, i32)) {
        if let Some(&((tx, ty), _)) = self.move_pending.get(name)
            && (tx, ty) != pos
        {
            self.move_pending.remove(name);
            self.free_move_tries.remove(name);
        }
    }

    /// 自由图标目标核验（`apply_sync_icons` 收尾阶段对每个自由图标调用）：
    /// 若它有一条提交过的目标（`move_pending` 且与 `expected` 一致），检查真实位置有没有真的落在目标上：
    /// - 已落位：清除核验记录；
    /// - 仍在宽限期内：保持目标期望、不认领被回滚的位置，也不重复提交；
    /// - 宽限期过后仍偏离（被 Explorer 拖放收尾 / 视图刷新回滚）：重新提交移动并计次，
    ///   超过 `FREE_MOVE_MAX_RETRIES` 次仍落不了地就认领真实位置，避免无限拉扯。
    /// 返回该自由图标本次应写入 `expected` 的位置。
    fn reconcile_free_position(
        &mut self,
        name: &str,
        idx: i32,
        sx: i32,
        sy: i32,
        moves: &mut Vec<(i32, i32, i32)>,
    ) -> (i32, i32) {
        let Some(&((tx, ty), t)) = self.move_pending.get(name) else { return (sx, sy) };
        if self.expected.get(name) != Some(&(tx, ty)) {
            // 目标已被其他逻辑改写（改名 / 重新归属 / 避让提交）：旧核验记录作废
            self.move_pending.remove(name);
            self.free_move_tries.remove(name);
            return (sx, sy);
        }
        if (sx - tx).abs() <= 2 && (sy - ty).abs() <= 2 {
            // 真实位置已在目标上：核验通过
            self.move_pending.remove(name);
            self.free_move_tries.remove(name);
            return (sx, sy);
        }
        if t.elapsed().as_millis() < MOVE_GRACE_MS as u128 {
            // 宽限期：Explorer 可能正在补间，保持目标期望，绝不认领错误位置
            return (tx, ty);
        }
        let tries = self.free_move_tries.get(name).copied().unwrap_or(0);
        if tries >= FREE_MOVE_MAX_RETRIES {
            // 多次重试仍无法落地：认领真实位置，别无限拉扯
            self.move_pending.remove(name);
            self.free_move_tries.remove(name);
            return (sx, sy);
        }
        self.free_move_tries.insert(name.to_string(), tries + 1);
        self.move_pending.insert(name.to_string(), ((tx, ty), Instant::now()));
        moves.push((idx, tx, ty));
        (tx, ty)
    }

    /// 拖到回收站等待删除的图标是否已超过等待期限（删除被取消 / 失败）：
    /// 预检要立刻触发一次全量同步把它放回普通流程重排，不能干等 6s 兜底轮询
    fn recycling_due(&self, now: Instant) -> bool {
        self.recycling.values().any(|&until| now >= until)
    }

    /// 距上次成功应用全量同步过去了多少毫秒（从未同步过时视为很久以前）
    fn full_poll_age_ms(&self, now: Instant) -> u64 {
        match self.last_full_sync {
            Some(t) => now.saturating_duration_since(t).as_millis().min(u64::MAX as u128) as u64,
            None => u64::MAX,
        }
    }

    /// 1500ms 轮询的轻量预检（后台线程不可用时的同步兜底）：桌面图标数量变了、归属图标偏离
    /// 期望位置，或距上次全量同步超过 6s（时间节流，不随轮询频率加速），才做全量跨进程读取。
    pub fn poll_sync_needed(&mut self) -> bool {
        let Some(d) = self.desk.as_ref() else { return false };
        let Some(count) = d.icon_count() else { return false };
        let now = Instant::now();
        count != self.known.len()
            || self.full_poll_age_ms(now) >= FULL_POLL_INTERVAL_MS
            || self.owned_sync_needed()
            || self.recycling_due(now)
    }

    /// 异步轮询预检的输入收集（纯内存）：节拍计数 + 需要复核位置的归属图标清单。
    /// 实际向 explorer 的查询由后台桌面 I/O 线程完成，主线程绝不阻塞。
    pub fn prepare_poll_spec(&mut self) -> Option<PollSpec> {
        self.desk.as_ref()?;
        let now = Instant::now();
        let age = self.full_poll_age_ms(now);
        // 全量复核一律按「距上次全量同步的毫秒数」节流：
        // 右键菜单后的 120ms 快速警戒窗口里只做轻量预检（数量 + 归属图标位置），
        // 绝不在每拍都去跨进程读整桌图标——那会把 explorer UI 线程打满，桌面整体发卡。
        // 新自由图标观察窗口（新建 / 改名）同样限制为最多每 200ms 一次全量。
        let watch = self.free_watch_ticks > 0 && age >= FREE_WATCH_INTERVAL_MS;
        let force_full = age >= FULL_POLL_INTERVAL_MS || watch;
        if watch {
            self.free_watch_ticks -= 1;
        }
        let (immediate, free_pending, mut owned) = self.owned_probe_inputs();
        // 周期兜底 / 右键警觉的轻量预检只用来发现「成批位移」（Explorer 原生排序、Shell 复位）：
        // 从归属图标里均匀抽 8 颗就够，不必每拍把几十颗归属图标逐个跨进程查位置。
        // 右键警觉窗口是 120ms/拍，全量查会把 explorer UI 线程的跨进程请求打满，桌面整体发卡；
        // 落位后的逐颗确认仍走 `prepare_owned_probe`（全量 owned 列表）。
        // 待核验的自由图标数量很少且是「刚提交过目标、必须确认有没有被回滚」的，不参与抽样。
        const POLL_OWNED_SAMPLE: usize = 8;
        if owned.len() > POLL_OWNED_SAMPLE {
            let n = owned.len();
            let sampled: Vec<(i32, i32, i32)> = (0..POLL_OWNED_SAMPLE)
                .map(|k| owned[k * n / POLL_OWNED_SAMPLE])
                .collect();
            owned = sampled;
        }
        let mut probe = free_pending;
        probe.extend(owned);
        Some(PollSpec { known_len: self.known.len(), immediate, force_full, event_full: false, owned: probe })
    }

    /// 拖放收尾复核拍的轻量预检输入：只查需要落位核验的图标是否偏离期望位置（不做每 4 拍全量复核）
    pub fn prepare_owned_probe(&self) -> Option<PollSpec> {
        // 滑动 / 自由图标补位动画进行中不做落位复核：与定时轮询的 busy 判定一致，
        // 避免复核拍请求的同步把动画半途打断或重排
        if self.desk.is_none() || self.sliding() || !self.avoid.is_empty() {
            return None;
        }
        let (immediate, owned) = self.owned_release_probe();
        Some(PollSpec {
            known_len: self.known.len(),
            immediate,
            force_full: false,
            event_full: false,
            owned,
        })
    }

    /// 收尾复核拍的探测清单：只含归属图标（+是否要立即全量）。
    /// 刚提交目标的自由图标此刻多半还在 Explorer 的移动补间里，不能放进复核拍的清单——
    /// 否则拖放尾段（~1s 复核拍）会误报偏离 → 再触发一次全量读取与同步，刚滑好队的
    /// 自由队列又被重排一次（放下后「卡一下」的来源）。自由图标的回滚核验留给
    /// 1500ms 轮询 / 周期兜底（同样带 900ms 宽限，见 owned_sync_needed）。
    fn owned_release_probe(&self) -> (bool, Vec<(i32, i32, i32)>) {
        let (immediate, _free_pending, owned) = self.owned_probe_inputs();
        (immediate, owned)
    }

    /// 返回 (立即全量, 待核验自由图标清单, 归属图标清单)
    fn owned_probe_inputs(&self) -> (bool, Vec<(i32, i32, i32)>, Vec<(i32, i32, i32)>) {
        let now = Instant::now();
        // 回收站等待到期（删除被取消 / 失败）：立即全量同步一次放回归位流程
        let mut immediate = self.recycling_due(now);
        let mut owned: Vec<(i32, i32, i32)> = Vec::new();
        let mut owned_names: HashSet<&str> = HashSet::new();
        for f in &self.cfg.fences {
            for name in &f.icons {
                owned_names.insert(name.as_str());
                if self.recycling.contains_key(name) {
                    continue;
                }
                let Some(&idx) = self.icon_indices.get(name) else {
                    immediate = true;
                    continue;
                };
                let Some(&(ex, ey)) = self.expected.get(name) else {
                    continue;
                };
                // 移动宽限期内的偏离不算异常（与 owned_sync_needed 同规则）
                let grace = self
                    .move_pending
                    .get(name)
                    .map(|&((tx, ty), t)| {
                        (tx, ty) == (ex, ey)
                            && now.saturating_duration_since(t).as_millis() < MOVE_GRACE_MS as u128
                    })
                    .unwrap_or(false);
                if grace {
                    continue;
                }
                owned.push((idx, ex, ey));
            }
        }
        // 提交过目标位置的自由图标：宽限期一过就必须核验真实位置（被 Explorer 回滚时靠它发现偏离）
        let mut free_pending: Vec<(i32, i32, i32)> = Vec::new();
        for (name, &((tx, ty), t)) in &self.move_pending {
            if owned_names.contains(name.as_str()) || self.recycling.contains_key(name.as_str()) {
                continue;
            }
            if self.expected.get(name) != Some(&(tx, ty)) {
                continue;
            }
            if now.saturating_duration_since(t).as_millis() < MOVE_GRACE_MS as u128 {
                continue;
            }
            if let Some(&idx) = self.icon_indices.get(name) {
                free_pending.push((idx, tx, ty));
            }
        }
        (immediate, free_pending, owned)
    }

    /// 拖动 / 缩放围栏时，让该围栏里的真实桌面图标跟着面板同步走。
    ///
    /// 绘制钩子可用时（正常情况）**不搬真实图标**：跨进程 `SelectAndPositionItems` 会让 Explorer
    /// 给图标做一段自己的移动补间，图标总是慢面板半拍。这里改为把「画在哪个位置」钉给
    /// explorer 里的钩子（`dock::set_pins`），面板拖到哪图标就跟到哪；松手后由
    /// `platform::finish_fence_drag` 一次性提交真实位置，补间期间同一份钉子继续压住画面。
    /// 钩子不可用（注入失败）时才退回逐帧搬图标。卷帘动画期间**绝不**调用。
    ///
    /// 溢出滚动围栏：局部坐标与 `icon_cell_positions` 同一套规则——可见行按 `row - scroll`
    /// 上移排布，滚出可见区的行停在围栏左上角 `ICON_PARK_OFFSET`（不列入绘制 keep）。
    pub fn sync_fence_icons(&mut self, id: u32) {
        if self.sliding() {
            self.finish_slides();
        }
        let pinned = crate::dock::active();
        let lv_origin = self.desk.as_ref().map(|d| d.lv_origin);
        // 按该围栏的有效格子步进、内容区偏移与溢出滚动状态计算局部格子
        let (fx, fy, fw, n_icons, content_top, cell_w, cell_h, cols, vis_rows, scroll) = match self.cfg.fences.iter().find(|f| f.id == id) {
            Some(f) => {
                let (cw, ch) = self.cell_for(f);
                let (cw, ch) = (cw.max(1), ch.max(1));
                let (cols, total_rows, vis_rows, _max_scroll) = scroll_metrics(f, cw, ch);
                let scroll = clamp_scroll_row(f.scroll_row, total_rows, vis_rows);
                (
                    f.x,
                    f.y,
                    f.w,
                    f.icons.len(),
                    f.content_top_offset(),
                    cw,
                    ch,
                    cols.max(1),
                    vis_rows,
                    scroll,
                )
            }
            None => return,
        };
        let visual_w = (((self.cell_w.max(1) as f32) * (60.0 / 76.0)).round() as i32).max(1);
        let gx = super::appearance::grid_left_offset(fw, cols, cell_w, visual_w);
        let top = content_top + CELL_PAD_TOP;
        // 格子局部坐标（相对围栏原点）：可见行按滚动行上移，隐藏行停在左上角停放点
        let locals: Vec<(i32, i32)> = (0..n_icons)
            .map(|k| {
                let k = k as i32;
                let row = k / cols;
                if row < scroll || row >= scroll + vis_rows {
                    ICON_PARK_OFFSET
                } else {
                    (gx + (k % cols) * cell_w, top + (row - scroll) * cell_h)
                }
            })
            .collect();
        if pinned {
            // 钩子可用：图标真实位置先不动，由 pins 决定画在哪。
            let layout_key = (cols, gx, top, scroll, vis_rows);
            let prev = self.local_layout.get(&id).copied();
            // 只有列 / 网格左偏移 / 顶部偏移变化（宽度、标题栏位置变化）才做换行补间；
            // 纯移动与滚轮滚动（只变 scroll）直接落到新格子，不需要滑行动画
            let geom_changed = prev.is_none_or(|(pc, pgx, ptop, _, _)| (pc, pgx, ptop) != (cols, gx, top));
            let need_reflow = lv_origin.is_some() && (self.reflows.contains_key(&id) || geom_changed);
            let drawn: std::borrow::Cow<'_, [(i32, i32)]> = if need_reflow {
                // 宽度变化 / 贴顶切换导致布局变化时才克隆图标名跑换行规划；
                // 拖动热路径（纯移动围栏）局部坐标完全没变，直接沿用（借用，不克隆）
                let new_locals: Vec<(String, (i32, i32))> = {
                    let Some(f) = self.cfg.fences.iter().find(|f| f.id == id) else { return };
                    f.icons.iter().cloned().zip(locals.iter().copied()).collect()
                };
                std::borrow::Cow::Owned(self.plan_reflow(id, &new_locals, Instant::now()))
            } else {
                if prev != Some(layout_key) {
                    // 滚动行变化 / 首次发布：绘制锚点直接对齐新目标格子，免去下一次补间从旧位置起步
                    let names: Vec<String> = match self.cfg.fences.iter().find(|f| f.id == id) {
                        Some(f) => f.icons.clone(),
                        None => return,
                    };
                    for (name, local) in names.into_iter().zip(locals.iter().copied()) {
                        self.drawn_local.insert(name, local);
                    }
                }
                std::borrow::Cow::Borrowed(&locals)
            };
            self.local_layout.insert(id, layout_key);
            let f_icons = match self.cfg.fences.iter().find(|f| f.id == id) {
                Some(f) => &f.icons,
                None => return,
            };
            let mut pins = std::mem::take(&mut self.pin_scratch);
            pins.clear();
            pins.reserve(n_icons);
            for (k, name) in f_icons.iter().enumerate() {
                let local = drawn.get(k).copied().unwrap_or_else(|| locals[k]);
                // 命中缓存 / 期望位置始终用最终格子（松手后真实图标落在这里）
                let sx = fx + local.0;
                let sy = fy + local.1;
                match self.expected.get_mut(name) {
                    Some(v) => *v = (sx, sy),
                    None => {
                        self.expected.insert(name.clone(), (sx, sy));
                    }
                }
                match self.icon_screen_idx.get(name).copied() {
                    Some(pos) => {
                        let e = &mut self.icon_screen[pos];
                        e.1 = sx;
                        e.2 = sy;
                    }
                    None => {
                        let pos = self.icon_screen.len();
                        self.icon_screen.push((name.clone(), sx, sy));
                        self.icon_screen_idx.insert(name.clone(), pos);
                    }
                }
                if let (Some(&idx), Some(o)) = (self.icon_indices.get(name), lv_origin) {
                    pins.push((idx, fx + local.0 - o.0, fy + local.1 - o.1));
                }
            }
            // 拖动 / 缩放围栏时，自由图标按补间平滑让位（只动避让 pins 分组，不跨进程搬真实图标）
            if lv_origin.is_some() {
                self.plan_free_avoidance(Instant::now());
            }
            // 只更新本分组（围栏拖动）的钉子，保留换行 / 滑动 / 避让等其他分组的钉子
            crate::dock::set_pin_group(crate::dock::PIN_GROUP_FENCE_MOVE, &pins);
            pins.clear();
            self.pin_scratch = pins;
            if lv_origin.is_some()
                && (!self.reflows.is_empty() || !self.avoid.is_empty())
                && let Some(hook) = self.on_need_anim_timer {
                    hook();
            }
            return;
        }
        // 钩子不可用降级：直接搬真实图标，不做 pins 避让
        self.cancel_free_avoidance();
        let mut moves: Vec<(i32, i32, i32)> = Vec::new();
        let f_icons = match self.cfg.fences.iter().find(|f| f.id == id) {
            Some(f) => &f.icons,
            None => return,
        };
        for (k, name) in f_icons.iter().enumerate() {
            let local = locals[k];
            let (hx, hy) = (fx + local.0, fy + local.1);
            self.drawn_local.insert(name.clone(), local);
            if let Some(&idx) = self.icon_indices.get(name) {
                moves.push((idx, hx, hy));
                match self.expected.get_mut(name) {
                    Some(v) => *v = (hx, hy),
                    None => {
                        self.expected.insert(name.clone(), (hx, hy));
                    }
                }
                match self.icon_screen_idx.get(name).copied() {
                    Some(pos) => {
                        let e = &mut self.icon_screen[pos];
                        e.1 = hx;
                        e.2 = hy;
                    }
                    None => {
                        let pos = self.icon_screen.len();
                        self.icon_screen.push((name.clone(), hx, hy));
                        self.icon_screen_idx.insert(name.clone(), pos);
                    }
                }
            }
        }
        self.local_layout.insert(id, (cols, gx, top, scroll, vis_rows));
        if moves.is_empty() {
            return;
        }
        self.submit_moves(&moves);
    }

    /// 滚轮滚动后按新 `scroll_row` 重新规整该围栏内的图标（纯内存 + 提交真实图标位置）：
    /// 可见行图标落到滚动后的格子，被卷出可见区的行停放到围栏左上角停放点，并更新
    /// `expected` / `drawn_local` / `icon_screen` 与移动宽限期。不重新读取桌面图标列表。
    pub fn resync_scrolled_fence(&mut self, id: u32) -> bool {
        let Some(fi) = self.cfg.fences.iter().position(|f| f.id == id) else {
            return false;
        };
        let f = self.cfg.fences[fi].clone();
        let (cw, ch) = self.cell_for(&f);
        let (_, total_rows, vis_rows, _max_scroll) = scroll_metrics(&f, cw, ch);
        let scroll = clamp_scroll_row(f.scroll_row, total_rows, vis_rows);
        if scroll != self.cfg.fences[fi].scroll_row {
            self.cfg.fences[fi].scroll_row = scroll;
        }
        let cells = self.icon_cell_positions(&f);
        let now = Instant::now();
        let mut moves: Vec<(i32, i32, i32)> = Vec::new();
        for (name, (hx, hy)) in f.icons.iter().zip(cells) {
            let prev = self.expected.insert(name.clone(), (hx, hy));
            self.drawn_local.insert(name.clone(), (hx - f.x, hy - f.y));
            match self.icon_screen_idx.get(name).copied() {
                Some(pos) => {
                    let e = &mut self.icon_screen[pos];
                    e.1 = hx;
                    e.2 = hy;
                }
                None => {
                    let pos = self.icon_screen.len();
                    self.icon_screen.push((name.clone(), hx, hy));
                    self.icon_screen_idx.insert(name.clone(), pos);
                }
            }
            if prev == Some((hx, hy)) {
                self.move_pending.remove(name);
                continue;
            }
            if let Some(&idx) = self.icon_indices.get(name) {
                moves.push((idx, hx, hy));
                // 宽限期：Explorer 移动补间期间轮询复核不重复提交同一目标
                self.move_pending.insert(name.clone(), ((hx, hy), now));
            }
        }
        if !moves.is_empty() {
            self.submit_moves(&moves);
        }
        self.save();
        true
    }

    /// 把桌面图标移回首次接管前的快照位置并清空所有归属（右键菜单「还原桌面图标位置」/ --restore）。
    /// 只有确实读到了桌面图标并提交了位置还原才清归属；桌面读取失败时保留归属，
    /// 否则会出现「图标没动、围栏归属全丢」的状态。
    pub fn restore_desktop(&mut self) {
        if !self.restore_positions_only() {
            log_warn!("桌面图标读取失败，取消还原并保留围栏归属");
            return;
        }
        for f in &mut self.cfg.fences {
            f.icons.clear();
        }
        self.save();
    }

    /// 只把图标移回快照位置、保留围栏归属（退出时收拾桌面用，下次启动还能恢复原样）。
    /// 读不到桌面图标或没有快照时返回 false 且不做任何改动。
    pub fn restore_positions_only(&mut self) -> bool {
        let Some(backup) = self.cfg.desktop_backup.clone() else {
            return false;
        };
        if let Some(d) = self.desk.as_ref() {
            let Some(actual) = d.read_icons() else { return false };
            let mut moves: Vec<(i32, i32, i32)> = Vec::new();
            for b in &backup {
                if let Some(ic) = actual.iter().find(|i| i.name == b.name) {
                    moves.push((ic.index, b.x, b.y));
                }
            }
            d.apply_moves(&moves);
        }
        // 基准位置同步成快照位置，避免轮询把这次搬动误判成用户拖动
        self.expected = backup.iter().map(|b| (b.name.clone(), (b.x, b.y))).collect();
        self.icon_screen = backup.iter().map(|b| (b.name.clone(), b.x, b.y)).collect();
        self.rebuild_icon_screen_index();
        true
    }

    /// 回收站等待登记：读取桌面结果之前先把「拖入回收站」的图标记进等待名单并置位收尾标记，
    /// 这样即使本拍读回失败 / 桌面暂时断开，下一次成功同步仍能按真实名单清理。
    /// 返回当前是否有回收站观察在处理（用于后续收尾判定）。
    fn register_recycle_watch(&mut self, drop: Option<&IconDrop>) {
        // 观察窗只能由成功应用的同步收尾；围栏内被删图标第一拍缺失只是登记 pending，
        // 要等第二拍移除归属后才算收尾（见 settle_recycle_watch）
        let recycle_relevant = drop.is_some_and(|d| d.to_recycle_bin)
            || !self.recycling.is_empty()
            || self.recycle_watch_pending;
        if let Some(d) = drop.filter(|d| d.to_recycle_bin) {
            let until = Instant::now() + std::time::Duration::from_millis(RECYCLE_HOLD_MS);
            for n in &d.names {
                // 重复投递同一次拖放不延长等待期限
                self.recycling.entry(n.clone()).or_insert(until);
            }
        }
        if recycle_relevant {
            self.recycle_watch_pending = true;
        }
    }

    /// 围栏内图标被 Explorer 原地改名（F2）：名字变了但仍是同一个 ListView 项、仍在同一格。
    /// 必须在清理缺失图标之前把归属改名接过来，否则旧名两拍后被当成删除、
    /// 新名被当成新自由图标，图标会被踢出围栏。
    fn absorb_owned_renames(&mut self, actual: &[(i32, String, i32, i32)]) -> bool {
        let renames = detect_owned_renames(
            &self.cfg.fences,
            &self.icon_indices,
            &self.expected,
            actual,
        );
        if renames.is_empty() {
            return false;
        }
        for (old, new) in &renames {
            for f in self.cfg.fences.iter_mut() {
                for name in f.icons.iter_mut() {
                    if name == old {
                        *name = new.clone();
                    }
                }
            }
            self.ownership_missing.remove(old);
            if let Some(v) = self.drawn_local.remove(old) {
                self.drawn_local.insert(new.clone(), v);
            }
            if let Some(v) = self.move_pending.remove(old) {
                self.move_pending.insert(new.clone(), v);
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn actual(names: &[&str]) -> Vec<(i32, String, i32, i32)> {
        names.iter().enumerate().map(|(i, n)| (i as i32, n.to_string(), 0, 0)).collect()
    }

    fn fence_with(icons: &[&str]) -> FenceConfig {
        FenceConfig { id: 1, icons: icons.iter().map(|s| s.to_string()).collect(), ..Default::default() }
    }

    #[test]
    fn prune_missing_icons_ignores_empty_actual_snapshot() {
        let mut fences = vec![fence_with(&["a", "b"])];
        let mut pending = HashSet::new();
        assert!(!prune_missing_icons(&mut fences, &[], &mut pending));
        assert_eq!(fences[0].icons, vec!["a", "b"], "空列表（Explorer 刷新瞬间）绝不能清空归属");
        assert!(pending.is_empty());
    }

    #[test]
    fn prune_missing_icons_requires_two_consecutive_missing_polls() {
        let mut fences = vec![fence_with(&["a", "b"])];
        let mut pending = HashSet::new();
        // 第一拍 b 缺失：先保留归属并登记待确认
        assert!(!prune_missing_icons(&mut fences, &actual(&["a"]), &mut pending));
        assert_eq!(fences[0].icons, vec!["a", "b"]);
        assert!(pending.contains("b"));
        // 第二拍仍缺失：确认删除
        assert!(prune_missing_icons(&mut fences, &actual(&["a"]), &mut pending));
        assert_eq!(fences[0].icons, vec!["a"]);
        assert!(pending.is_empty());
    }

    #[test]
    fn park_moves_apply_directly_while_cell_moves_slide() {
        let actual = vec![
            (0, "a".to_string(), 100, 100),
            (1, "b".to_string(), 300, 300),
        ];
        // a 滑到格子里；b 是溢出隐藏行 → 应直接提交到停放点 (fx+2, fy+2)
        let moves = vec![(0, 140, 120), (1, 502, 302)];
        let (slides, direct) =
            split_slide_moves(&moves, &actual, |x, y| (x, y) == (502, 302), Instant::now(), false);
        assert_eq!(slides.len(), 1);
        assert_eq!((slides[0].idx, slides[0].to), (0, (140, 120)));
        assert_eq!(slides[0].ms, SLIDE_MS, "拖放落位仍是 180ms 即时起步");
        assert_eq!(slides[0].ease, Ease::Cubic);
        assert_eq!(direct, vec![(1, 502, 302)]);
        // 没有可滑行的项（只有停放点）→ 全部直接提交
        let (slides, direct) =
            split_slide_moves(&[(1, 502, 302)], &actual, |x, y| (x, y) == (502, 302), Instant::now(), false);
        assert!(slides.is_empty());
        assert_eq!(direct, vec![(1, 502, 302)]);
        // 已到位的项（delta <= 2）不启动滑行，直接提交
        let (slides, direct) =
            split_slide_moves(&[(0, 101, 101)], &actual, |_, _| false, Instant::now(), false);
        assert!(slides.is_empty());
        assert_eq!(direct, vec![(0, 101, 101)]);
    }

    #[test]
    fn desk_change_slides_stagger_top_to_bottom_with_ease_in_out() {
        let actual = vec![
            (0, "a".to_string(), 100, 300),
            (1, "b".to_string(), 100, 400),
            (2, "c".to_string(), 100, 500),
        ];
        // 同一列三颗各上移一格：目标 y 越靠上越先起步，形成自上而下的波浪
        let moves = vec![(0, 100, 200), (1, 100, 300), (2, 100, 400)];
        let t0 = Instant::now();
        let (slides, direct) = split_slide_moves(&moves, &actual, |_, _| false, t0, true);
        assert!(direct.is_empty());
        assert_eq!(slides.len(), 3);
        let by_to = |y: i32| slides.iter().find(|s| s.to.1 == y).unwrap();
        assert_eq!(by_to(200).start, t0);
        assert_eq!(by_to(300).start, t0 + std::time::Duration::from_millis(20));
        assert_eq!(by_to(400).start, t0 + std::time::Duration::from_millis(40));
        for s in &slides {
            assert_eq!(s.ease, Ease::InOutCubic);
            assert_eq!(s.ms, auto_sort_ms(100.0));
            assert_eq!(s.current(t0), s.from, "错峰未起步时不应提前移动");
        }
    }

    #[test]
    fn should_slide_covers_drop_and_desk_change_but_not_startup_or_sort() {
        let hook = true;
        assert!(!should_slide(true, false, false, false, hook), "启动接管必须瞬移");
        assert!(!should_slide(false, false, false, false, hook), "普通轮询不触发补间");
        assert!(!should_slide(false, true, false, true, hook), "原生排序时不能自己补间");
        assert!(!should_slide(false, false, true, false, false), "钩子不可用时降级瞬移");
        assert!(should_slide(false, true, false, false, hook), "拖放落位走补间");
        assert!(should_slide(false, false, true, false, hook), "桌面增删补位走补间");
    }

    #[test]
    fn detect_owned_renames_requires_same_item_and_position() {
        let fences = vec![fence_with(&["旧名"])];
        let indices: HashMap<String, i32> = [("旧名".to_string(), 4)].into_iter().collect();
        let expected: HashMap<String, (i32, i32)> = [("旧名".to_string(), (100, 200))].into_iter().collect();
        // 同一 ListView 项、位置未变、名字是新的 → 认定为围栏内改名
        let renamed = vec![
            (4, "新名".to_string(), 101, 200),
            (2, "别的图标".to_string(), 0, 0),
        ];
        assert_eq!(
            detect_owned_renames(&fences, &indices, &expected, &renamed),
            vec![("旧名".to_string(), "新名".to_string())]
        );
        // 索引变了（不是同一项）→ 不认
        let other_idx = vec![(9, "新名".to_string(), 100, 200)];
        assert!(detect_owned_renames(&fences, &indices, &expected, &other_idx).is_empty());
        // 位置变了（图标已被挪走）→ 不认
        let moved = vec![(4, "新名".to_string(), 500, 500)];
        assert!(detect_owned_renames(&fences, &indices, &expected, &moved).is_empty());
        // 旧名还在桌面上（没改名）→ 不认
        let still = vec![(4, "旧名".to_string(), 100, 200), (5, "新名".to_string(), 100, 200)];
        assert!(detect_owned_renames(&fences, &indices, &expected, &still).is_empty());
        // 新名字原本就是已知自由图标 → 不当作改名
        let mut exp2 = expected.clone();
        exp2.insert("新名".to_string(), (0, 0));
        let known_free = vec![(4, "新名".to_string(), 100, 200)];
        assert!(detect_owned_renames(&fences, &indices, &exp2, &known_free).is_empty());
    }

    #[test]
    fn prune_missing_icons_clears_pending_when_icon_reappears() {
        let mut fences = vec![fence_with(&["a", "b"])];
        let mut pending = HashSet::new();
        assert!(!prune_missing_icons(&mut fences, &actual(&["a"]), &mut pending));
        assert!(pending.contains("b"));
        // 下一拍又读到了 b（上一拍只是瞬时残缺）：归属保留、待确认清空
        assert!(!prune_missing_icons(&mut fences, &actual(&["a", "b"]), &mut pending));
        assert_eq!(fences[0].icons, vec!["a", "b"]);
        assert!(pending.is_empty());
    }

    #[test]
    fn expired_recycle_wait_triggers_immediate_sync() {
        let mut a = App::new(
            Config::default(),
            std::path::PathBuf::new(),
            None,
            None,
            crate::app::test_util::test_env(),
        );
        let now = Instant::now();
        a.recycling.insert("b".to_string(), now + std::time::Duration::from_secs(4));
        assert!(!a.recycling_due(now), "等待期内不触发起始同步");
        assert!(!a.owned_probe_inputs().0, "等待期内预检不应强制全量");
        // 超时仍在：视为删除被取消，预检必须立即升级为全量同步把它放回归位
        let later = now + std::time::Duration::from_secs(5);
        assert!(a.recycling_due(later));
        a.recycling.insert("b".to_string(), now); // 已到期
        assert!(a.owned_probe_inputs().0, "等待到期后预检应带 immediate 强制全量");
    }

    #[test]
    fn recycle_watch_waits_for_two_beat_missing_confirmation() {
        let mut a = App::new(
            Config::default(),
            std::path::PathBuf::new(),
            None,
            None,
            crate::app::test_util::test_env(),
        );
        // 模拟回收站等待收尾中：第一拍缺失只登记 pending（等待名单已先清空）
        a.recycle_watch_pending = true;
        a.ownership_missing.insert("b".to_string());
        a.settle_recycle_watch();
        assert!(!a.take_drop_watch_settled(), "归属还没确认移除时不能提前关观察窗");
        // 第二拍确认移除归属后才算收尾
        a.ownership_missing.clear();
        a.settle_recycle_watch();
        assert!(a.take_drop_watch_settled());
        // 消费后不重复置位
        a.settle_recycle_watch();
        assert!(!a.take_drop_watch_settled());
    }

    #[test]
    fn failed_or_early_sync_does_not_end_recycle_watch() {
        let mut a = App::new(
            Config::default(),
            std::path::PathBuf::new(),
            None,
            None,
            crate::app::test_util::test_env(),
        );
        a.recycle_watch_pending = true;
        let drop = IconDrop {
            names: vec!["x".to_string()],
            point: (0, 0),
            over_desktop: true,
            to_recycle_bin: true,
            target: DropTarget::Live,
        };
        // 没有桌面 / 读回失败（icons=None）的同步不能把观察窗当成已收尾
        a.apply_sync_icons(false, Some(drop), None, None);
        assert!(!a.take_drop_watch_settled());
        assert!(a.recycle_watch_pending, "待收尾标记必须保留，后续成功同步才能收窗");
    }

    #[test]
    fn update_recycling_handles_deleted_cancelled_and_empty_snapshots() {
        let now = Instant::now();
        let until = now + std::time::Duration::from_secs(4);
        let actual = |names: &[&str]| -> Vec<(i32, String, i32, i32)> {
            names.iter().enumerate().map(|(i, n)| (i as i32, n.to_string(), 0, 0)).collect()
        };
        // 仍在桌面上且未到期：保留等待
        let mut r: HashMap<String, Instant> = [("x".to_string(), until)].into_iter().collect();
        assert!(!update_recycling(&mut r, &actual(&["x", "y"]), now));
        assert!(r.contains_key("x"));
        // 删除完成（名字已不在桌面）：移除且不需要补位（由自由名单变化触发）
        assert!(!update_recycling(&mut r, &actual(&["y"]), now));
        assert!(r.is_empty());
        // 超时仍在桌面：移除并要求触发补位
        let mut r: HashMap<String, Instant> = [("x".to_string(), now)].into_iter().collect();
        assert!(update_recycling(&mut r, &actual(&["x"]), now));
        assert!(r.is_empty(), "取消失败的等待项不能残留，否则预检会永远强制全量");
        // 空快照（刷新瞬间残缺读）：未到期的保留，已到期的清掉但不当作取消
        let mut r: HashMap<String, Instant> = [
            ("live".to_string(), until),
            ("expired".to_string(), now),
        ]
        .into_iter()
        .collect();
        assert!(!update_recycling(&mut r, &[], now));
        assert!(r.contains_key("live"));
        assert!(!r.contains_key("expired"), "空快照下已到期项也要清掉，避免预检永久强制全量");
    }

    #[test]
    fn free_icon_target_is_resubmitted_after_explorer_rollback() {
        let mut a = App::new(
            Config::default(),
            std::path::PathBuf::new(),
            None,
            None,
            crate::app::test_util::test_env(),
        );
        let target = (14, 510);
        let old = (999, 391);
        a.expected.insert("EV".to_string(), target);
        a.move_pending.insert(
            "EV".to_string(),
            (target, Instant::now() - std::time::Duration::from_millis(MOVE_GRACE_MS + 50)),
        );
        // 宽限期已过、真实位置被 Explorer 回滚到旧格：重新提交目标并保持目标期望
        let mut moves = Vec::new();
        let pos = a.reconcile_free_position("EV", 5, old.0, old.1, &mut moves);
        assert_eq!(pos, target);
        assert_eq!(a.expected.get("EV"), Some(&target));
        assert_eq!(moves, vec![(5, target.0, target.1)]);
        assert_eq!(a.free_move_tries.get("EV"), Some(&1));
        // 刚重新提交 → 新宽限期内的偏离不重复提交，也不认领旧格
        let mut moves = Vec::new();
        let pos = a.reconcile_free_position("EV", 5, old.0, old.1, &mut moves);
        assert_eq!(pos, target);
        assert!(moves.is_empty(), "宽限期内不重复提交");
        // 真实位置落到目标 → 核验通过，清掉记录
        let mut moves = Vec::new();
        let pos = a.reconcile_free_position("EV", 5, target.0, target.1, &mut moves);
        assert_eq!(pos, target);
        assert!(moves.is_empty());
        assert!(!a.move_pending.contains_key("EV"));
        assert!(!a.free_move_tries.contains_key("EV"));
        // 重试次数用尽仍落不了地：认领真实位置，不再无限拉扯
        a.move_pending.insert(
            "EV".to_string(),
            (target, Instant::now() - std::time::Duration::from_millis(MOVE_GRACE_MS + 50)),
        );
        a.free_move_tries.insert("EV".to_string(), FREE_MOVE_MAX_RETRIES);
        let mut moves = Vec::new();
        let pos = a.reconcile_free_position("EV", 5, old.0, old.1, &mut moves);
        assert_eq!(pos, old);
        assert!(moves.is_empty());
        assert!(!a.move_pending.contains_key("EV"));
    }

    #[test]
    fn probe_inputs_include_expired_free_pending_targets() {
        let mut a = App::new(
            Config::default(),
            std::path::PathBuf::new(),
            None,
            None,
            crate::app::test_util::test_env(),
        );
        a.icon_indices.insert("EV".to_string(), 5);
        a.expected.insert("EV".to_string(), (14, 510));
        // 宽限期内：免费图标已提交但还没到核验时间 → 不查
        a.move_pending.insert("EV".to_string(), ((14, 510), Instant::now()));
        let (_imm, free_pending, _owned) = a.owned_probe_inputs();
        assert!(free_pending.is_empty(), "宽限期内的自由图标不参与预检");
        // 宽限期已过：必须被列入预检清单，真实位置偏离才能发现并重新落位
        a.move_pending.insert(
            "EV".to_string(),
            ((14, 510), Instant::now() - std::time::Duration::from_millis(MOVE_GRACE_MS + 50)),
        );
        let (_imm, free_pending, _owned) = a.owned_probe_inputs();
        assert_eq!(free_pending, vec![(5, 14, 510)]);
    }


    #[test]
    fn release_probe_only_checks_owned_icons_not_pending_free_ones() {
        let mut a = App::new(
            Config::default(),
            std::path::PathBuf::new(),
            None,
            None,
            crate::app::test_util::test_env(),
        );
        a.cfg.fences = vec![fence_with(&["EV"])];
        a.icon_indices.insert("EV".to_string(), 5);
        a.icon_indices.insert("抖音".to_string(), 9);
        a.expected.insert("EV".to_string(), (14, 510));
        a.expected.insert("抖音".to_string(), (90, 10));
        let now = Instant::now();
        // 归属图标 EV 在移动宽限内：不算偏离
        a.move_pending.insert("EV".to_string(), ((14, 510), now));
        // 自由图标「抖音」早就过了核验宽限（拖放尾段复核拍正是这个时刻）
        a.move_pending.insert(
            "抖音".to_string(),
            ((90, 10), now - std::time::Duration::from_millis(MOVE_GRACE_MS + 50)),
        );
        let (imm, owned) = a.owned_release_probe();
        assert!(!imm);
        assert!(owned.is_empty(), "收尾复核拍不能把待核验自由图标送进探测：{owned:?}");
        // 宽限一过，归属图标该被查出；自由图标仍然不在复核拍清单里（由轮询核验）
        a.move_pending.insert(
            "EV".to_string(),
            ((14, 510), now - std::time::Duration::from_millis(MOVE_GRACE_MS + 50)),
        );
        let (_, owned) = a.owned_release_probe();
        assert_eq!(owned, vec![(5, 14, 510)]);
        // 轮询路径（prepare_poll_spec 用的清单）仍带着自由图标，回滚兜底没丢
        let (_imm, free_pending, _o) = a.owned_probe_inputs();
        assert_eq!(free_pending, vec![(9, 90, 10)]);
    }

    #[test]
    fn stale_free_pending_is_cleared_when_expected_target_is_overwritten() {
        let mut a = App::new(
            Config::default(),
            std::path::PathBuf::new(),
            None,
            None,
            crate::app::test_util::test_env(),
        );
        a.move_pending.insert("EV".to_string(), ((14, 510), Instant::now()));
        a.free_move_tries.insert("EV".to_string(), 2);
        // 期望位置仍是提交过的目标：核验记录保留（宽限计时不变）
        a.clear_stale_free_pending("EV", (14, 510));
        assert!(a.move_pending.contains_key("EV"));
        assert_eq!(a.free_move_tries.get("EV"), Some(&2));
        // 期望位置被自动排序 / 吸附改写：旧目标记录与重试次数一起作废
        a.clear_stale_free_pending("EV", (999, 391));
        assert!(!a.move_pending.contains_key("EV"));
        assert!(!a.free_move_tries.contains_key("EV"));
        // 没有记录的名字无副作用
        a.clear_stale_free_pending("不存在", (0, 0));
    }
}
