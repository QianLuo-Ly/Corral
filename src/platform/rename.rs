use super::*;
// ---------------------------------------------------------------- 标题重命名（蓝底选中文字的行内编辑框）

fn colorref(rgb: [u8; 3]) -> COLORREF {
    COLORREF((rgb[0] as u32) | ((rgb[1] as u32) << 8) | ((rgb[2] as u32) << 16))
}

fn cached_brush(slot: &AtomicIsize, rgb: [u8; 3]) -> HBRUSH {
    let v = slot.load(Ordering::Relaxed);
    if v != 0 {
        return HBRUSH(v as *mut c_void);
    }
    let b = unsafe { CreateSolidBrush(colorref(rgb)) };
    slot.store(b.0 as isize, Ordering::Relaxed);
    b
}

/// 命名框底色（深色面板）
fn rename_brush() -> HBRUSH {
    static BRUSH: AtomicIsize = AtomicIsize::new(0);
    cached_brush(&BRUSH, [22, 30, 42])
}

/// 编辑框内文字区：蓝底白字，呈现「选中」状态（对标 Fences 7 单击标题文字行内改名）
fn rename_edit_brush() -> HBRUSH {
    static BRUSH: AtomicIsize = AtomicIsize::new(0);
    cached_brush(&BRUSH, [26, 94, 170])
}

pub(crate) fn rename_host_class() -> PCWSTR {
    static NAME: OnceLock<Vec<u16>> = OnceLock::new();
    let v = NAME.get_or_init(|| RENAME_HOST_CLASS.encode_utf16().chain(std::iter::once(0)).collect());
    PCWSTR(v.as_ptr())
}

pub(crate) unsafe extern "system" fn rename_host_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_ERASEBKGND => return LRESULT(1),
            WM_CTLCOLOREDIT => {
                let hdc = HDC(wparam.0 as *mut c_void);
                // 蓝底白字选中态：整段文字以蓝色底呈现，配合 EM_SETSEL 全选
                SetTextColor(hdc, colorref([255, 255, 255]));
                SetBkColor(hdc, colorref([26, 94, 170]));
                return LRESULT(rename_edit_brush().0 as isize);
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let _ = FillRect(hdc, &rc, rename_brush());
                let pen = CreateSolidBrush(colorref([66, 92, 120]));
                let strips = [
                    RECT { left: 0, top: 0, right: rc.right, bottom: 1 },
                    RECT { left: 0, top: (rc.bottom - 1).max(0), right: rc.right, bottom: rc.bottom },
                    RECT { left: 0, top: 0, right: 1, bottom: rc.bottom },
                    RECT { left: (rc.right - 1).max(0), top: 0, right: rc.right, bottom: rc.bottom },
                ];
                for r in &strips {
                    let _ = FillRect(hdc, r, pen);
                }
                let _ = DeleteObject(HGDIOBJ(pen.0));
                let _ = EndPaint(hwnd, &mut ps);
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

/// 收尾当前可能正在进行的命名框（切页 / 退出等需要中断编辑时调用）：commit = 提交输入内容。
/// 没有命名框在显示时是安全的空操作。
pub(crate) unsafe fn finish_rename(commit: bool) {
    unsafe {
        let id = RENAME_FENCE.swap(0, Ordering::Relaxed);
        if id == 0 {
            return;
        }
        let kind = RENAME_KIND.load(Ordering::Relaxed);
        let edit = RENAME_EDIT.swap(0, Ordering::Relaxed);
        let host = RENAME_HOST.swap(0, Ordering::Relaxed);
        let mut buf = [0u16; 512];
        let n = if commit && edit != 0 {
            GetWindowTextW(hwnd_from(edit), &mut buf)
        } else {
            0
        };
        let text = String::from_utf16_lossy(&buf[..n.max(0) as usize]).trim().to_string();
        if host != 0 {
            let _ = DestroyWindow(hwnd_from(host));
        }
        let font = RENAME_FONT.swap(0, Ordering::Relaxed);
        if font != 0 {
            let _ = DeleteObject(HGDIOBJ(font as *mut c_void));
        }
        let mut changed = false;
        let mut need_sync = false;
        if let Ok(mut a) = app::app().try_borrow_mut() {
            a.renaming = false;
            if kind == 1 {
                if commit {
                    a.cfg.rules.retain(|r| r.fence_id != id);
                    if !text.is_empty() {
                        a.cfg.rules.push(crate::config::Rule { fence_id: id, pattern: text });
                    }
                    changed = true;
                    need_sync = true;
                    // 与设置页「添加规则」一致：立即把当前未归属且命中规则的桌面图标归入对应围栏，
                    // 否则从围栏右键菜单编辑规则只写盘、画面毫无变化
                    let names: Vec<String> = a.icon_screen.iter().map(|(n, _, _)| n.clone()).collect();
                    // 整批复用同一个 RuleCtx：带 size:/modified: 等条件时桌面元数据只扫描一次
                    let mut ctx = crate::app::rules::RuleCtx::new();
                    for name in names {
                        let owned = a
                            .cfg
                            .fences
                            .iter()
                            .any(|f| f.icons.iter().any(|n| n == &name));
                        if owned {
                            continue;
                        }
                        if let Some(idx) = a.rule_target_ctx(&name, &mut ctx) {
                            if let Some(f) = a.cfg.fences.get_mut(idx) {
                                if !f.icons.iter().any(|n| n == &name) {
                                    f.icons.push(name);
                                }
                            }
                        }
                    }
                }
            } else if commit {
                // 用户没填名字时用一个中性占位名，不再自动编号
                let new_title = if text.is_empty() { "未命名围栏".to_string() } else { text };
                if let Some(f) = a.fence_mut(id) {
                    if f.title.trim() != new_title {
                        f.title = new_title;
                        changed = true;
                    }
                }
            } else {
                // ESC 取消：新建围栏仍是空标题时补一个中性占位名，避免标题栏空着
                let need_placeholder = a.fence(id).map(|f| f.title.trim().is_empty()).unwrap_or(false);
                if need_placeholder {
                    if let Some(f) = a.fence_mut(id) {
                        f.title = "未命名围栏".to_string();
                        changed = true;
                    }
                }
            }
        }
        if changed {
            app::app().borrow().save();
        }
        if need_sync {
            sync_and_redraw(false, None);
        }
        refresh_by_id(id);
    }
}

unsafe extern "system" fn rename_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_KEYDOWN => {
                let vk = wparam.0 as u32;
                if vk == VK_RETURN.0 as u32 {
                    finish_rename(true);
                    return LRESULT(0);
                }
                if vk == VK_ESCAPE.0 as u32 {
                    finish_rename(false);
                    return LRESULT(0);
                }
            }
            WM_CHAR => {
                // 吞掉回车/ESC 的字符消息，避免编辑框发叮当声
                if wparam.0 == 13 || wparam.0 == 27 {
                    return LRESULT(0);
                }
            }
            WM_KILLFOCUS => {
                finish_rename(true);
                return LRESULT(0);
            }
            _ => {}
        }
        let old: WNDPROC = std::mem::transmute(RENAME_OLD_PROC.load(Ordering::Relaxed));
        CallWindowProcW(old, hwnd, msg, wparam, lparam)
    }
}

/// 命名输入框字体：标题命名与最终绘制标题保持一致（微软雅黑粗体 15px）；
/// 规则编辑用同字族常规 14px
unsafe fn create_rename_font(kind: u32) -> HFONT {
    unsafe {
        let face = to_wide("Microsoft YaHei");
        let (height, weight) = if kind == 1 { (-14, 400) } else { (-15, 700) };
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            PCWSTR(face.as_ptr()),
        )
    }
}

/// 用字体量一行文本在 GDI 里的真实行高（EDIT 单行文本按行高顶部对齐绘制，需靠它精确垂直居中）
unsafe fn font_line_height(font: HFONT) -> i32 {
    unsafe {
        let dc = GetDC(None);
        let old = SelectObject(dc, HGDIOBJ(font.0));
        let mut tm = TEXTMETRICW::default();
        let ok = GetTextMetricsW(dc, &mut tm).as_bool();
        SelectObject(dc, old);
        ReleaseDC(None, dc);
        if ok && tm.tmHeight > 0 { tm.tmHeight } else { 20 }
    }
}

/// 在围栏标题正中弹出深色命名框（原地替换「未命名围栏」/标题）：回车/失焦提交，ESC 取消。
/// 文字区为蓝底白字选中态（Fences 7 单击标题文字行内改名）。
/// kind: 0 = 标题，1 = 自动归类规则
pub(crate) unsafe fn show_rename(fence_id: u32, kind: u32) {
    unsafe {
        // 锁定围栏不能改名（菜单 / F2 / 单击标题三条入口最终都走这里）；规则编辑不受锁定影响
        if kind == 0 {
            let locked = app::app().try_borrow().map(|a| a.fence(fence_id).map(|f| f.locked).unwrap_or(true)).unwrap_or(true);
            if locked {
                return;
            }
        }
        let Some((initial, fx, fy, fw, title_top)) = ({
            let a = app::app().borrow();
            a.fence(fence_id).map(|f| {
                let text = if kind == 1 {
                    a.cfg
                        .rules
                        .iter()
                        .filter(|r| r.fence_id == fence_id)
                        .map(|r| r.pattern.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                } else {
                    f.title.clone()
                };
                // 标题栏位置按 titlebar_at_bottom 取（强制顶部 / 强制底部 / 贴顶自动），命名框贴着标题走
                (text, f.x, f.y, f.w, if f.titlebar_at_bottom() { a.visible_h(f) - TITLE_H } else { 0 })
            })
        }) else {
            return;
        };
        let Ok(hm) = GetModuleHandleW(None) else { return };
        let hinst = HINSTANCE(hm.0);
        let font = create_rename_font(kind);
        let use_font = !font.0.is_null();
        let line_h = if use_font {
            font_line_height(font)
        } else {
            let stock = GetStockObject(DEFAULT_GUI_FONT);
            let h = font_line_height(HFONT(stock.0));
            h
        };
        let max_w = if kind == 1 { 320 } else { 220 };
        // 宽度不超过围栏，整体贴在标题栏正中（水平居中 + 垂直对齐标题中线）
        let host_w = (fw - 24).clamp(120, max_w);
        let pad_y = 7;
        let host_h = line_h + pad_y * 2;
        // 命名框限制在虚拟屏内（多显示器 / 副屏负坐标也能正确跟随围栏）
        let (vx, vy, vw, vh) = virtual_screen();
        let host_x = (fx + (fw - host_w) / 2).clamp(vx, vx + (vw - host_w).max(0));
        // 贴顶围栏标题栏在底部，命名框必须跟着标题走（Fences 贴顶行为）
        let host_y = (fy + title_top + (TITLE_H - host_h) / 2)
            .clamp(vy, vy + (vh - host_h).max(0));
        let host = match CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            rename_host_class(),
            w!(""),
            WS_POPUP | WS_VISIBLE,
            host_x,
            host_y,
            host_w,
            host_h,
            None,
            None,
            Some(hinst),
            None,
        ) {
            Ok(h) => h,
            Err(e) => {
                log_error!("创建命名弹窗失败: {e}");
                if use_font {
                    let _ = DeleteObject(HGDIOBJ(font.0));
                }
                return;
            }
        };
        // Fences 风格：与围栏面板同款小圆角（4px），不再是胶囊形大圆角输入条
        let r = RADIUS.max(0.0).round() as i32;
        let rgn = CreateRoundRectRgn(0, 0, host_w + 1, host_h + 1, r, r);
        if !rgn.0.is_null() {
            let _ = SetWindowRgn(host, Some(rgn), true);
        }
        let initial_w = to_wide(&initial);
        let edit_y = (host_h - line_h) / 2;
        let edit = match CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("EDIT"),
            PCWSTR(initial_w.as_ptr()),
            WINDOW_STYLE((WS_CHILD.0 | WS_VISIBLE.0) as u32 | ES_CENTER as u32 | ES_AUTOHSCROLL as u32),
            2,
            edit_y,
            host_w - 4,
            line_h,
            Some(host),
            None,
            Some(hinst),
            None,
        ) {
            Ok(h) => h,
            Err(e) => {
                log_error!("创建命名输入框失败: {e}");
                let _ = DestroyWindow(host);
                if use_font {
                    let _ = DeleteObject(HGDIOBJ(font.0));
                }
                return;
            }
        };
        if use_font {
            RENAME_FONT.store(font.0 as isize, Ordering::Relaxed);
            let _ = SendMessageW(edit, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
        } else {
            let stock = GetStockObject(DEFAULT_GUI_FONT);
            let _ = SendMessageW(edit, WM_SETFONT, Some(WPARAM(stock.0 as usize)), Some(LPARAM(1)));
        }
        let limit = if kind == 1 { 512 } else { 60 };
        let _ = SendMessageW(edit, 0x00C5, Some(WPARAM(limit)), Some(LPARAM(0))); // EM_SETLIMITTEXT
        let cue = to_wide(if kind == 1 {
            "如 *.lnk, type:image, !*.tmp（逗号或分号分隔）"
        } else {
            "输入围栏名称…"
        });
        let _ = SendMessageW(edit, 0x1501, Some(WPARAM(1)), Some(LPARAM(cue.as_ptr() as isize))); // EM_SETCUEBANNER
        let _ = SendMessageW(edit, 0x00B1, Some(WPARAM(0)), Some(LPARAM(-1))); // EM_SETSEL 全选
        RENAME_KIND.store(kind, Ordering::Relaxed);
        RENAME_FENCE.store(fence_id, Ordering::Relaxed);
        RENAME_HOST.store(host.0 as isize, Ordering::Relaxed);
        RENAME_EDIT.store(edit.0 as isize, Ordering::Relaxed);
        let old = SetWindowLongPtrW(edit, GWLP_WNDPROC, rename_proc as *const () as usize as isize);
        RENAME_OLD_PROC.store(old, Ordering::Relaxed);
        {
            let mut a = app::app().borrow_mut();
            a.renaming = true;
            a.menu_open = false;
        }
        let _ = SetForegroundWindow(host);
        let _ = SetFocus(Some(edit));
        if kind == 0 {
            refresh_by_id(fence_id);
        }
    }
}

// ---------------------------------------------------------------- 重命名结束

