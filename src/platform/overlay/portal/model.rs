//! Folder Portal 纯逻辑：网格布局、命中、条目排序、标签折行、缓存键（可单测，不依赖窗口）。

use super::*;
use crate::config::FenceConfig;

// ---------------------------------------------------------------- 纯逻辑（可单测，不依赖窗口）

/// 门户里的一个条目（文件夹或文件）
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PortalEntry {
    pub name: String,
    pub is_dir: bool,
}

/// 网格布局（门户客户区坐标）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GridLayout {
    pub cols: i32,
    pub vis_rows: i32,
    pub left: i32,
    pub top: i32,
    pub cell_w: i32,
    pub cell_h: i32,
    /// 图标绘制边长（像素）
    pub icon: i32,
    /// 标签字号（像素）
    pub font_px: i32,
    /// 单行文字行高
    pub line_h: i32,
}

impl GridLayout {
    /// 给定条目数需要的总行数
    pub(crate) fn total_rows(&self, count: usize) -> i32 {
        let cols = self.cols.max(1);
        if count == 0 { 0 } else { ((count as i32) + cols - 1) / cols }
    }
    /// 最大滚动行偏移
    pub(crate) fn max_scroll(&self, count: usize) -> i32 {
        (self.total_rows(count) - self.vis_rows.max(1)).max(0)
    }
    /// 第 index 条在客户区里的格子左上角（已含滚动偏移）
    pub(crate) fn cell_xy(&self, index: i32, scroll: i32) -> (i32, i32) {
        let cols = self.cols.max(1);
        let col = index.rem_euclid(cols);
        let row = index.div_euclid(cols);
        (self.left + col * self.cell_w, self.top + (row - scroll) * self.cell_h)
    }
}

/// 围栏内容区屏幕矩形 (x, y, w, h)：去掉标题栏后的区域。
/// `vis_h` 为当前可见高度（运行时卷帘动画高度 / 折叠时仅 TITLE_H）。可见高度不够时返回 None（隐藏门户）。
pub(crate) fn content_rect(f: &FenceConfig, vis_h: i32) -> Option<(i32, i32, i32, i32)> {
    let h = vis_h - TITLE_H;
    if f.w < 48 || h < MIN_CONTENT_H {
        return None;
    }
    let y = if f.titlebar_at_bottom() { f.y } else { f.y + TITLE_H };
    Some((f.x, y, f.w, h))
}

/// 按客户区尺寸与图标格步进计算网格布局（列数 / 可见行数 / 图标与字号）
pub(crate) fn grid_layout(w: i32, h: i32, cell_w: i32, cell_h: i32) -> GridLayout {
    let cell_w = cell_w.max(56);
    let cell_h = cell_h.max(56);
    let cols = ((w - 2 * GRID_PAD_X) / cell_w).max(1);
    let vis_rows = ((h - 2 * GRID_PAD_Y) / cell_h).max(1);
    let left = ((w - cols * cell_w) / 2).max(0);
    let icon = ((cell_h as f32) * 0.5).round().clamp(16.0, 48.0) as i32;
    let font_px = ((cell_h as f32) * 0.165).round().clamp(11.0, 20.0) as i32;
    let line_h = font_px + 3;
    GridLayout { cols, vis_rows, left, top: GRID_PAD_Y, cell_w, cell_h, icon, font_px, line_h }
}

/// 客户区坐标命中第几个条目（含滚动偏移；落在空白处 / 越界返回 None）
pub(crate) fn hit_item(l: &GridLayout, count: usize, scroll: i32, px: i32, py: i32) -> Option<usize> {
    if count == 0 || px < l.left || py < l.top {
        return None;
    }
    let dx = px - l.left;
    let dy = py - l.top;
    let col = dx / l.cell_w;
    let row_vis = dy / l.cell_h;
    if col < 0 || col >= l.cols || row_vis < 0 || row_vis >= l.vis_rows {
        return None;
    }
    let idx = (row_vis + scroll) * l.cols + col;
    if idx < 0 || idx as usize >= count { None } else { Some(idx as usize) }
}

/// 条目排序：文件夹在前，组内按名称（忽略大小写）升序，同名再按原样（稳定）
pub(crate) fn sort_entries(entries: &mut [PortalEntry]) {
    entries.sort_by_cached_key(|e| (!e.is_dir, e.name.to_lowercase(), e.name.clone()));
}

/// 标签字符宽度（半角 1 单位、全角 / 中文 2 单位）
fn unit_width(c: char) -> usize {
    if (c as u32) < 0x80 { 1 } else { 2 }
}

/// 标签换行：按显示宽度预算拆成至多 `max_lines` 行；放不下时末行截断并加省略号 `…`
pub(crate) fn wrap_label(name: &str, max_units: usize, max_lines: usize) -> Vec<String> {
    let max_units = max_units.max(2);
    let max_lines = max_lines.max(1);
    let chars: Vec<char> = name.trim().chars().collect();
    if chars.is_empty() {
        return Vec::new();
    }
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        let mut used = 0usize;
        let mut j = i;
        while j < chars.len() {
            let u = unit_width(chars[j]);
            if used + u > max_units && j > i {
                break;
            }
            used += u;
            j += 1;
        }
        ranges.push((i, j));
        i = j;
        if ranges.len() == max_lines {
            break;
        }
    }
    let truncated = i < chars.len();
    let last = ranges.len() - 1;
    let mut out: Vec<String> = Vec::with_capacity(ranges.len());
    for (k, &(s, e)) in ranges.iter().enumerate() {
        if truncated && k == last {
            // 末行给省略号留 2 个单位
            let mut used = 0usize;
            let mut j = s;
            while j < e {
                let u = unit_width(chars[j]);
                if used + u + 2 > max_units && j > s {
                    break;
                }
                used += u;
                j += 1;
            }
            let mut line: String = chars[s..j].iter().collect();
            line.push('…');
            out.push(line);
        } else {
            out.push(chars[s..e].iter().collect());
        }
    }
    out
}

/// 图标缓存键：文件夹 / 普通文件按扩展名共享（取扩展名默认图标），exe / lnk 等按完整路径（各自独立图标）
pub(crate) fn icon_cache_key(name: &str, is_dir: bool, full_path: &str) -> String {
    if is_dir {
        return "dir".to_string();
    }
    let lower = name.to_ascii_lowercase();
    let ext = Path::new(&lower).extension().and_then(|e| e.to_str()).unwrap_or("");
    match ext {
        "exe" | "lnk" | "ico" | "cur" | "url" | "scr" | "cpl" | "msi" => format!("p:{full_path}"),
        _ => format!("e:{ext}"),
    }
}

/// 把预乘 alpha 的帧缓冲合成为不透明像素（无壁纸时退回纯色底，与 `paint::composite_opaque` 同一混合公式）
pub(crate) fn blend_over_solid(data: &[u32], w: usize, h: usize, bg: [u8; 3]) -> Vec<u32> {
    let n = (w * h).min(data.len());
    let solid = 0xFF00_0000u32 | ((bg[0] as u32) << 16) | ((bg[1] as u32) << 8) | bg[2] as u32;
    let mut out = vec![solid; w * h];
    for (i, &s) in data.iter().take(n).enumerate() {
        let sa = s >> 24;
        if sa == 0 {
            continue;
        }
        if sa == 255 {
            out[i] = s;
            continue;
        }
        let inv = 255 - sa;
        let r = (((s >> 16) & 0xFF) + (bg[0] as u32 * inv + 127) / 255).min(255);
        let g = (((s >> 8) & 0xFF) + (bg[1] as u32 * inv + 127) / 255).min(255);
        let b = ((s & 0xFF) + (bg[2] as u32 * inv + 127) / 255).min(255);
        out[i] = 0xFF00_0000 | (r << 16) | (g << 8) | b;
    }
    out
}


// ---------------------------------------------------------------- 单元测试（纯逻辑，不创建窗口）

// ---------------------------------------------------------------- 单元测试（纯逻辑，不创建窗口）

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TitlebarPos;

    fn fence(y: i32, title_pos: TitlebarPos) -> FenceConfig {
        FenceConfig { x: 100, y, w: 340, h: 260, title_pos, ..Default::default() }
    }

    #[test]
    fn content_rect_follows_titlebar_side_and_visibility() {
        // 非贴顶围栏默认标题栏在顶部：内容区从 y + TITLE_H 开始
        let f = fence(120, TitlebarPos::Top);
        assert_eq!(content_rect(&f, 260), Some((100, 120 + TITLE_H, 340, 260 - TITLE_H)));
        // 标题栏强制在底部：内容区从 y 开始
        let f = fence(120, TitlebarPos::Bottom);
        assert_eq!(content_rect(&f, 260), Some((100, 120, 340, 260 - TITLE_H)));
        // 折叠（可见高度只剩标题栏）→ 隐藏门户
        assert_eq!(content_rect(&f, TITLE_H), None);
        // 卷帘动画中途高度不够 → 隐藏；够最低高度 → 返回对应高度
        assert_eq!(content_rect(&f, TITLE_H + MIN_CONTENT_H - 1), None);
        assert_eq!(content_rect(&f, TITLE_H + MIN_CONTENT_H), Some((100, 120, 340, MIN_CONTENT_H)));
        let f = fence(0, TitlebarPos::Top);
        assert_eq!(content_rect(&f, 200), Some((100, TITLE_H, 340, 200 - TITLE_H)));
    }

    #[test]
    fn grid_layout_and_hit_test_are_consistent() {
        let l = grid_layout(340, 224, 91, 91);
        // (340 - 16) / 91 = 3 列；(224 - 12) / 91 = 2 行
        assert_eq!(l.cols, 3);
        assert_eq!(l.vis_rows, 2);
        assert_eq!(l.total_rows(7), 3);
        assert_eq!(l.total_rows(0), 0);
        assert_eq!(l.max_scroll(7), 1);
        assert_eq!(l.max_scroll(6), 0);
        let (x0, y0) = l.cell_xy(0, 0);
        let (x1, y1) = l.cell_xy(1, 0);
        assert_eq!(y0, y1);
        assert_eq!(x1 - x0, l.cell_w);
        let (x4, y4) = l.cell_xy(4, 0);
        assert_eq!(x4, x1);
        assert_eq!(y4 - y0, l.cell_h);
        // 命中：每个格子的中心都命回同一个下标
        for i in 0..6 {
            let (cx, cy) = l.cell_xy(i, 0);
            assert_eq!(
                hit_item(&l, 6, 0, cx + l.cell_w / 2, cy + l.cell_h / 2),
                Some(i as usize)
            );
        }
        // 滚动一行后，第 0 行滚出可见区，命中第 3 条出现在第 0 行位置
        let (cx3, cy3) = l.cell_xy(3, 1);
        assert_eq!(hit_item(&l, 7, 1, cx3 + 5, cy3 + 5), Some(3));
        assert_eq!(hit_item(&l, 7, 1, cx3 + 5, l.top - 5), None);
        // 空白 / 越界不命中
        assert_eq!(hit_item(&l, 6, 0, 2, 2), None);
        assert_eq!(hit_item(&l, 6, 0, 339, 223), None);
        assert_eq!(hit_item(&l, 0, 0, 60, 60), None);
        // 超大网格自动夹到 48px 图标 / 合适字号
        let big = grid_layout(1200, 900, 160, 160);
        assert_eq!(big.icon, 48);
        assert!(big.font_px >= 20);
    }

    #[test]
    fn scroll_row_is_clamped_and_wheel_scrolls_rows() {
        assert_eq!(clamp_scroll_row(-3, 5, 2), 0);
        assert_eq!(clamp_scroll_row(9, 5, 2), 3);
        assert_eq!(clamp_scroll_row(1, 1, 2), 0);
        // 向下滚（delta < 0）加行，向上滚减行
        assert_eq!(scroll_for_wheel(0, -120, 10, 3), 1);
        assert_eq!(scroll_for_wheel(1, 120, 10, 3), 0);
        assert_eq!(scroll_for_wheel(0, 120, 10, 3), 0);
        assert_eq!(scroll_for_wheel(2, -120, 10, 3), 3);
        assert_eq!(scroll_for_wheel(5, -240, 10, 3), 7);
        assert_eq!(scroll_for_wheel(5, -120, 4, 3), 1);
        assert_eq!(scroll_for_wheel(0, 0, 10, 3), 0);
    }

    #[test]
    fn entries_sort_folders_first_case_insensitive() {
        let mut v = vec![
            PortalEntry { name: "zeta.txt".into(), is_dir: false },
            PortalEntry { name: "Beta".into(), is_dir: true },
            PortalEntry { name: "alpha".into(), is_dir: true },
            PortalEntry { name: "Alpha.txt".into(), is_dir: false },
        ];
        sort_entries(&mut v);
        let names: Vec<&str> = v.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["alpha", "Beta", "Alpha.txt", "zeta.txt"]);
        // 同名大小写不同时按原样稳定排序
        let mut v2 = vec![
            PortalEntry { name: "b".into(), is_dir: false },
            PortalEntry { name: "B".into(), is_dir: false },
            PortalEntry { name: "a".into(), is_dir: false },
        ];
        sort_entries(&mut v2);
        assert_eq!(v2[0].name, "a");
        assert_eq!(v2[2].name, "b");
    }

    #[test]
    fn wrap_label_breaks_lines_and_ellipsizes() {
        // 纯 ASCII：每行 6 单位
        let lines = wrap_label("abcdefgh", 6, 2);
        assert_eq!(lines, vec!["abcdef".to_string(), "gh".to_string()]);
        // 放不下：末行截断并加省略号（预算 6 单位，省略号占 2）
        let lines = wrap_label("abcdefghijklm", 6, 2);
        assert_eq!(lines, vec!["abcdef".to_string(), "ghij…".to_string()]);
        // 中文按 2 单位：6 单位一行 3 个汉字
        let lines = wrap_label("一二三四五六七", 6, 2);
        assert_eq!(lines, vec!["一二三".to_string(), "四五…".to_string()]);
        // 单行放得下：不拆行、不加省略号
        assert_eq!(wrap_label("abc", 6, 2), vec!["abc".to_string()]);
        // 空白名
        assert!(wrap_label("   ", 6, 2).is_empty());
        // 只有 1 行预算
        let lines = wrap_label("abcdefgh", 6, 1);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].ends_with('…'));
    }

    #[test]
    fn icon_cache_keys_share_by_extension_but_not_executables() {
        assert_eq!(icon_cache_key("Docs", true, r"C:\x\Docs"), "dir");
        assert_eq!(icon_cache_key("a.TXT", false, r"C:\x\a.TXT"), "e:txt");
        assert_eq!(icon_cache_key("b.txt", false, r"C:\y\b.txt"), "e:txt");
        assert_eq!(icon_cache_key("readme", false, r"C:\x\readme"), "e:");
        assert_eq!(icon_cache_key("app.exe", false, r"C:\a\app.exe"), r"p:C:\a\app.exe");
        assert_ne!(
            icon_cache_key("app.exe", false, r"C:\a\app.exe"),
            icon_cache_key("app.exe", false, r"C:\b\app.exe")
        );
    }

    #[test]
    fn blend_over_solid_matches_premultiplied_formula() {
        // 50% 预乘白 + 不透明深色底 → 半透明白叠在底色上
        let data = vec![0x8080_8080u32];
        let out = blend_over_solid(&data, 1, 1, [100, 0, 200]);
        let r = (out[0] >> 16) & 0xFF;
        let g = (out[0] >> 8) & 0xFF;
        let b = out[0] & 0xFF;
        assert_eq!(r, 128 + (100 * 127 + 127) / 255);
        assert_eq!(g, 128);
        assert_eq!(b, 128 + (200 * 127 + 127) / 255);
        // 完全透明像素露出底色；不透明像素原样保留
        let out = blend_over_solid(&[0x0000_0000, 0xFF11_2233], 2, 1, [1, 2, 3]);
        assert_eq!(out[0], 0xFF01_0203);
        assert_eq!(out[1], 0xFF11_2233);
    }
}
