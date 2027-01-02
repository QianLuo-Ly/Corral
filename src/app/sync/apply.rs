//! 同步主流程：快照应用、归属落位、自由图标排布与提交、还原桌面位置。

use super::recycle::{prune_missing_icons, update_recycling};
use super::slide::{should_slide, split_slide_moves};
use super::*;

/// 新自由图标插入后的观察窗口（毫秒）：桌面「新建文件夹」插入项后会紧接着进入内联重命名，
/// 命名框按 Explorer 里的原始位置放置——这一小段时间内先不归位，确认不在编辑（或超时）再排
const FREE_NEW_SETTLE_MS: u64 = 200;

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
        if self.desk.is_none() {
            return (Vec::new(), false);
        }
        let saved = self.cfg.desktop_folder_flags.unwrap_or(0);
        let flags = self.desk_ensure_free_positioning(saved);
        let icons = self.desk_read_icons();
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
            if !self.avoid.is_empty() {
                self.request_anim_timer();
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
        let drive_pending: Vec<i32> = self.dock_drive_pending_items();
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
            && self.dock_active()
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
                self.dock_active() && self.desk.is_some(),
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
                    self.request_anim_timer();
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
            if !self.avoid.is_empty() {
                self.request_anim_timer();
            }
        } else if !self.avoid.is_empty() {
            if can_avoid {
                // 本次同步不是自由图标整理触发的，但上一段避让补间还在飞：按当前布局
                // 重算目标让它继续滑完，别半路把钉子撤掉让图标弹回旧位置
                self.plan_free_avoidance(Instant::now());
                if !self.avoid.is_empty() {
                    self.request_anim_timer();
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

    /// 期望位置已不再是待核验自由图标提交过的目标：作废旧核验记录与重试次数
    pub(super) fn clear_stale_free_pending(&mut self, name: &str, pos: (i32, i32)) {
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
    ///
    /// 返回该自由图标本次应写入 `expected` 的位置。
    pub(super) fn reconcile_free_position(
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
        if self.desk.is_some() {
            let Some(actual) = self.desk_read_icons() else { return false };
            let mut moves: Vec<(i32, i32, i32)> = Vec::new();
            for b in &backup {
                if let Some(ic) = actual.iter().find(|i| i.name == b.name) {
                    moves.push((ic.index, b.x, b.y));
                }
            }
            self.apply_moves_sync(&moves);
        }
        // 基准位置同步成快照位置，避免轮询把这次搬动误判成用户拖动
        self.expected = backup.iter().map(|b| (b.name.clone(), (b.x, b.y))).collect();
        self.icon_screen = backup.iter().map(|b| (b.name.clone(), b.x, b.y)).collect();
        self.rebuild_icon_screen_index();
        true
    }
}
