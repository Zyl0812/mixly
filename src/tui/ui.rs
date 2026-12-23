//! 合并版渲染：列表页（方案 C · 全宽单表）⇄ 播放页（封面 + 大歌词），共用顶栏与快捷键行。
//!
//! 版式（自上而下）：
//! ```text
//! 顶栏 1 行   MIXLY  网易云 ● QQ ● B站 ○   Exhigh   直连          ⣾ 状态
//! ────────────────────────────────────────────────────────────────
//! 列表页      歌单标签行 ─ 表头 ─ 全宽歌曲表（# 平台 歌名 歌手 专辑 时长）
//! 播放页      封面 │ 歌名/歌手/专辑/进度/音量/歌词，整块垂直居中
//! ────────────────────────────────────────────────────────────────
//! 播放条 2 行 仅列表页：▶ 歌名  歌手 · 专辑                     2 / 24
//!             3:12 ━━━━●────── 5:26   音量 ▊▊▊▊▊▊░░░░ 65%  模式 顺序
//! 快捷键 1 行 j k 移动 · Tab 切歌单 · Enter 播放 · …
//! ```
//!
//! 播放页没有底部播放条：进度、音量、模式都在右栏跟歌名同一块里。

use std::time::Instant;

use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Offset, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, CellEffect, Clear, List, ListItem, ListState, Paragraph, Scrollbar,
    ScrollbarOrientation, ScrollbarState, Shadow,
};
use ratatui::Frame;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::app::{
    menu_actions, App, HitZones, InputMode, MenuAction, OverlayKind, OverlayZone, RowZone,
    SearchTab, ViewMode,
};
use super::cover;
use super::fx;
use super::logo;
use super::motion;
use super::search::SourceStatus;
use super::settings::SettingItem;
use super::theme as t;
use crate::models::{LoginState, Platform, Song};

/// 平台标签列宽：最宽的「网易云」是 6 格，加左右各一格留白 = 8，再留 1 格列间距。
const TAG_W: usize = 9;
/// 序号列
const NO_W: usize = 3;
/// 时长列
const DUR_W: usize = 6;
/// 音量条格数
const VOL_CELLS: usize = 10;
/// 音量格前面的标签，其显示宽度就是格子在行内的起始偏移
const VOL_LABEL: &str = "音量 ";
/// 队列浮层宽度
const QUEUE_W: u16 = 46;
/// 播放页右栏宽度上限。够放下 46 格进度条和绝大多数歌词行；
/// 再宽只会把信息块推离封面，整组内容散架。
const PLAY_INFO_W: u16 = 72;
/// 封面与信息栏之间（含封面左侧 1 格）的留白
const COVER_GAP: u16 = 6;
/// 跑马灯每格停留毫秒数；主循环约 200ms 一帧，取 250ms 让滚动略慢于重绘
const MARQUEE_FRAME_MS: u128 = 250;
/// 悬停/切歌后先静止展示的拍数（4 × 250ms = 1s），再开始滚动
const MARQUEE_DWELL: usize = 4;
/// 名字循环滚动时首尾之间的间隔
const MARQUEE_GAP: &str = "    ";

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    app.cover.begin_frame();
    // 暖色底：整屏铺一次，之后各区域只覆盖需要的色带。
    f.render_widget(Block::default().style(t::base()), area);

    // 播放页把进度/音量/模式收进了右栏，所以不画底部播放条。
    let player_h = match app.view {
        ViewMode::List => 2,
        ViewMode::Play => 0,
    };

    let rows = Layout::vertical([
        Constraint::Length(1),        // 顶栏
        Constraint::Length(1),        // 分隔
        Constraint::Min(6),           // 主体
        Constraint::Length(1),        // 分隔
        Constraint::Length(player_h), // 播放条（仅列表页）
        Constraint::Length(1),        // 快捷键
    ])
    .split(area);

    draw_header(f, rows[0], app);
    rule(f, rows[1]);
    // 命中区每帧重建：各绘制函数顺手把自己画出来的屏幕 Rect 记进去
    let mut hits = HitZones::default();
    // 歌名悬浮判定：用上一帧记录的命中区 + 当前鼠标位置（命中区是渲染产物，
    // 本帧的区域要等下面画完才有）。刚悬上去时重置跑马灯时钟，从头停顿再滚。
    let hover = app.view == ViewMode::Play
        && matches!((app.hits.song_name, app.mouse),
            (Some(r), Some((x, y))) if r.contains(Position::new(x, y)));
    if hover && !app.name_hovered {
        app.marquee_epoch = app.now;
    }
    app.name_hovered = hover;
    match app.view {
        ViewMode::List => draw_list_body(f, rows[2], app, &mut hits),
        ViewMode::Play => {
            let phase = marquee_phase(app.marquee_epoch, app.now);
            // 图形协议出封面时，这里拿到要放图的格子，登记给帧后的 flush
            if let Some((url, rect)) = draw_play_body(f, rows[2], app, phase, &mut hits) {
                app.cover.set_slot(&url, rect);
            }
        }
    }
    rule(f, rows[3]);
    if player_h > 0 {
        draw_player(f, rows[4], app, &mut hits);
    }
    draw_hints(f, rows[5], app, &mut hits);

    // 浮层按绘制顺序入列：后画的在上，命中测试从最顶层往回找
    if app.show_queue && app.view == ViewMode::List && !app.queue.is_empty() {
        hits.overlays.extend(draw_queue_overlay(f, area, app));
    }
    hits.overlays.extend(draw_parts_overlay(f, area, app));
    if !app.pending_add.is_empty() {
        hits.overlays.extend(draw_add_picker_overlay(f, area, app));
    }
    if app.show_help {
        let (zone, max_scroll) = draw_help(f, area, app.help_scroll);
        // 滚动量在这里夹住：事件层只管加减，不知道这一帧能显示几行
        app.help_scroll = app.help_scroll.min(max_scroll);
        hits.overlays.extend(zone);
    }
    if app.show_login {
        hits.overlays.extend(draw_login_overlay(f, area, app));
    }
    if app.show_settings {
        hits.overlays.extend(draw_settings_overlay(f, area, app));
    }
    // 右键菜单永远最顶层
    hits.overlays.extend(draw_context_menu(f, area, app));
    app.note_overlays(&hits.overlays);
    if let Some((kind, progress)) = app.overlay_progress() {
        if let Some(zone) = hits.overlays.iter().find(|z| z.kind == kind) {
            fx::overlay_open(progress, zone.rect, t::BG(), f.buffer_mut());
        }
    }
    app.hits = hits;
}

/// 居中浮层的外框矩形；小于最小可读尺寸就不画。宽高由调用方按内容算好。
fn centered_rect(area: Rect, w: u16, h: u16, min_w: u16, min_h: u16) -> Option<Rect> {
    (w >= min_w && h >= min_h && w <= area.width && h <= area.height).then(|| Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height - h) / 2,
        width: w,
        height: h,
    })
}

/// 浮层阴影向右下偏移多少格。终端格宽高约 1:2，横 2 竖 1 看起来两边一样厚。
const SHADOW_OFFSET: Offset = Offset::new(2, 1);

/// 半透明阴影：只把底下格子的前景 / 背景各压暗一档，不改字符，所以宽字符不会被切断，
/// 半块字符的封面也不会糊成条纹。越界部分由 ratatui 按缓冲区裁掉。
#[derive(Debug)]
struct SoftShadow;

impl CellEffect for SoftShadow {
    fn apply(&self, shadow_area: Rect, base_area: Rect, buf: &mut Buffer) {
        for pos in shadow_area.positions() {
            if !base_area.contains(pos) {
                let cell = &mut buf[pos];
                cell.fg = t::shaded(cell.fg);
                cell.bg = t::shaded(cell.bg);
            }
        }
    }
}

/// 浮层外框：清底 + 圆角边框 + 阴影 + 标题/底部提示，返回内容区。阴影画在 `rect` 之外，
/// 不计入调用方登记的命中区（点阴影等于点浮层外面）。
fn overlay_block(
    f: &mut Frame,
    rect: Rect,
    title: Span<'static>,
    footer: &'static str,
    border: Style,
) -> Rect {
    f.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border)
        .title(title)
        .title_bottom(Span::styled(footer, t::faint()))
        .style(Style::default().bg(t::RAISED()))
        .shadow(Shadow::custom(SoftShadow).offset(SHADOW_OFFSET));
    let inner = block.inner(rect);
    f.render_widget(block, rect);
    inner
}

fn rule(f: &mut Frame, area: Rect) {
    let text = "─".repeat(area.width as usize);
    f.render_widget(Paragraph::new(text).style(t::line()), area);
}

// ── 顶栏 ────────────────────────────────────────────────────────────────

fn draw_header(f: &mut Frame, area: Rect, app: &App) {
    f.render_widget(Block::default().style(t::strip()), area);

    let mut left: Vec<Span> = vec![Span::styled(
        " MIXLY",
        Style::default()
            .fg(t::ACCENT_DEEP())
            .add_modifier(Modifier::BOLD),
    )];

    if app.input_mode != InputMode::Normal {
        let (label, hint) = match app.input_mode {
            InputMode::Search => ("  搜索 › ", "  Enter 搜索 · Esc 取消"),
            InputMode::CreatePlaylist => {
                ("  新歌单 › ", "  Enter 创建 · 可粘贴歌单链接 · Esc 取消")
            }
            InputMode::RenamePlaylist => ("  重命名 › ", "  Enter 确认 · Esc 取消"),
            InputMode::Normal => unreachable!(),
        };
        left.push(Span::styled(label, t::accent()));
        // 放不下时显示末尾：正在输入的地方必须看得见
        let used = str_width(" MIXLY") + str_width(label) + 1;
        let room = (area.width as usize).saturating_sub(used);
        left.push(Span::styled(
            tail(&app.input_buffer, room),
            Style::default().fg(t::TEXT()),
        ));
        left.push(Span::styled("▏", Style::default().fg(t::ACCENT())));
        left.push(Span::styled(hint, t::faint()));
    } else {
        // 三平台登录态压成一个点：● 已登录（鼠尾草绿），○ 未登录（浅灰）。
        left.push(Span::styled("   网易云 ", t::faint()));
        left.push(account_dot(app.login_netease));
        left.push(Span::styled("  QQ ", t::faint()));
        left.push(account_dot(app.login_qq));
        left.push(Span::styled("  B站 ", t::faint()));
        left.push(account_dot(app.login_bilibili));
        left.push(Span::styled(
            format!("    {}", app.quality.as_str()),
            t::faint(),
        ));
        left.push(Span::styled(
            if app.proxy_active {
                "    代理"
            } else {
                "    直连"
            },
            t::faint(),
        ));
    }

    let right = vec![
        Span::styled(format!("{} ", spinner(app)), t::accent()),
        Span::styled(trunc(&app.status_message, 46), t::accent()),
        Span::raw(" "),
    ];
    f.render_widget(
        Paragraph::new(spread(left, right, area.width)).style(t::strip()),
        area,
    );
}

fn account_dot(ok: bool) -> Span<'static> {
    if ok {
        Span::styled("●", Style::default().fg(t::SAGE()))
    } else {
        Span::styled("○", t::faint())
    }
}

/// 顶栏状态符号。时间基准是单调时钟而不是播放进度：加载时 time_pos 不走，
/// 用它驱动的话恰恰在最需要反馈的时候停住不动。
/// 有后台请求在等 → 快转；播放中 → 慢转；暂停 / 没在播 → 静止点。
/// 「减少动态效果」下不转，换成静态符号。
fn spinner(app: &App) -> &'static str {
    let elapsed = app.now.saturating_duration_since(app.started);
    if app.busy() {
        if app.reduce_motion {
            "…"
        } else {
            motion::spinner_frame(elapsed, false)
        }
    } else if app.snap.paused || app.queue.current().is_none() {
        "·"
    } else if app.reduce_motion {
        "♪"
    } else {
        motion::spinner_frame(elapsed, true)
    }
}

// ── 快捷键行 ────────────────────────────────────────────────────────────

/// 底栏提示跟随「此刻按键会落到哪里」，优先级与事件层的分发顺序一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HintCtx {
    /// 搜索 / 歌单名输入框
    Input,
    ContextMenu,
    Help,
    AddPicker,
    Settings,
    Login,
    /// 分 P 面板持有焦点
    Parts,
    /// 分 P 面板开着但焦点在主列表
    PartsBehind,
    /// 播放页
    Play,
    /// 列表页 · 搜索结果
    Search,
    /// 列表页 · 歌单歌曲
    Songs,
}

fn hint_ctx(app: &App) -> HintCtx {
    if app.input_mode != InputMode::Normal {
        HintCtx::Input
    } else if app.context_menu.is_some() {
        HintCtx::ContextMenu
    } else if app.show_help {
        HintCtx::Help
    } else if !app.pending_add.is_empty() {
        HintCtx::AddPicker
    } else if app.show_settings {
        HintCtx::Settings
    } else if app.show_login {
        HintCtx::Login
    } else if app.parts.is_some() {
        if app.parts_focused {
            HintCtx::Parts
        } else {
            HintCtx::PartsBehind
        }
    } else if app.view == ViewMode::Play {
        HintCtx::Play
    } else if app.searching() {
        HintCtx::Search
    } else {
        HintCtx::Songs
    }
}

/// 各焦点下的操作提示，按重要程度排序：窄窗从后往前丢，最常用的留到最后。
fn hints(ctx: HintCtx) -> &'static [(&'static str, &'static str)] {
    match ctx {
        HintCtx::Input => &[("Enter", "确认"), ("Esc", "取消"), ("粘贴", "多行并成一行")],
        HintCtx::ContextMenu => &[("j/k", "选择"), ("Enter", "执行"), ("Esc", "关闭")],
        HintCtx::Help => &[("j/k", "滚动"), ("?", "关闭")],
        HintCtx::AddPicker => &[("j/k", "选歌单"), ("Enter", "加入"), ("Esc", "取消")],
        HintCtx::Settings => &[("j/k", "选择"), ("Enter", "切换"), ("s/Esc", "关闭")],
        HintCtx::Login => &[("i/Esc", "关闭")],
        HintCtx::Parts => &[
            ("j/k", "选 P"),
            ("Enter", "从此 P 连播"),
            ("a", "加此 P"),
            ("Ctrl+a", "加全部"),
            ("Tab", "回主列表"),
            ("p/Esc", "关闭"),
        ],
        HintCtx::PartsBehind => &[
            ("Tab", "进分 P 面板"),
            ("j/k", "移动"),
            ("Enter", "播放"),
            ("Ctrl+a", "加全部 P"),
            ("p/Esc", "关面板"),
        ],
        HintCtx::Play => &[
            ("空格", "暂停"),
            ("n/b", "切歌"),
            ("h/l", "±5s"),
            ("+/-", "音量"),
            ("v", "列表"),
            ("m", "模式"),
            ("/", "搜索"),
            ("s", "设置"),
        ],
        HintCtx::Search => &[
            ("j/k", "移动"),
            ("Enter", "播放"),
            ("o", "下一首放"),
            ("a", "加入歌单"),
            ("Tab", "切源"),
            ("Esc", "返回歌单"),
            ("p", "分 P"),
            ("/", "再搜"),
            ("v", "播放页"),
        ],
        HintCtx::Songs => &[
            ("j/k", "移动"),
            ("Enter", "播放"),
            ("/", "搜索"),
            ("Tab", "切歌单"),
            ("v", "播放页"),
            ("o", "下一首放"),
            ("d", "删除"),
            ("p", "分 P"),
            ("u", "队列"),
            ("c/r", "新建/重命名"),
            ("s", "设置"),
        ],
    }
}

/// 底栏：左边是当前焦点下的操作提示（放得下几条画几条），右端固定一个帮助入口。
/// 入口先占位再排提示，所以再窄也在；它同时是鼠标命中区，点一下等于按 `?`。
fn draw_hints(f: &mut Frame, area: Rect, app: &App, hits: &mut HitZones) {
    f.render_widget(Block::default().style(t::strip()), area);
    let ctx = hint_ctx(app);
    let entry = if ctx == HintCtx::Help {
        "Esc 关闭 "
    } else {
        "? 帮助 "
    };
    let width = area.width as usize;
    let entry_w = str_width(entry).min(width);
    // 提示与入口之间至少留 1 格
    let budget = width.saturating_sub(entry_w + 1);

    let mut left: Vec<Span> = Vec::new();
    let mut used = 0usize;
    for (key, desc) in hints(ctx) {
        // 「 键 说明  」
        let w = 1 + str_width(key) + 1 + str_width(desc) + 2;
        if used + w > budget {
            break;
        }
        left.push(Span::styled(format!(" {key}"), t::dim()));
        left.push(Span::styled(format!(" {desc}  "), t::faint()));
        used += w;
    }
    let right = vec![Span::styled(trunc(entry, entry_w), t::accent())];
    f.render_widget(
        Paragraph::new(spread(left, right, area.width)).style(t::strip()),
        area,
    );
    // 帮助已经开着（入口变成「Esc 关闭」）或正在输入时不登记：那时点它没有「打开帮助」的含义
    if !matches!(ctx, HintCtx::Help | HintCtx::Input) && entry_w > 0 {
        hits.help_hint = Some(Rect {
            x: area.x + area.width - entry_w as u16,
            y: area.y,
            width: entry_w as u16,
            height: 1,
        });
    }
}

// ── 列表页（方案 C · 全宽单表）──────────────────────────────────────────

/// 表格列宽。marker 固定 1 格，末尾留 1 格给滚动条/呼吸位。
struct Cols {
    name: usize,
    artist: usize,
    album: usize,
}

fn columns(width: usize) -> Cols {
    let fixed = 1 + NO_W + TAG_W + DUR_W + 1;
    let rest = width.saturating_sub(fixed);
    let name = (rest * 40 / 100).max(6);
    let artist = (rest * 24 / 100).max(4);
    let album = rest.saturating_sub(name + artist);
    Cols {
        name,
        artist,
        album,
    }
}

fn draw_list_body(f: &mut Frame, area: Rect, app: &App, hits: &mut HitZones) {
    let rows = Layout::vertical([
        Constraint::Length(1), // 歌单标签行
        Constraint::Length(1), // 分隔
        Constraint::Length(1), // 表头
        Constraint::Min(1),    // 表
    ])
    .split(area);

    draw_playlist_tabs(f, rows[0], app, hits);
    rule(f, rows[1]);

    let searching = app.searching();
    let songs: &[Song] = if searching {
        app.search_active()
    } else {
        app.playlists
            .get(app.playlist_cursor)
            .map(|p| p.songs.as_slice())
            .unwrap_or(&[])
    };
    let cursor = if searching {
        app.search_cursor
    } else {
        app.song_cursor
    };

    let view_h = rows[3].height as usize;
    let needs_bar = songs.len() > view_h;
    let list_w = rows[3].width.saturating_sub(if needs_bar { 1 } else { 0 });
    let cols = columns(list_w as usize);

    draw_table_header(f, rows[2], &cols);

    let playing_id = app.queue.current().map(|s| (s.platform, s.id.clone()));
    let items: Vec<ListItem> = songs
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let sel = i == cursor;
            let playing = playing_id
                .as_ref()
                .map(|(p, id)| *p == s.platform && *id == s.id)
                .unwrap_or(false);
            ListItem::new(song_row(i, s, &cols, sel, playing)).style(if sel {
                t::selected()
            } else {
                Style::default()
            })
        })
        .collect();

    let list_area = Rect {
        width: list_w,
        ..rows[3]
    };
    // 自己算滚动起点（渲染与命中共用同一个 start，点击行才不会错位）
    let start = window_start(cursor, songs.len(), view_h);
    render_list_at(f, list_area, items, cursor, start);

    if needs_bar {
        let mut state = ScrollbarState::new(songs.len().saturating_sub(view_h)).position(start);
        f.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .begin_symbol(None)
                .end_symbol(None)
                .track_symbol(Some("│"))
                .thumb_symbol("█")
                .track_style(t::line())
                .thumb_style(Style::default().fg(t::ACCENT())),
            rows[3],
            &mut state,
        );
    }

    // 搜索态的空列表要说清楚是「还在搜」还是「真没有」
    if searching && songs.is_empty() && !app.search.sources.is_empty() {
        let msg = if app.search.tab_pending(app.search_tab) {
            format!("  正在搜索「{}」…", app.search.keyword)
        } else if app.search_results.has_any() {
            "  这个来源没有结果，Tab 看另一个来源".to_string()
        } else if app.search.pending() > 0 {
            "  这个来源没有结果，其它来源还在搜索…".to_string()
        } else {
            "  没有找到结果，按 / 换个关键词".to_string()
        };
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                trunc(&msg, list_area.width as usize),
                t::faint(),
            ))),
            list_area,
        );
    }

    hits.song_rows = Some(RowZone {
        area: list_area,
        first_row: start,
        len: songs.len(),
    });
}

/// 搜索态标签行右侧的分平台状态：「QQ 15 · 网易云 搜索中 · B站 未登录」。
fn search_status(app: &App) -> String {
    app.search
        .sources
        .iter()
        .map(|slot| {
            let state = match &slot.status {
                SourceStatus::Pending => "搜索中".to_string(),
                SourceStatus::Done => slot.songs.len().to_string(),
                SourceStatus::Failed(_) => "失败".to_string(),
                SourceStatus::Skipped => "未登录".to_string(),
                SourceStatus::Cancelled => "已取消".to_string(),
            };
            format!("{} {state}", slot.platform.label_zh())
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// 歌单标签行；正在看搜索结果时换成两个源标签（音乐 / B站）。
/// 歌单与搜索源标签的命中区都写进 hits（各自只在对应状态下非空）。
fn draw_playlist_tabs(f: &mut Frame, area: Rect, app: &App, hits: &mut HitZones) {
    if app.searching() {
        let hint = "Tab 切源 · Esc 返回歌单  ";
        let mut spans = vec![Span::raw(" ")];
        let mut used = 0usize;
        for (tab, n) in [
            (SearchTab::Music, app.search_results.music.len()),
            (SearchTab::Bilibili, app.search_results.bilibili.len()),
        ] {
            // 这个标签下还有平台没回来：数字后面跟一个等待记号
            let label = if app.search.tab_pending(tab) {
                format!(" {} {} … ", tab.label(), n)
            } else {
                format!(" {} {} ", tab.label(), n)
            };
            let w = str_width(&label);
            // 命中区与歌单标签同款：行首 1 格缩进 + 已排宽度（含 label 自带空格）
            hits.search_tabs.push((
                Rect {
                    x: area.x + 1 + used as u16,
                    y: area.y,
                    width: w as u16,
                    height: 1,
                },
                tab,
            ));
            used += w;
            let sel = tab == app.search_tab;
            spans.push(Span::styled(
                label,
                if sel {
                    t::selected().add_modifier(Modifier::BOLD)
                } else {
                    t::dim()
                },
            ));
        }
        // 右侧优先放分平台进度；没有进行过搜索或放不下时退回操作提示，再放不下就不放
        let status = search_status(app);
        let room = (area.width as usize).saturating_sub(1 + used + 2);
        let right = if !status.is_empty() && str_width(&status) + 2 <= room {
            format!("{status}  ")
        } else if str_width(hint) <= room {
            hint.to_string()
        } else {
            String::new()
        };
        f.render_widget(
            Paragraph::new(spread(
                spans,
                vec![Span::styled(right, t::faint())],
                area.width,
            )),
            area,
        );
        return;
    }

    let hint = "Tab / [ ] 切歌单  ";
    let budget = (area.width as usize).saturating_sub(str_width(hint) + 1);

    let mut spans = vec![Span::raw(" ")];
    let mut used = 0usize;
    hits.playlist_tabs.clear();
    for (i, p) in app.playlists.iter().enumerate() {
        let label = format!(" {} {} ", p.name, p.songs.len());
        let w = str_width(&label);
        if used + w > budget {
            spans.push(Span::styled("…", t::faint()));
            break;
        }
        // 标签起点 = 行首 1 格缩进 + 已排标签宽（含 label 自带的左右空格，点边缘也算中）
        hits.playlist_tabs.push((
            Rect {
                x: area.x + 1 + used as u16,
                y: area.y,
                width: w as u16,
                height: 1,
            },
            i,
        ));
        used += w;
        let sel = i == app.playlist_cursor;
        spans.push(Span::styled(
            label,
            if sel {
                t::selected().add_modifier(Modifier::BOLD)
            } else {
                t::dim()
            },
        ));
    }
    if app.playlists.is_empty() {
        spans.push(Span::styled("（还没有歌单）", t::faint()));
    }

    f.render_widget(
        Paragraph::new(spread(
            spans,
            vec![Span::styled(hint, t::faint())],
            area.width,
        )),
        area,
    );
}

fn draw_table_header(f: &mut Frame, area: Rect, cols: &Cols) {
    let line = Line::from(vec![
        Span::raw(" "),
        Span::styled(format!("{:>2} ", "#"), t::faint()),
        Span::styled(cell("平台", TAG_W), t::faint()),
        Span::styled(cell("歌名", cols.name), t::faint()),
        Span::styled(cell("歌手", cols.artist), t::faint()),
        Span::styled(cell("专辑", cols.album), t::faint()),
        Span::styled(cell_right("时长", DUR_W), t::faint()),
    ]);
    f.render_widget(Paragraph::new(line), area);
}

/// 一行歌曲：▎ 12 [平台] 歌名 … 歌手 … 专辑 … 时长
fn song_row(i: usize, s: &Song, cols: &Cols, selected: bool, playing: bool) -> Line<'static> {
    let marker = if selected {
        Span::styled("▎", Style::default().fg(t::ACCENT()))
    } else if playing {
        Span::styled("▸", Style::default().fg(t::ACCENT()))
    } else {
        Span::raw(" ")
    };
    let name_style = if selected || playing {
        Style::default().fg(t::TEXT()).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(t::TEXT())
    };
    let sub_style = if selected { t::accent() } else { t::faint() };

    // 平台标签自带底色，宽度不一，右侧补空格把后面的列拉齐。
    let label = format!(" {} ", s.platform.label_zh());
    let pad = TAG_W.saturating_sub(str_width(&label));
    let tag_style = if selected {
        Style::default().bg(t::ACCENT_TAG()).fg(t::TEXT())
    } else {
        Style::default().bg(t::TAG_BG()).fg(t::DIM())
    };

    let artists = if s.artists.is_empty() {
        "未知歌手".to_string()
    } else {
        s.artists.join("、")
    };

    Line::from(vec![
        marker,
        Span::styled(
            format!("{:>2} ", i + 1),
            if selected { t::accent() } else { t::faint() },
        ),
        Span::styled(label, tag_style),
        Span::raw(" ".repeat(pad)),
        Span::styled(cell(&s.name, cols.name), name_style),
        Span::styled(cell(&artists, cols.artist), t::dim()),
        Span::styled(
            cell(s.album.as_deref().unwrap_or("未知专辑"), cols.album),
            sub_style,
        ),
        Span::styled(cell_right(&fmt_ms(s.duration_ms), DUR_W), sub_style),
    ])
}

/// u 呼出的播放队列浮层（方案 C 把常驻队列列换成了按需浮层）。
fn draw_queue_overlay(f: &mut Frame, area: Rect, app: &App) -> Option<OverlayZone> {
    let w = QUEUE_W.min(area.width.saturating_sub(4));
    // 先按树形规则生成可见行（分 P 组折叠），高度按可见行数算
    let list_w = w.saturating_sub(4);
    let cur = app.queue.index;
    let lines = build_queue_lines(&app.queue.songs, cur, list_w);
    let cur_row = lines.iter().position(|(_, is_cur)| *is_cur).unwrap_or(0);
    let h = ((lines.len() as u16) + 5).min(area.height.saturating_sub(4));
    if w < 20 || h < 6 {
        return None;
    }
    // 队列浮层贴右边缘，不居中
    let rect = Rect {
        x: area.x + area.width.saturating_sub(w).saturating_sub(2),
        y: area.y + (area.height.saturating_sub(h)) / 2,
        width: w,
        height: h,
    };
    let inner = overlay_block(
        f,
        rect,
        Span::styled(" 播放队列 ", t::bold_accent()),
        " u 关闭 ",
        t::line(),
    );

    let rows = Layout::vertical([Constraint::Min(1), Constraint::Length(2)]).split(inner);
    let view_h = rows[0].height as usize;
    let start = window_start(cur_row, lines.len(), view_h);
    let items: Vec<ListItem> = lines.into_iter().map(|(l, _)| ListItem::new(l)).collect();
    render_list_at(f, rows[0], items, cur_row, start);

    let lyric = app
        .lyrics
        .current_line()
        .map(|s| s.to_string())
        .unwrap_or_else(|| "（暂无歌词）".into());
    f.render_widget(
        Paragraph::new(vec![
            Line::from(Span::styled(" 当前歌词", t::faint())),
            Line::from(Span::styled(
                format!(
                    " {}",
                    trunc(&lyric, rows[1].width.saturating_sub(1) as usize)
                ),
                t::accent(),
            )),
        ]),
        rows[1],
    );
    // 树形行到队列下标的映射太绕，行区不开放点击；只认「点外部关闭」
    Some(OverlayZone {
        kind: OverlayKind::Queue,
        rect,
        rows: None,
    })
}

/// 把队列拍成可见行：同 bvid 的连续分 P 收成树（父标题 + ├───/└─── 子行）。
/// 含当前曲的分 P 组展开窗口：前 1 P + 当前 P + 后 3 P，其余只留父行。
/// 返回 (行, 是否当前播放行)。
fn build_queue_lines(songs: &[Song], cur: usize, width: u16) -> Vec<(Line<'static>, bool)> {
    let mut out: Vec<(Line<'static>, bool)> = Vec::new();
    let mut i = 0usize;
    while i < songs.len() {
        let bvid = bilibili_bvid(&songs[i]);
        match bvid {
            Some(b) => {
                let start = i;
                while i < songs.len() && bilibili_bvid(&songs[i]).as_deref() == Some(b.as_str()) {
                    i += 1;
                }
                let end = i;
                if end - start <= 1 {
                    // 单条 B 站视频不折叠，按普通行
                    out.push(normal_queue_row(start, &songs[start], cur, width));
                    continue;
                }
                let (title, _) = split_part_name(&songs[start].name);
                let active = (start..end).contains(&cur);
                out.push((
                    Line::from(vec![
                        Span::styled(
                            if active { " ▶ " } else { "   " }.to_string(),
                            if active { t::accent() } else { t::faint() },
                        ),
                        Span::styled(
                            trunc(&title, width.saturating_sub(4) as usize),
                            if active {
                                t::bold_accent()
                            } else {
                                Style::default().fg(t::TEXT())
                            },
                        ),
                    ]),
                    false,
                ));
                if active {
                    let lo = cur.saturating_sub(1).max(start);
                    let hi = (cur + 4).min(end); // 含当前，向后再 3 P
                    if lo > start {
                        out.push((
                            Line::from(Span::styled(
                                format!("      … 前 {} P", lo - start),
                                t::faint(),
                            )),
                            false,
                        ));
                    }
                    for (j, s) in (lo..hi).zip(&songs[lo..hi]) {
                        // 窗口没到组末尾时最后一行还有后续 P，仍用 ├───
                        out.push(part_queue_row(j, s, cur, hi == end && j + 1 == hi, width));
                    }
                    if hi < end {
                        out.push((
                            Line::from(Span::styled(
                                format!("      … 后 {} P", end - hi),
                                t::faint(),
                            )),
                            false,
                        ));
                    }
                }
            }
            None => {
                out.push(normal_queue_row(i, &songs[i], cur, width));
                i += 1;
            }
        }
    }
    out
}

/// B 站条目取 bvid（规范 id `BV...[:pN]`）。
fn bilibili_bvid(s: &Song) -> Option<String> {
    if s.platform != Platform::Bilibili {
        return None;
    }
    crate::api::parse_canonical_id(&s.id).map(|(b, _)| b)
}

/// 「视频标题（P2·夜曲）」→ (视频标题, Some("P2·夜曲"))；普通歌名 → (歌名, None)。
fn split_part_name(name: &str) -> (String, Option<String>) {
    if let Some(idx) = name.rfind("（P") {
        if name.ends_with('）') {
            let inner = &name[idx + '（'.len_utf8()..name.len() - '）'.len_utf8()];
            return (name[..idx].trim().to_string(), Some(inner.to_string()));
        }
    }
    (name.to_string(), None)
}

fn normal_queue_row(i: usize, s: &Song, cur: usize, width: u16) -> (Line<'static>, bool) {
    let playing = i == cur;
    (
        spread(
            vec![
                Span::styled(
                    if playing {
                        " ▶ ".to_string()
                    } else {
                        format!("{:>2} ", i + 1)
                    },
                    if playing { t::accent() } else { t::faint() },
                ),
                Span::styled(
                    trunc(&s.name, width.saturating_sub(11) as usize),
                    if playing {
                        t::bold_accent()
                    } else {
                        Style::default().fg(t::TEXT())
                    },
                ),
            ],
            vec![Span::styled(fmt_ms(s.duration_ms), t::faint())],
            width,
        ),
        playing,
    )
}

/// 分 P 子行：`├─── P2·夜曲`，组里最后一行（`last`）用 `└─── `。
fn part_queue_row(j: usize, s: &Song, cur: usize, last: bool, width: u16) -> (Line<'static>, bool) {
    let playing = j == cur;
    let (_, part) = split_part_name(&s.name);
    let label = part.unwrap_or_else(|| s.name.clone());
    let branch = if last {
        " └─── "
    } else {
        " ├─── "
    };
    (
        spread(
            vec![
                Span::styled(branch.to_string(), t::faint()),
                Span::styled(
                    trunc(&label, width.saturating_sub(15) as usize),
                    if playing {
                        t::bold_accent()
                    } else {
                        Style::default().fg(t::TEXT())
                    },
                ),
            ],
            vec![Span::styled(
                if playing {
                    format!("▶ {}", fmt_ms(s.duration_ms))
                } else {
                    fmt_ms(s.duration_ms)
                },
                if playing { t::accent() } else { t::faint() },
            )],
            width,
        ),
        playing,
    )
}

// ── B站分 P 面板（p 打开 / p 或 Esc 关闭，Tab 切焦点）────────────────────

/// 分 P 面板宽度
const PARTS_W: u16 = 64;

fn draw_parts_overlay(f: &mut Frame, area: Rect, app: &App) -> Option<OverlayZone> {
    let v = app.parts.as_ref()?;
    let w = PARTS_W.min(area.width.saturating_sub(4));
    let h = ((v.parts.len() as u16) + 4).min(area.height.saturating_sub(4));
    let rect = centered_rect(area, w, h, 24, 6)?;

    // 焦点在面板时边框用强调色，一眼看出 Tab 切没切过来
    let border_style = if app.parts_focused {
        t::accent()
    } else {
        t::line()
    };
    let footer = if app.parts_focused {
        " Enter 播放此 P · a 加此 P · Ctrl+a 加全部 · p/Esc 关 "
    } else {
        " Tab 进入面板 · p/Esc 关闭 "
    };
    let title = Span::styled(
        format!(
            " 分 P · {}（共 {} P） ",
            trunc(&v.title, w.saturating_sub(16) as usize),
            v.parts.len()
        ),
        t::bold_accent(),
    );
    let inner = overlay_block(f, rect, title, footer, border_style);

    let cur = app.parts_cursor;
    let view_h = inner.height as usize;
    let start = window_start(cur, v.parts.len(), view_h);
    let items: Vec<ListItem> = v
        .parts
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let selected = i == cur && app.parts_focused;
            let width = inner.width;
            let name = if p.part.trim().is_empty() {
                format!("P{}", p.page)
            } else {
                p.part.clone()
            };
            ListItem::new(spread(
                vec![
                    Span::styled(
                        format!("{:>3} ", p.page),
                        if selected { t::accent() } else { t::faint() },
                    ),
                    Span::styled(
                        trunc(&name, width.saturating_sub(14) as usize),
                        if selected {
                            t::bold_accent()
                        } else {
                            Style::default().fg(t::TEXT())
                        },
                    ),
                ],
                vec![Span::styled(fmt_ms(p.duration_ms), t::faint())],
                width,
            ))
        })
        .collect();
    render_list_at(f, inner, items, cur, start);
    Some(OverlayZone {
        kind: OverlayKind::Parts,
        rect,
        rows: Some(RowZone {
            area: inner,
            first_row: start,
            len: v.parts.len(),
        }),
    })
}

// ── 歌单选择浮层（a 打开，打开即持焦点：Enter 确认 / Esc 取消）────────────

/// 歌单选择浮层宽度
const ADD_PICKER_W: u16 = 44;

fn draw_add_picker_overlay(f: &mut Frame, area: Rect, app: &App) -> Option<OverlayZone> {
    let n = app.playlists.len();
    let w = ADD_PICKER_W.min(area.width.saturating_sub(4));
    let h = ((n as u16) + 4).min(area.height.saturating_sub(4));
    let rect = centered_rect(area, w, h, 20, 6)?;

    let total = app.pending_add.len();
    let title = if total > 1 {
        format!(" 加入歌单（{total} 首） ")
    } else {
        " 加入歌单 ".to_string()
    };
    // 浮层打开即持焦点，边框直接用强调色
    let inner = overlay_block(
        f,
        rect,
        Span::styled(title, t::bold_accent()),
        " Enter 确认 · Esc 取消 ",
        t::accent(),
    );

    let cur = app.add_picker_cursor;
    let view_h = inner.height as usize;
    let start = window_start(cur, n, view_h);
    let items: Vec<ListItem> = app
        .playlists
        .iter()
        .enumerate()
        .map(|(i, pl)| {
            let selected = i == cur;
            let width = inner.width;
            ListItem::new(spread(
                vec![
                    Span::styled(
                        if selected { " ▶ " } else { "   " },
                        if selected { t::accent() } else { t::faint() },
                    ),
                    Span::styled(
                        trunc(&pl.name, width.saturating_sub(12) as usize),
                        if selected {
                            t::bold_accent()
                        } else {
                            Style::default().fg(t::TEXT())
                        },
                    ),
                ],
                vec![Span::styled(format!("{} 首 ", pl.songs.len()), t::faint())],
                width,
            ))
        })
        .collect();
    render_list_at(f, inner, items, cur, start);
    Some(OverlayZone {
        kind: OverlayKind::AddPicker,
        rect,
        rows: Some(RowZone {
            area: inner,
            first_row: start,
            len: n,
        }),
    })
}
/// 右键上下文菜单：在锚点（鼠标按下处）弹出，贴右/下边缘时往里收。
/// 单击菜单项即执行（handle_overlay_click 里 ContextMenu 不需要双击）。
fn draw_context_menu(f: &mut Frame, area: Rect, app: &App) -> Option<OverlayZone> {
    let menu = app.context_menu?;
    let actions = menu_actions(menu.target);
    if actions.is_empty() {
        return None;
    }
    // 当前播放模式打 ✓；标签先定稿再量宽，宽度不含「 ▶ 」前缀 3 格，右侧留白 2 格
    let labels: Vec<String> = actions
        .iter()
        .map(|a| {
            let mut s = a.label().to_string();
            if matches!(a, MenuAction::SetMode(m) if *m == app.queue.mode) {
                s.push_str(" ✓");
            }
            s
        })
        .collect();
    let label_w = labels.iter().map(|s| str_width(s)).max().unwrap_or(0);
    let w = (label_w + 5) as u16;
    let h = actions.len() as u16 + 2;
    if area.width < w + 2 || area.height < h + 2 {
        return None;
    }
    // 菜单锚在鼠标按下处，不居中
    let rect = Rect {
        x: menu.anchor.0.min(area.width - w),
        y: menu.anchor.1.min(area.height - h),
        width: w,
        height: h,
    };
    let inner = overlay_block(f, rect, Span::raw(""), "", t::accent());
    let items: Vec<ListItem> = actions
        .iter()
        .enumerate()
        .map(|(i, _)| {
            let selected = i == menu.cursor;
            ListItem::new(Line::from(vec![
                Span::styled(
                    if selected { " ▶ " } else { "   " },
                    if selected { t::accent() } else { t::faint() },
                ),
                Span::styled(
                    labels[i].clone(),
                    if selected {
                        t::bold_accent()
                    } else {
                        Style::default().fg(t::TEXT())
                    },
                ),
            ]))
        })
        .collect();
    render_list_at(f, inner, items, menu.cursor, 0);
    Some(OverlayZone {
        kind: OverlayKind::ContextMenu,
        rect,
        rows: Some(RowZone {
            area: inner,
            first_row: 0,
            len: actions.len(),
        }),
    })
}

// ── 播放页 ──────────────────────────────────────────────────────────────

/// 是否有浮层压在主体上（此时不能用图形协议或 sixel 出封面：图和浮层文字会互相覆盖）。
fn overlay_open(app: &App) -> bool {
    app.show_help
        || app.show_login
        || app.show_settings
        || !app.pending_add.is_empty()
        || app.context_menu.is_some()
        || app.parts.is_some()
}

fn draw_play_body(
    f: &mut Frame,
    area: Rect,
    app: &mut App,
    phase: usize,
    hits: &mut HitZones,
) -> Option<(String, Rect)> {
    // 普通窗口封面最多占一半宽度，宽窗口用富余的宽度放大。优先当前曲目的真实专辑封面（已下载好才有）；
    // 没有封面地址 / 还没下完 / 下载失败 / 配置关闭时用内嵌 Logo，按区域实时渲染。
    let max_w = cover::max_cols(area.width, PLAY_INFO_W + COVER_GAP);
    let max_h = area.height.saturating_sub(2);
    let cover_url = app.queue.current().and_then(|s| s.cover_url.clone());
    let graphics_ok = !overlay_open(app);
    let cover = app
        .cover
        .art(cover_url.as_deref(), max_w, max_h, graphics_ok);
    let app: &App = app;
    let (art_lines, art_w, graphics, sixel) = match cover {
        Some(art) => (art.lines, art.width, art.graphics, art.sixel),
        None => {
            let art = logo::render(area.width / 2, max_h);
            let w = logo::art_width(&art);
            let lines = art
                .into_iter()
                .map(|row| Line::from(Span::styled(row, Style::default().fg(t::ACCENT()))))
                .collect();
            (lines, w, false, None)
        }
    };
    // 窄屏放不下「封面 + 信息块」就只留文字
    let cover_w = if art_w > 0 && area.width >= art_w + 44 {
        art_w + COVER_GAP
    } else {
        0
    };

    // 封面 + 信息块作为一个整体水平居中。
    // 右栏之前是 Min(30)，会把剩余宽度全吃掉，宽终端上整组内容就贴在左边、右半屏空着。
    // 光给上限还不够：还得按内容实际宽度收紧，否则只是把一坨靠左的字装进一个居中的空盒子。
    let avail = area.width.saturating_sub(cover_w);
    let inner = PLAY_INFO_W.min(avail).saturating_sub(4) as usize;
    let (lines, zones) = now_playing_lines(app, area.height as usize, inner, phase);
    let info_w = lines
        .iter()
        .map(|l| l.width() as u16)
        .max()
        .unwrap_or(0)
        .clamp(1, avail.max(1));
    let side = area.width.saturating_sub(cover_w + info_w) / 2;

    let cols = Layout::horizontal([
        Constraint::Length(side),
        Constraint::Length(cover_w),
        Constraint::Length(info_w),
        Constraint::Min(0),
    ])
    .split(area);

    let mut graphics_slot = None;
    if cover_w > 0 {
        let art_rect = draw_cover(f, cols[1], art_lines, art_w);
        if graphics {
            graphics_slot = cover_url.as_deref().map(|url| (url.to_string(), art_rect));
        }
        if let Some(sixel) = &sixel {
            f.render_widget(ratatui_image::Image::new(sixel), art_rect);
        }
    }
    f.render_widget(Paragraph::new(lines), cols[2]);
    if let Some(progress) = app.song_progress() {
        // 只扫歌名 / 歌手 / 专辑三行，不碰左边的封面和下面的进度、歌词
        let meta = Rect {
            y: cols[2].y + zones.name_line as u16,
            height: 3,
            ..cols[2]
        };
        fx::track_change(
            progress,
            meta.intersection(cols[2]),
            t::BG(),
            f.buffer_mut(),
        );
    }
    // 和渲染共用 cols[2] 原点 + 行内偏移，命中区不会和显示错位
    hits.progress_bar = Some(Rect {
        x: cols[2].x + progress_bar_col(app.snap.time_pos),
        y: cols[2].y + zones.prog_line as u16,
        width: zones.bar_w as u16,
        height: 1,
    });
    hits.volume_cells = Some(Rect {
        x: cols[2].x + zones.vol_col as u16,
        y: cols[2].y + zones.vol_line as u16,
        width: VOL_CELLS as u16,
        height: 1,
    });
    // 歌名悬浮区：跳过行首 2 格缩进，宽度以右栏实际渲染宽为上限
    hits.song_name = Some(Rect {
        x: cols[2].x + 2,
        y: cols[2].y + zones.name_line as u16,
        width: (inner as u16).min(cols[2].width.saturating_sub(2)),
        height: 1,
    });
    // 模式标签与音量格同行
    hits.mode_label = Some(Rect {
        x: cols[2].x + zones.mode_col as u16,
        y: cols[2].y + zones.vol_line as u16,
        width: str_width(&format!("模式 {}", app.queue.mode.label())) as u16,
        height: 1,
    });
    graphics_slot
}

/// 把封面（专辑图或 Logo）垂直居中画进 `area`，左侧留 1 格。返回图案实际占的格子，
/// 图形协议出图时就往这块格子上放。
fn draw_cover(f: &mut Frame, area: Rect, art: Vec<Line<'static>>, art_w: u16) -> Rect {
    let rows = (art.len() as u16).min(area.height);
    let pad_top = area.height.saturating_sub(rows) / 2;
    let mut lines: Vec<Line> = (0..pad_top).map(|_| Line::raw("")).collect();
    for row in art {
        let mut spans = vec![Span::raw(" ")];
        spans.extend(row.spans);
        lines.push(Line::from(spans));
    }
    f.render_widget(Paragraph::new(lines), area);
    Rect {
        x: area.x + 1,
        y: area.y + pad_top,
        width: art_w.min(area.width.saturating_sub(1)),
        height: rows,
    }
}

fn song_name_style() -> Style {
    Style::default().fg(t::TEXT()).add_modifier(Modifier::BOLD)
}

/// 歌名/进度条/音量格在 `now_playing_lines` 返回行里的位置：行下标（含顶部居中
/// padding）、条宽（格）、音量格行号与起始列。调用方据此换算屏幕 Rect 做鼠标命中。
struct PlayPageZones {
    /// 歌名行：固定是内容块的第 2 行（第 1 行是「正在播放」）
    name_line: usize,
    prog_line: usize,
    bar_w: usize,
    vol_line: usize,
    vol_col: usize,
    /// 「模式」标签在音量行里的起始列（行内偏移）
    mode_col: usize,
}

/// 右栏的行：歌名 / 歌手 / 专辑 / 进度 / 音量 / 歌词，整块垂直居中。
/// 播放页没有底部播放条，进度和音量就在这里。
/// 只造行不渲染 —— 调用方要先量出实际宽度才能把整组内容摆到屏幕中间。
fn now_playing_lines(
    app: &App,
    h: usize,
    inner: usize,
    phase: usize,
) -> (Vec<Line<'static>>, PlayPageZones) {
    let (name, artist, album, tag) = match app.queue.current() {
        Some(s) => (
            s.name.clone(),
            if s.artists.is_empty() {
                "未知歌手".to_string()
            } else {
                s.artists.join("、")
            },
            s.album.as_deref().unwrap_or("未知专辑").to_string(),
            Some(format!(" {} ", s.platform.label_zh())),
        ),
        None => (
            "— 未在播放 —".to_string(),
            String::new(),
            String::new(),
            None,
        ),
    };
    let pos = if app.queue.is_empty() {
        String::new()
    } else {
        format!("  ·  {} / {}", app.queue.index + 1, app.queue.len())
    };

    let mut lines: Vec<Line> = vec![
        Line::from(vec![
            Span::raw("  "),
            Span::styled("正在播放", t::faint()),
            Span::styled(pos, t::faint()),
        ]),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                // 歌名只在鼠标悬浮时滚动展示全名，平时截断；「减少动态效果」下不滚
                if app.name_hovered && !app.reduce_motion {
                    marquee(&name, inner, phase)
                } else {
                    trunc(&name, inner)
                },
                song_name_style(),
            ),
        ]),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(trunc(&artist, inner), t::dim()),
        ]),
    ];
    lines.push(match tag {
        Some(tag) => Line::from(vec![
            Span::raw("  "),
            Span::styled(tag, Style::default().bg(t::TAG_BG()).fg(t::DIM())),
            Span::styled(
                format!("  {}", trunc(&album, inner.saturating_sub(10))),
                t::faint(),
            ),
        ]),
        None => Line::raw(""),
    });

    // 进度 + 音量：播放页自己的播放条
    lines.push(Line::raw(""));
    let bar_w = inner.saturating_sub(12).min(46);
    // 时间是 `{:>5}` 右对齐的，自带一格前导空格；这里只缩进 1 格，
    // 「2:00」才和上面的歌名、下面的歌词落在同一列。
    let mut prog = vec![Span::raw(" ")];
    prog.extend(progress_spans(app.snap.time_pos, app.snap.duration, bar_w));
    let prog_line = lines.len();
    lines.push(Line::from(prog));
    let vol_spans = volume_spans(app.snap.volume);
    // 模式标签在音量行里的起点：2 格缩进 + 音量部分总宽 + 6 格间隔
    let mode_col = 2 + vol_spans.iter().map(|s| s.width()).sum::<usize>() + 6;
    let mut vol = vec![Span::raw("  ")];
    vol.extend(vol_spans);
    vol.push(Span::styled(
        format!("      模式 {}", app.queue.mode.label()),
        t::dim(),
    ));
    let vol_line = lines.len();
    lines.push(Line::from(vol));

    // 装饰性分隔（够高才画）
    if h >= 16 {
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled(
            format!("  {}", "─".repeat(inner.min(44))),
            t::line(),
        )));
    }
    lines.push(Line::raw(""));

    // 歌词：n 行 + (n-1) 空行 ≤ 剩余高度，n 取奇数（0 也是偶数，这里必须饱和减）
    let budget = h.saturating_sub(lines.len());
    let mut n = budget.div_ceil(2).min(5);
    if n.is_multiple_of(2) {
        n = n.saturating_sub(1);
    }
    lines.extend(lyric_lines(app, n.max(1), inner));

    // 整块垂直居中
    let pad = h.saturating_sub(lines.len()) / 2;
    let mut out: Vec<Line> = (0..pad).map(|_| Line::raw("")).collect();
    out.extend(lines);
    (
        out,
        PlayPageZones {
            name_line: pad + 1,
            prog_line: pad + prog_line,
            bar_w,
            vol_line: pad + vol_line,
            vol_col: 2 + str_width(VOL_LABEL),
            mode_col,
        },
    )
}

/// 当前歌词行的翻译，正好占它下面那个空行，所以有没有翻译版式都不动。
fn translation_line(app: &App, width: usize) -> Line<'static> {
    match app.lyrics.current_translation() {
        Some(text) if app.show_translation => Line::from(vec![
            Span::raw("  "),
            Span::styled(trunc(text, width), t::dim()),
        ]),
        _ => Line::raw(""),
    }
}

/// 当前行居中的 n 行歌词，行间留空（当前行下面放翻译）；共 2n-1 行。
///
/// 换行过渡（约四分之一秒，只动这几行）：新的当前行从次要色渐变到强调色，刚离开的
/// 那行反向褪色；正常推进到下一行时，前半程整体停在「还差一格没滚到位」的中间位置，
/// 看起来像上滑了一格。过渡结束或「减少动态效果」时就是静态的最终版式。
fn lyric_lines(app: &App, n: usize, width: usize) -> Vec<Line<'static>> {
    if app.lyrics.lines.is_empty() {
        let text = if app.meta_task.is_some() {
            "  歌词加载中…"
        } else {
            "  （暂无歌词）"
        };
        return vec![Line::from(Span::styled(text, t::faint()))];
    }
    let cur = app.lyrics.current_index.unwrap_or(0) as isize;
    let half = (n / 2) as isize;
    let anim = app
        .lyric_progress()
        .map(|(p, slide)| (motion::ease_out(p), slide));
    let mid_slide = n >= 3 && matches!(anim, Some((p, true)) if p < 0.5);

    let line_at = |i: isize| -> Line<'static> {
        let text = app
            .lyrics
            .lines
            .get(i.max(0) as usize)
            .filter(|_| i >= 0)
            .map(|(_, s)| s.clone())
            .unwrap_or_default();
        let dist = (i - cur).abs();
        let style = match anim {
            Some((p, _)) if dist == 0 => Style::default()
                .fg(motion::lerp_color(t::DIM(), t::ACCENT(), p))
                .add_modifier(if p >= 0.5 {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
            Some((p, true)) if i == cur - 1 => {
                Style::default().fg(motion::lerp_color(t::ACCENT(), t::DIM(), p))
            }
            _ if dist == 0 => t::bold_accent(),
            _ if dist == 1 => t::dim(),
            _ => t::faint(),
        };
        Line::from(vec![
            Span::raw("  "),
            Span::styled(trunc(&text, width), style),
        ])
    };

    let mut out = Vec::with_capacity(2 * n);
    if mid_slide {
        // 中间位置：每行都比最终位置低一格，最下面那行还没滚进来
        for i in (cur - half)..(cur + half) {
            out.push(Line::raw(""));
            out.push(line_at(i));
        }
        out.push(Line::raw(""));
    } else {
        for i in (cur - half)..=(cur + half) {
            if i == cur + 1 {
                out.push(translation_line(app, width));
            } else if i > cur - half {
                out.push(Line::raw(""));
            }
            out.push(line_at(i));
        }
    }
    out
}

// ── 播放条（仅列表页）───────────────────────────────────────────────────

fn draw_player(f: &mut Frame, area: Rect, app: &App, hits: &mut HitZones) {
    f.render_widget(Block::default().style(t::player_strip()), area);
    let rows = Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).split(area);

    let (name, sub) = match app.queue.current() {
        Some(s) => (
            s.name.clone(),
            format!(
                "{} · {}",
                if s.artists.is_empty() {
                    "未知歌手".to_string()
                } else {
                    s.artists.join("、")
                },
                s.album.as_deref().unwrap_or("未知专辑")
            ),
        ),
        None => ("— 未在播放 —".into(), String::new()),
    };
    let queue_pos = if app.queue.is_empty() {
        String::new()
    } else {
        format!("{} / {}  ", app.queue.index + 1, app.queue.len())
    };
    let left = vec![
        Span::styled(
            pause_icon(app.snap.paused),
            Style::default().fg(t::ACCENT_DEEP()),
        ),
        Span::styled(trunc(&name, (area.width / 3) as usize), song_name_style()),
        Span::raw("   "),
        Span::styled(trunc(&sub, (area.width / 2) as usize), t::dim()),
    ];
    let left_w = left.iter().map(|s| s.width()).sum::<usize>() as u16;
    let head = spread(
        left,
        vec![Span::styled(queue_pos, t::faint())],
        rows[0].width,
    );
    f.render_widget(Paragraph::new(head).style(t::player_strip()), rows[0]);
    if let Some(progress) = app.song_progress() {
        let meta = Rect {
            width: left_w.min(rows[0].width),
            ..rows[0]
        };
        fx::track_change(progress, meta, t::SURFACE(), f.buffer_mut());
    }

    // 进度 ─ 音量 ─ 模式
    let mode = format!("   模式 {}  ", app.queue.mode.label());
    let vol = volume_spans(app.snap.volume);
    let vol_w: usize = vol.iter().map(|s| s.width()).sum();
    let bar_w = (rows[1].width as usize).saturating_sub(1 + 12 + 4 + vol_w + str_width(&mode));

    let mut spans = vec![Span::raw(" ")];
    spans.extend(progress_spans(app.snap.time_pos, app.snap.duration, bar_w));
    spans.push(Span::raw("    "));
    // 音量格起点 = 已排 span 的实际宽度 + 标签宽，超长时长也不会错位
    let vol_x = rows[1].x
        + spans.iter().map(|s| s.width()).sum::<usize>() as u16
        + str_width(VOL_LABEL) as u16;
    spans.extend(vol);
    // 模式标签起点 = 已排 span 的实际宽度（点击循环切换 / 右键弹模式菜单）
    let mode_x = rows[1].x + spans.iter().map(|s| s.width()).sum::<usize>() as u16;
    let mode_w = str_width(&mode) as u16;
    spans.push(Span::styled(mode, t::dim()));
    f.render_widget(
        Paragraph::new(Line::from(spans)).style(t::player_strip()),
        rows[1],
    );
    hits.progress_bar = Some(Rect {
        x: rows[1].x + progress_bar_col(app.snap.time_pos),
        y: rows[1].y,
        width: bar_w as u16,
        height: 1,
    });
    hits.pause_button = Some(Rect {
        x: rows[0].x,
        y: rows[0].y,
        width: str_width(pause_icon(app.snap.paused)) as u16,
        height: 1,
    });
    hits.volume_cells = Some(Rect {
        x: vol_x,
        y: rows[1].y,
        width: VOL_CELLS as u16,
        height: 1,
    });
    hits.mode_label = Some(Rect {
        x: mode_x,
        y: rows[1].y,
        width: mode_w,
        height: 1,
    });
}

/// 底部播放条的暂停/继续按钮字符（也是唯一的可点击暂停按钮）。
fn pause_icon(paused: bool) -> &'static str {
    if paused {
        " ⏸  "
    } else {
        " ▶  "
    }
}

/// `0:00 ━━━━●────── 4:29`，宽度恒为 `bar_w + 12`。
/// `●` 是当前位置把手 —— 没有它 seek 时看不出落点。
fn progress_spans(pos: f64, dur: f64, bar_w: usize) -> Vec<Span<'static>> {
    let ratio = if dur > 0.0 {
        (pos / dur).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let mut spans = vec![Span::styled(format!("{:>5} ", fmt_time(pos)), t::dim())];
    if bar_w >= 2 {
        let head = ((bar_w - 1) as f64 * ratio).round() as usize;
        spans.push(Span::styled(
            "━".repeat(head),
            Style::default().fg(t::ACCENT()),
        ));
        spans.push(Span::styled("●", Style::default().fg(t::ACCENT_DEEP())));
        spans.push(Span::styled("─".repeat(bar_w - 1 - head), t::line()));
    } else {
        spans.push(Span::raw(" ".repeat(bar_w)));
    }
    spans.push(Span::styled(format!(" {:>5}", fmt_time(dur)), t::dim()));
    spans
}

/// `音量 ▊▊▊▊▊▊░░░░  65%`，宽度恒定。
/// `None` 表示 mpv 还没初始化音频输出（首次播放前 `ao-volume` 不存在），
/// 这时显示 `--` 而不是编一个数出来 —— 显示一个跟系统对不上的数字正是原来的毛病。
fn volume_spans(volume: Option<f64>) -> Vec<Span<'static>> {
    let mut spans = vec![Span::styled(VOL_LABEL, t::faint())];
    match volume {
        Some(v) => {
            let on = ((v / 100.0) * VOL_CELLS as f64)
                .round()
                .clamp(0.0, VOL_CELLS as f64) as usize;
            spans.push(Span::styled(
                "▊".repeat(on),
                Style::default().fg(t::ACCENT()),
            ));
            spans.push(Span::styled("░".repeat(VOL_CELLS - on), t::line()));
            spans.push(Span::styled(format!(" {v:>3.0}%"), t::dim()));
        }
        None => {
            spans.push(Span::styled("─".repeat(VOL_CELLS), t::line()));
            spans.push(Span::styled("   --", t::faint()));
        }
    }
    spans
}

// ── 登录状态浮层（i 打开 / i 或 Esc 关闭）────────────────────────────────

/// 三平台登录状态汇总：圆点 + 状态 + 账号，详情行放凭证有效期与备注。
/// 只展示 PlatformLoginInfo 里的字段，token / Cookie 本体永远不经过这里。
fn draw_login_overlay(f: &mut Frame, area: Rect, app: &App) -> Option<OverlayZone> {
    let w = 60.min(area.width.saturating_sub(4));
    let h = 14.min(area.height.saturating_sub(2));
    let rect = centered_rect(area, w, h, 24, 8)?;
    let inner = overlay_block(
        f,
        rect,
        Span::styled(" 登录状态 ", t::bold_accent()),
        " i 或 Esc 关闭 ",
        t::line(),
    );

    let mut lines: Vec<Line> = vec![Line::raw("")];
    if app.login_infos.is_empty() {
        let msg = if app.login_task.is_some() {
            "正在检查登录状态…"
        } else {
            "（还没有登录信息，按 i 重新检查）"
        };
        lines.push(Line::from(Span::styled(format!("  {msg}"), t::dim())));
    }
    let text_w = inner.width.saturating_sub(2) as usize;
    for info in &app.login_infos {
        let (dot, state_style) = match info.state {
            LoginState::LoggedIn => ("●", Style::default().fg(t::SAGE())),
            LoginState::Expired => ("●", Style::default().fg(t::ACCENT_DEEP())),
            LoginState::NotLoggedIn => ("○", t::faint()),
        };
        let mut head = vec![
            Span::raw("  "),
            Span::styled(dot, state_style),
            Span::raw(" "),
            Span::styled(
                cell(info.platform.label_zh(), 6),
                Style::default().fg(t::TEXT()).add_modifier(Modifier::BOLD),
            ),
            Span::styled(info.state.label_zh(), state_style),
        ];
        if let Some(account) = &info.account {
            head.push(Span::styled(format!("  账号 {account}"), t::dim()));
        }
        lines.push(Line::from(head));

        // 详情行：过期时间 + 备注（读取失败原因 / 校验未通过 / 重新登录指引）
        let mut detail = String::new();
        if let Some(exp) = info.expires_at {
            detail.push_str(&fmt_expiry(exp));
        }
        if let Some(note) = &info.note {
            if !detail.is_empty() {
                detail.push_str("  ·  ");
            }
            detail.push_str(note);
        }
        if !detail.is_empty() {
            lines.push(Line::from(vec![
                Span::raw("     "),
                Span::styled(trunc(&detail, text_w.saturating_sub(5)), t::faint()),
            ]));
        }
    }

    if !app.login_infos.is_empty() {
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled(
            "  重新登录：退出 TUI 后执行 mixly login --platform <平台>",
            t::faint(),
        )));
    }
    f.render_widget(Paragraph::new(lines), inner);
    Some(OverlayZone {
        kind: OverlayKind::Login,
        rect,
        rows: None,
    })
}

/// 凭证过期时间展示：未来 →「YYYY-MM-DD 到期」，过去 →「已于 YYYY-MM-DD 过期」。
fn fmt_expiry(expires_at: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    if now >= expires_at {
        format!("已于 {} 过期", fmt_date(expires_at))
    } else {
        format!("{} 到期", fmt_date(expires_at))
    }
}

/// Unix 秒 → UTC「YYYY-MM-DD」。civil-from-days 算法（Howard Hinnant），
/// 纯函数、不引 chrono，方便测试。
fn fmt_date(unix_secs: i64) -> String {
    let days = unix_secs.div_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

// ── 设置浮层（s 打开 / s 或 Esc 关闭）────────────────────────────────────

/// 设置页：切换优先平台，并展示只读代理与音质状态。
fn draw_settings_overlay(f: &mut Frame, area: Rect, app: &App) -> Option<OverlayZone> {
    let w = 72.min(area.width.saturating_sub(4));
    let h = 11.min(area.height.saturating_sub(2));
    let rect = centered_rect(area, w, h, 34, 8)?;
    let inner = overlay_block(
        f,
        rect,
        Span::styled(" 设置 ", t::bold_accent()),
        " j/k 选择 · Enter 切换 · s 或 Esc 关闭 ",
        t::line(),
    );

    let proxy = if app.proxy_active {
        "已启用"
    } else {
        "未启用（直连）"
    };
    let mut lines = vec![Line::raw("")];
    for (i, item) in SettingItem::ALL.into_iter().enumerate() {
        let (mark, label) = if i == app.settings_cursor {
            (" ▸ ", t::bold_accent())
        } else {
            ("   ", t::dim())
        };
        lines.push(Line::from(vec![
            Span::styled(format!("{mark}{}   ", item.label()), label),
            Span::styled(
                cell(item.value(app), 8),
                Style::default()
                    .fg(t::SAGE_DEEP())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(item.hint(), t::faint()),
        ]));
    }
    lines.extend([
        Line::raw(""),
        Line::from(Span::styled(
            format!("   代理 {proxy} · 音质 {}（只读）", app.quality.as_str()),
            t::faint(),
        )),
        Line::raw(""),
        Line::from(Span::styled(
            "   登录/退出请在 TUI 外执行 mixly login/logout --platform <平台>",
            t::faint(),
        )),
    ]);
    f.render_widget(Paragraph::new(lines), inner);

    Some(OverlayZone {
        kind: OverlayKind::Settings,
        rect,
        rows: None,
    })
}

// ── 帮助浮层（? / F1 打开，? 或 Esc 关闭）──────────────────────────────────

/// 全部快捷键：每行左右两组（按键, 说明）。宽屏按两栏排，窄屏拆成单列。
const HELP_ROWS: [(&str, &str, &str, &str); 15] = [
    ("j / k", "上下移动", "/", "搜索三平台"),
    ("Tab / ]", "切歌单/搜索源/分P焦点", "a", "选歌单加入"),
    ("[", "反向切歌单/搜索源", "Ctrl+a", "整个视频选歌单加入"),
    ("d / x", "删歌 / 删歌单(二确认)", "右键", "上下文菜单"),
    ("Enter", "播放选中", "Ctrl+↑↓", "歌单内调序"),
    ("o / e", "下一首播放 / 加入队列", "t", "显示 / 隐藏歌词翻译"),
    ("空格", "暂停/继续（可点击）", "u", "播放队列浮层"),
    ("n / b", "下一首/上一首", "p", "分 P 面板"),
    (
        "h / l",
        "进度 ±5s（可拖进度条）",
        "m",
        "循环模式（可点/右键选）",
    ),
    ("+ / -", "音量 ±5（可点音量格）", "v", "列表 / 播放页"),
    ("i", "登录状态", "s", "设置（平台/响度/翻译）"),
    ("双击", "播放歌曲/分P", "单击", "选中歌曲/分P/标签"),
    ("滚轮", "滚动列表", "c / r", "新建(可贴链接)/重命名"),
    (
        "粘贴",
        "输入框内多行并成一行",
        "底栏 ?",
        "点击也能打开本帮助",
    ),
    ("Esc / q", "返回歌单 / 退出", "? / F1", "全部快捷键"),
];

/// 帮助浮层。放得下就用原来的宽屏两栏版；宽或高不够时换成紧凑单列、可滚动。
/// 返回 (命中区, 最大可滚动行数)，后者供调用方把滚动量夹到合法范围。
fn draw_help(f: &mut Frame, area: Rect, scroll: usize) -> (Option<OverlayZone>, usize) {
    // 列宽按显示宽度（中文占 2 格）计：cell() 负责截断 + 补齐，
    // 不能用 `{:<w$}` —— 它按字符数补，中文会把列顶歪。
    const K_W: usize = 8; // 按键列
    const D_W: usize = 24; // 说明列（最长「删歌 / 删歌单(二确认)」23 格）
    const INDENT: &str = "  ";
    const GAP: &str = "  "; // 左右两组之间的间隔
    const D2_W: usize = 26;

    let prefix_w = INDENT.len() + K_W + D_W + GAP.len() + K_W;
    let w = (prefix_w + D2_W + 2) as u16; // +2 边框
    let h = HELP_ROWS.len() as u16 + 3; // 顶部空行 + 上下边框
    if area.width < w + 4 || area.height < h + 2 {
        return draw_help_compact(f, area, scroll);
    }
    let Some(rect) = centered_rect(area, w, h, 0, 0) else {
        return (None, 0);
    };

    let inner = overlay_block(
        f,
        rect,
        Span::styled(" 快捷键 ", t::bold_accent()),
        " ? / F1 或 Esc 关闭 ",
        t::line(),
    );

    let d2_w = (inner.width as usize).saturating_sub(prefix_w);
    let mut lines: Vec<Line> = vec![Line::raw("")];
    for (k1, d1, k2, d2) in HELP_ROWS {
        lines.push(Line::from(vec![
            Span::raw(INDENT),
            Span::styled(cell(k1, K_W), t::bold_accent()),
            Span::styled(cell(d1, D_W), t::dim()),
            Span::raw(GAP),
            Span::styled(
                cell(k2, K_W),
                Style::default()
                    .fg(t::SAGE_DEEP())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(cell(d2, d2_w), t::dim()),
        ]));
    }
    f.render_widget(Paragraph::new(lines), inner);
    (
        Some(OverlayZone {
            kind: OverlayKind::Help,
            rect,
            rows: None,
        }),
        0,
    )
}

/// 窄窗 / 矮窗下的帮助：一行一条「按键 说明」，内容比窗口高就滚动（j/k、方向键、滚轮），
/// 右侧滚动条标出位置。
fn draw_help_compact(f: &mut Frame, area: Rect, scroll: usize) -> (Option<OverlayZone>, usize) {
    const K_W: usize = 9;
    let entries: Vec<(&str, &str)> = HELP_ROWS
        .iter()
        .flat_map(|(k1, d1, k2, d2)| [(*k1, *d1), (*k2, *d2)])
        .collect();

    let w = 46.min(area.width.saturating_sub(2));
    let h = (entries.len() as u16 + 2).min(area.height.saturating_sub(2));
    let Some(rect) = centered_rect(area, w, h, 14, 3) else {
        return (None, 0);
    };
    let view_h = (h - 2) as usize;
    let max_scroll = entries.len().saturating_sub(view_h);
    let scroll = scroll.min(max_scroll);
    let footer = if max_scroll > 0 {
        " j/k 滚动 · Esc 关闭 "
    } else {
        " ? 或 Esc 关闭 "
    };
    let inner = overlay_block(
        f,
        rect,
        Span::styled(" 快捷键 ", t::bold_accent()),
        footer,
        t::line(),
    );

    let bar = u16::from(max_scroll > 0);
    let desc_w = (inner.width.saturating_sub(bar) as usize).saturating_sub(1 + K_W);
    let lines: Vec<Line> = entries
        .iter()
        .skip(scroll)
        .take(view_h)
        .map(|(key, desc)| {
            Line::from(vec![
                Span::raw(" "),
                Span::styled(cell(key, K_W), t::bold_accent()),
                Span::styled(cell(desc, desc_w), t::dim()),
            ])
        })
        .collect();
    f.render_widget(Paragraph::new(lines), inner);
    if max_scroll > 0 {
        let mut state = ScrollbarState::new(max_scroll).position(scroll);
        f.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .begin_symbol(None)
                .end_symbol(None)
                .track_symbol(Some("│"))
                .thumb_symbol("█")
                .track_style(t::line())
                .thumb_style(Style::default().fg(t::ACCENT())),
            inner,
            &mut state,
        );
    }
    (
        Some(OverlayZone {
            kind: OverlayKind::Help,
            rect,
            rows: None,
        }),
        max_scroll,
    )
}

// ── 工具 ────────────────────────────────────────────────────────────────

/// 左右两组 span 两端对齐，中间补空格。
fn spread<'a>(left: Vec<Span<'a>>, right: Vec<Span<'a>>, width: u16) -> Line<'a> {
    let used: usize = left.iter().chain(right.iter()).map(|s| s.width()).sum();
    let pad = (width as usize).saturating_sub(used);
    let mut spans = left;
    spans.push(Span::raw(" ".repeat(pad)));
    spans.extend(right);
    Line::from(spans)
}

/// 截断到 `w` 格再右补空格，输出宽度恒为 `w` —— 表格列靠这个对齐。
fn cell(s: &str, w: usize) -> String {
    let text = trunc(s, w);
    let pad = w.saturating_sub(str_width(&text));
    format!("{text}{}", " ".repeat(pad))
}

/// 同上但右对齐。不能用 `{:>w$}`：那个按字符数补，
/// 「时长」是 2 个字符却占 4 格，会把列撑爆。
fn cell_right(s: &str, w: usize) -> String {
    let text = trunc(s, w);
    let pad = w.saturating_sub(str_width(&text));
    format!("{}{text}", " ".repeat(pad))
}

/// 让选中项尽量居中的窗口起点。
fn window_start(cursor: usize, total: usize, view_h: usize) -> usize {
    if total <= view_h || view_h == 0 {
        return 0;
    }
    cursor.saturating_sub(view_h / 2).min(total - view_h)
}

fn render_list_at(f: &mut Frame, area: Rect, items: Vec<ListItem>, cursor: usize, start: usize) {
    let mut state = ListState::default();
    state.select(Some(cursor));
    *state.offset_mut() = start;
    f.render_stateful_widget(List::new(items), area, &mut state);
}

/// 进度条在行内的起始列：1 格缩进 + 左侧时间列（`{:>5} `）。
/// `{:>5}` 只补宽不截断，超过 99:59 的时长会撑到 6 格，所以按实际宽度算。
fn progress_bar_col(pos: f64) -> u16 {
    (1 + str_width(&format!("{:>5} ", fmt_time(pos)))) as u16
}

pub(crate) fn fmt_time(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "0:00".into();
    }
    let s = secs as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

fn fmt_ms(ms: Option<u64>) -> String {
    match ms {
        Some(ms) if ms > 0 => fmt_time(ms as f64 / 1000.0),
        _ => "--:--".into(),
    }
}

fn str_width(s: &str) -> usize {
    UnicodeWidthStr::width(s)
}

/// 截到 `max` 宽，保留末尾（前面用「…」代替）。
fn tail(s: &str, max: usize) -> String {
    if str_width(s) <= max {
        return s.to_string();
    }
    let mut start = s.len();
    let mut used = 1; // 「…」
    for (i, c) in s.char_indices().rev() {
        used += c.width().unwrap_or(0);
        if used > max {
            break;
        }
        start = i;
    }
    if max == 0 {
        return String::new();
    }
    format!("…{}", &s[start..])
}

/// 按终端列宽截断，超出补 `…`。
fn trunc(s: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    if str_width(s) <= max {
        return s.to_string();
    }
    let mut out = String::new();
    let mut w = 0;
    for c in s.chars() {
        let cw = UnicodeWidthChar::width(c).unwrap_or(0);
        if w + cw > max.saturating_sub(1) {
            break;
        }
        out.push(c);
        w += cw;
    }
    out.push('…');
    out
}
/// 跑马灯时钟：从 epoch 起每 250ms 走一显示格，开头先静止几拍再滚动。
fn marquee_phase(epoch: Instant, now: Instant) -> usize {
    ((now.saturating_duration_since(epoch).as_millis() / MARQUEE_FRAME_MS) as usize)
        .saturating_sub(MARQUEE_DWELL)
}

/// 超长名字的横向滚动：放得下就原样返回；否则在「名字 + 间隔」的循环上取一个
/// 宽度恰好为 max、随 phase（单位：显示格）滑动的窗口。宽字符不被切半：左边界
/// 切进字符中间补空格，右边界放不下整个字符也补空格，所以输出宽度恒等于 max。
fn marquee(s: &str, max: usize, phase: usize) -> String {
    if max == 0 {
        return String::new();
    }
    if str_width(s) <= max {
        return s.to_string();
    }
    // 展开成显示格序列：宽字符占头格 Some(c) + 续格 None
    let cycle = format!("{s}{MARQUEE_GAP}");
    let mut cells: Vec<Option<char>> = Vec::new();
    for c in cycle.chars() {
        let w = UnicodeWidthChar::width(c).unwrap_or(0);
        if w == 0 {
            continue;
        }
        cells.push(Some(c));
        for _ in 1..w {
            cells.push(None);
        }
    }
    let total = cells.len();
    let start = phase % total;
    let mut out = String::new();
    let mut i = 0;
    while i < max {
        match cells[(start + i) % total] {
            Some(c) => {
                let cw = UnicodeWidthChar::width(c).unwrap_or(1);
                if i + cw > max {
                    out.push(' ');
                } else {
                    out.push(c);
                }
                i += cw;
            }
            // 窗口左边界正好切进宽字符中间：主字符不可见，补空格占位
            None => {
                out.push(' ');
                i += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{LoginState, LyricsState, Platform, PlatformLoginInfo, Playlist, Quality};
    use crate::playlist::PlayQueue;
    use crate::tui::app::FocusPane;
    use crate::tui::app::LyricAnim;
    use crate::tui::cover::{CoverMode, CoverReply, CoverState};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;
    use std::time::Duration;

    fn width_of(spans: &[Span]) -> usize {
        spans.iter().map(|s| s.width()).sum()
    }

    fn song(name: &str, platform: Platform) -> Song {
        Song {
            platform,
            id: name.into(),
            name: name.into(),
            artists: vec!["周杰伦".into()],
            album: Some("叶惠美".into()),
            duration_ms: Some(269_000),
            cover_url: None,
        }
    }

    fn demo_app() -> App {
        let songs: Vec<Song> = ["晴天", "海阔天空", "夜空中最亮的星", "My Jinji"]
            .iter()
            .map(|n| song(n, Platform::Netease))
            .collect();
        let playlists = vec![
            Playlist {
                id: "a".into(),
                name: "我的收藏".into(),
                songs: songs.clone(),
                created_at: 0,
                updated_at: 0,
            },
            Playlist {
                id: "b".into(),
                name: "通勤路上".into(),
                songs: vec![],
                created_at: 0,
                updated_at: 0,
            },
        ];
        let mut app = App::new(playlists, Platform::Qq, Quality::Exhigh);
        app.song_cursor = 1;
        app.search_results = crate::tui::app::SearchResults {
            music: vec![song("搜索命中", Platform::Qq)],
            bilibili: Vec::new(),
        };
        app.queue = PlayQueue::from_songs(songs);
        app.snap = crate::player::PlaybackSnapshot {
            time_pos: 120.0,
            duration: 269.0,
            paused: false,
            volume: Some(65.0),
            eof: false,
        };
        app.status_message = "正在播放 晴天".into();
        app.login_netease = true;
        app.login_qq = true;
        app
    }

    /// 把 TestBackend 缓冲区里的可见文本拼出来，供内容断言用。
    /// 宽字符（CJK）占两个单元格，要按显示宽度跳过续格，否则中文会被空格拆开。
    fn buffer_text(term: &Terminal<TestBackend>) -> String {
        let buf = term.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            let mut x = 0u16;
            while x < buf.area.width {
                let sym = buf[(x, y)].symbol();
                out.push_str(sym);
                x += UnicodeWidthStr::width(sym).max(1) as u16;
            }
            out.push('\n');
        }
        out
    }

    /// ratatui 会在越界的 Rect 上 panic，而这里的布局全是手算的减法。
    /// 两种视图 × 各种终端尺寸 × 几个浮层组合都渲染一遍，跑得完就说明没算穿。
    #[test]
    fn every_view_renders_at_any_terminal_size() {
        let sizes = [
            (120u16, 34u16), // 常规
            (200, 60),       // 大屏
            (80, 24),        // 标准最小
            (60, 15),        // 窄
            (40, 10),        // 极窄
            (20, 8),         // 荒谬
        ];
        for (w, h) in sizes {
            for view in [ViewMode::List, ViewMode::Play] {
                for (queue, help, searching, login) in [
                    (false, false, false, false),
                    (true, false, false, false),
                    (false, true, false, false),
                    (false, false, true, false),
                    (false, false, false, true),
                ] {
                    let mut app = demo_app();
                    app.view = view;
                    app.show_queue = queue;
                    app.show_help = help;
                    app.show_login = login;
                    if searching {
                        app.focus = FocusPane::Search;
                    }
                    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
                    term.draw(|f| draw(f, &mut app))
                        .unwrap_or_else(|e| panic!("{w}x{h} {view:?} 渲染失败: {e}"));
                }
            }
        }
    }

    /// 浮层阴影：只压暗浮层右下外侧的格子、不改字符；命中区仍是浮层本体。
    #[test]
    fn overlay_shadow_dims_cells_outside_the_rect_only() {
        let mut app = demo_app();
        app.view = ViewMode::Play;
        let (plain, _) = render(&mut app, 120, 34);
        app.show_settings = true;
        let (term, _) = render(&mut app, 120, 34);
        let (plain, buf) = (plain.backend().buffer(), term.backend().buffer());

        let rect = app.hits.overlays[0].rect;
        assert_eq!(app.hits.overlays.len(), 1);
        let shadow = rect.offset(SHADOW_OFFSET);
        for pos in buf.area.positions() {
            let (was, now) = (&plain[pos], &buf[pos]);
            // 底栏提示随焦点换内容，不参与比较
            if rect.contains(pos) || pos.y == 33 {
                continue;
            }
            assert_eq!(was.symbol(), now.symbol(), "浮层外的字符不能变: {pos}");
            if shadow.contains(pos) {
                assert_eq!(now.bg, t::shaded(was.bg), "{pos}");
                assert_eq!(now.fg, t::shaded(was.fg), "{pos}");
            } else {
                assert_eq!((was.fg, was.bg), (now.fg, now.bg), "阴影外不能变: {pos}");
            }
        }
        assert_ne!(t::shaded(t::BG()), t::BG(), "阴影看得见");
    }

    /// 右键菜单贴着窗口右下角、浮层占满整屏时，阴影被裁掉而不是越界 panic。
    #[test]
    fn overlay_shadow_is_clipped_at_the_screen_edge() {
        for (w, h) in [(120u16, 34u16), (40, 14), (24, 12), (12, 6), (4, 3), (1, 1)] {
            let mut app = demo_app();
            app.show_help = true;
            app.show_settings = true;
            app.context_menu = Some(crate::tui::app::ContextMenu {
                anchor: (w - 1, h - 1),
                target: crate::tui::app::MenuTarget::PlayMode,
                cursor: 0,
            });
            render(&mut app, w, h);
        }
        let mut term = Terminal::new(TestBackend::new(20, 8)).unwrap();
        term.draw(|f| {
            let area = f.area();
            overlay_block(f, area, Span::raw(""), "", t::line());
        })
        .unwrap();
    }

    fn render(app: &mut App, w: u16, h: u16) -> (Terminal<TestBackend>, String) {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| draw(f, app))
            .unwrap_or_else(|e| panic!("{w}x{h} 渲染失败: {e}"));
        let text = buffer_text(&term);
        (term, text)
    }

    /// 最后一行（底栏）的文本
    fn hint_row(text: &str) -> String {
        text.lines().last().unwrap_or("").to_string()
    }

    fn has_braille(text: &str) -> bool {
        text.chars().any(|c| ('\u{2801}'..='\u{28FF}').contains(&c))
    }

    /// 底栏提示跟着焦点换内容。
    #[test]
    fn hints_follow_the_current_focus() {
        let mut app = demo_app();
        let row = hint_row(&render(&mut app, 120, 34).1);
        for want in ["j/k 移动", "Enter 播放", "d 删除", "? 帮助"] {
            assert!(row.contains(want), "歌单列表缺「{want}」: {row}");
        }

        app.focus = FocusPane::Search;
        let row = hint_row(&render(&mut app, 120, 34).1);
        assert!(
            row.contains("a 加入歌单") && row.contains("Tab 切源"),
            "{row}"
        );
        assert!(!row.contains("d 删除"), "搜索结果不能删除: {row}");

        app.parts = Some(crate::api::VideoParts {
            bvid: "BV1xx411c7mD".into(),
            title: "示例合集".into(),
            author: "UP".into(),
            tname: None,
            pic: None,
            parts: (1..=3)
                .map(|i| crate::api::VideoPart {
                    page: i,
                    cid: i as u64,
                    part: format!("第 {i} 讲"),
                    duration_ms: None,
                })
                .collect(),
        });
        app.parts_focused = true;
        let row = hint_row(&render(&mut app, 120, 34).1);
        assert!(
            row.contains("j/k 选 P") && row.contains("a 加此 P"),
            "{row}"
        );
        app.parts_focused = false;
        let row = hint_row(&render(&mut app, 120, 34).1);
        assert!(row.contains("Tab 进分 P 面板"), "{row}");
        app.parts = None;

        app.view = ViewMode::Play;
        let row = hint_row(&render(&mut app, 120, 34).1);
        assert!(
            row.contains("空格 暂停") && row.contains("n/b 切歌"),
            "{row}"
        );
        assert!(!row.contains("j/k 移动"), "播放页没有列表可移动: {row}");

        app.input_mode = InputMode::Search;
        let row = hint_row(&render(&mut app, 120, 34).1);
        assert!(row.contains("Enter 确认") && row.contains("粘贴"), "{row}");
        assert!(app.hits.help_hint.is_none(), "输入时底栏入口不可点");
    }

    /// 复现：原来的底栏是一整行文字从右边截断，「? 全部快捷键」排在最后，
    /// 窄窗下最先消失。现在帮助入口固定在右端，再窄也在，而且可点。
    #[test]
    fn narrow_window_keeps_help_entry_and_its_hit_zone() {
        for w in [80u16, 40, 24, 12] {
            for view in [ViewMode::List, ViewMode::Play] {
                let mut app = demo_app();
                app.view = view;
                let (term, text) = render(&mut app, w, 15);
                let row = hint_row(&text);
                assert!(
                    row.contains("? 帮助"),
                    "{w} 列 {view:?} 丢了帮助入口: {row:?}"
                );

                let zone = app.hits.help_hint.expect("帮助入口应登记命中区");
                assert_eq!(zone.x + zone.width, w, "入口贴右端");
                assert_eq!(zone.y, 14);
                let buf = term.backend().buffer();
                let under: String = (zone.x..zone.x + zone.width)
                    .map(|x| buf[(x, zone.y)].symbol())
                    .collect();
                assert!(under.contains('?'), "命中区没盖住入口: {under:?}");
            }
        }
        // 40 列还放得下最常用的两条
        let mut app = demo_app();
        let row = hint_row(&render(&mut app, 40, 15).1);
        assert!(
            row.contains("j/k 移动") && row.contains("Enter 播放"),
            "{row}"
        );
    }

    /// 宽屏保留两栏帮助；窄 / 矮窗口换成单列，可滚动到最后一条。
    #[test]
    fn help_is_two_columns_when_wide_and_scrollable_single_column_when_narrow() {
        let mut app = demo_app();
        app.show_help = true;
        let text = render(&mut app, 120, 34).1;
        assert!(
            text.lines()
                .any(|l| l.contains("上下移动") && l.contains("搜索三平台")),
            "宽屏应左右两栏同排: {text}"
        );
        assert!(text.contains("全部快捷键"), "宽屏一屏显示全部");

        // 窄窗：单列，一屏放不下
        let text = render(&mut app, 50, 12).1;
        assert!(text.contains("上下移动"), "{text}");
        assert!(
            !text
                .lines()
                .any(|l| l.contains("上下移动") && l.contains("搜索三平台")),
            "窄窗应拆成单列: {text}"
        );
        assert!(!text.contains("全部快捷键"), "最后一条此时在窗口外");
        assert!(text.contains("j/k 滚动"), "要提示可以滚动: {text}");

        // 往下滚一行：第一条滚出去
        app.help_scroll = 1;
        let text = render(&mut app, 50, 12).1;
        assert!(
            !text.contains("上下移动") && text.contains("搜索三平台"),
            "{text}"
        );

        // 滚过头会被夹在末尾，最后一条可见
        app.help_scroll = 999;
        let text = render(&mut app, 50, 12).1;
        assert_eq!(app.help_scroll, HELP_ROWS.len() * 2 - 8, "50x12 可视 8 行");
        assert!(text.contains("全部快捷键"), "{text}");

        // 够宽但太矮同样走单列；回到宽屏后滚动量归零
        let text = render(&mut app, 120, 12).1;
        assert!(text.contains("j/k 滚动"), "{text}");
        render(&mut app, 120, 34);
        assert_eq!(app.help_scroll, 0);

        for (w, h) in [(40u16, 10u16), (20, 8), (16, 5), (8, 3)] {
            render(&mut app, w, h);
        }
    }

    /// 转圈跟单调时钟走：播放进度不动（加载中）它也在转；减少动态效果时是静态符号。
    #[test]
    fn spinner_runs_on_monotonic_clock_and_respects_reduce_motion() {
        let mut app = demo_app();
        app.snap.paused = true;
        assert_eq!(spinner(&app), "·", "暂停且无请求：静止");

        app.search.begin("晴天", Platform::Qq, true); // 有请求在等
        let before = spinner(&app);
        app.now += Duration::from_millis(100);
        let after = spinner(&app);
        assert_ne!(before, after, "time_pos 没变，转圈也要前进");

        app.reduce_motion = true;
        assert_eq!(spinner(&app), "…");
        app.now += Duration::from_millis(100);
        assert_eq!(spinner(&app), "…", "减少动态效果：不转");
        app.search.reset();
        app.snap.paused = false;
        assert_eq!(spinner(&app), "♪");
    }

    fn line_texts(lines: &[Line]) -> Vec<String> {
        lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
                    .trim()
                    .to_string()
            })
            .collect()
    }

    /// 歌词换行：前半程停在差一格的中间位置（上滑），后半程到位并变色，结束后与静态一致。
    #[test]
    fn lyric_change_slides_then_settles() {
        let mut app = demo_app();
        app.lyrics = LyricsState {
            lines: (0..6).map(|i| (i as f64, format!("第{i}行"))).collect(),
            current_index: Some(3),
            ..Default::default()
        };
        let settled = lyric_lines(&app, 3, 40);
        assert_eq!(line_texts(&settled), ["第2行", "", "第3行", "", "第4行"]);
        assert_eq!(settled[2].spans[1].style, t::bold_accent());

        app.lyric_anim = Some(LyricAnim {
            at: app.now,
            slide: true,
        });
        app.now += Duration::from_millis(30);
        let mid = lyric_lines(&app, 3, 40);
        assert_eq!(line_texts(&mid), ["", "第2行", "", "第3行", ""]);
        assert_eq!(mid.len(), settled.len(), "行数不变，下面的布局不跳");
        let fg = mid[3].spans[1].style.fg;
        assert!(
            fg != Some(t::ACCENT()) && fg != Some(t::DIM()),
            "颜色在过渡中: {fg:?}"
        );

        app.now += Duration::from_millis(150);
        let late = lyric_lines(&app, 3, 40);
        assert_eq!(line_texts(&late), line_texts(&settled), "后半程已到位");

        app.now += Duration::from_millis(200);
        assert!(app.lyric_progress().is_none());
        let done = lyric_lines(&app, 3, 40);
        assert_eq!(done, settled, "过渡结束后与静态版式完全一致");

        // 只有一行歌词位时不滑动，只变色
        app.lyric_anim = Some(LyricAnim {
            at: app.now,
            slide: true,
        });
        assert_eq!(line_texts(&lyric_lines(&app, 1, 40)), ["第3行"]);
    }

    /// 翻译只占当前行下面的空行：开关翻译不改变行数，也不挪动别的行。
    #[test]
    fn translation_fills_the_gap_below_the_current_line() {
        let mut app = demo_app();
        app.lyrics = LyricsState {
            lines: (0..4).map(|i| (i as f64, format!("line{i}"))).collect(),
            translations: vec![None, Some("第一行".into()), None, None],
            current_index: Some(1),
        };
        assert_eq!(
            line_texts(&lyric_lines(&app, 3, 40)),
            ["line0", "", "line1", "第一行", "line2"]
        );
        app.show_translation = false;
        assert_eq!(
            line_texts(&lyric_lines(&app, 3, 40)),
            ["line0", "", "line1", "", "line2"]
        );
        app.show_translation = true;
        app.lyrics.current_index = Some(2);
        assert_eq!(line_texts(&lyric_lines(&app, 3, 40))[3], "", "这行没有翻译");
    }

    /// 切曲：两种视图里曲目信息都从底色扫入，其余格子（含封面）不动，结束后与静态一致。
    #[test]
    fn track_change_sweeps_only_the_song_info() {
        let url = "https://example.invalid/cover.jpg";
        for view in [ViewMode::Play, ViewMode::List] {
            let mut app = demo_app();
            app.view = view;
            app.snap.paused = true; // 停掉顶栏转圈，只留切曲过渡
            app.cover = CoverState::new(CoverMode::Blocks);
            set_current_cover(&mut app, Some(url));
            load_cover(&mut app, url);
            let settled = render(&mut app, 120, 34).0.backend().buffer().clone();

            app.song_anim = Some(app.now);
            let (first, text) = render(&mut app, 120, 34);
            assert!(text.contains("晴天"), "只改颜色，字还在");
            let rows: Vec<u16> = settled
                .diff(first.backend().buffer())
                .iter()
                .map(|(_, y, cell)| {
                    assert_eq!(cell.fg, cell.bg, "起点看不见字");
                    assert_ne!(cell.symbol(), "▀", "不碰封面");
                    *y
                })
                .collect();
            let span = rows.iter().max().unwrap() - rows.iter().min().unwrap();
            assert_eq!(span, if view == ViewMode::Play { 2 } else { 0 });

            app.now += motion::SONG_ANIM;
            let done = render(&mut app, 120, 34).0;
            assert_eq!(done.backend().buffer(), &settled, "结束后与静态一致");
        }
    }

    /// 浮层打开：第一帧就从背景色开始（不会先闪一下完整的浮层），命中区不受影响，
    /// 结束后与「减少动态效果」下的静态画面完全一致。
    #[test]
    fn overlay_fades_in_from_the_first_frame() {
        let mut still = demo_app();
        still.reduce_motion = true;
        still.show_settings = true;
        let settled = render(&mut still, 120, 34).0.backend().buffer().clone();
        assert!(still.overlay_anim.is_none());

        let mut app = demo_app();
        app.snap.paused = true;
        still.snap.paused = true;
        app.show_settings = true;
        let first = render(&mut app, 120, 34).0.backend().buffer().clone();
        let rect = app.hits.overlays[0].rect;
        assert_eq!(rect, still.hits.overlays[0].rect);
        for (x, y, cell) in settled.diff(&first) {
            if rect.contains(Position::new(x, y)) {
                assert_eq!((cell.fg, cell.bg), (t::BG(), t::BG()), "{x},{y}");
            }
        }

        app.now += motion::OVERLAY_ANIM;
        let done = render(&mut app, 120, 34).0.backend().buffer().clone();
        let left_over = settled.diff(&done);
        assert!(left_over
            .iter()
            .all(|(x, y, _)| !rect.contains(Position::new(*x, *y))));
        assert_ne!(first, done);
    }

    fn set_current_cover(app: &mut App, url: Option<&str>) {
        let mut cur = app.queue.current().cloned().unwrap();
        cur.cover_url = url.map(str::to_string);
        app.queue.update_current(cur);
    }

    fn load_cover(app: &mut App, url: &str) {
        let (generation, url) = app.cover.want(Some(url)).expect("应发起下载");
        let image = image::RgbImage::from_pixel(64, 64, image::Rgb([200, 30, 30]));
        assert!(app.cover.accept(CoverReply {
            generation,
            url,
            image: Ok(image),
        }));
    }

    /// 播放页封面：下载好才显示专辑图；没地址 / 没下完 / 配置关闭回落 Logo；
    /// 窄屏两者都不画，只留文字。
    #[test]
    fn play_page_shows_album_cover_and_falls_back_to_logo() {
        let url = "https://example.invalid/cover.jpg";
        let mut app = demo_app();
        app.view = ViewMode::Play;
        app.snap.paused = true; // 顶栏转圈也是盲文字符，停掉免得干扰判断
        app.cover = CoverState::new(CoverMode::Blocks);
        set_current_cover(&mut app, Some(url));

        // 还没下载完：Logo
        let text = render(&mut app, 120, 34).1;
        assert!(
            has_braille(&text) && !text.contains('▀'),
            "下载完成前应是 Logo"
        );

        // 下载完成：专辑图（半块字符格），Logo 让位
        load_cover(&mut app, url);
        let (term, text) = render(&mut app, 120, 34);
        assert!(text.contains('▀') && !has_braille(&text), "应显示专辑封面");
        let buf = term.backend().buffer();
        let cell = (0..120u16)
            .flat_map(|x| (0..34u16).map(move |y| (x, y)))
            .map(|pos| &buf[pos])
            .find(|c| c.symbol() == "▀")
            .unwrap();
        assert_eq!(cell.fg, ratatui::style::Color::Rgb(200, 30, 30));
        assert!(text.contains("晴天"), "信息块还在");

        // 窄屏：放不下「封面 + 信息块」，只留文字
        let text = render(&mut app, 50, 20).1;
        assert!(!text.contains('▀') && !has_braille(&text), "{text}");
        assert!(text.contains("晴天"));

        // 这首歌没有封面地址：Logo
        set_current_cover(&mut app, None);
        let text = render(&mut app, 120, 34).1;
        assert!(has_braille(&text) && !text.contains('▀'));

        // 配置关闭：即使缓存里有图也用 Logo
        set_current_cover(&mut app, Some(url));
        app.cover.mode = CoverMode::Off;
        let text = render(&mut app, 120, 34).1;
        assert!(has_braille(&text) && !text.contains('▀'));

        // 有封面时各种尺寸都不越界
        app.cover.mode = CoverMode::Blocks;
        for (w, h) in [(200u16, 60u16), (80, 24), (60, 15), (40, 10), (20, 8)] {
            render(&mut app, w, h);
        }
    }

    /// kitty 模式：格子留空、帧后发图；浮层打开时改用字符格并撤掉图，不让图盖住浮层。
    #[test]
    fn kitty_cover_yields_to_overlays() {
        let url = "https://example.invalid/cover.jpg";
        let mut app = demo_app();
        app.view = ViewMode::Play;
        app.cover = CoverState::new(CoverMode::Kitty);
        set_current_cover(&mut app, Some(url));
        load_cover(&mut app, url);

        let text = render(&mut app, 120, 34).1;
        assert!(!text.contains('▀'), "图形协议出图时格子留空");
        let mut out: Vec<u8> = Vec::new();
        app.cover.flush_graphics(&mut out).unwrap();
        assert!(String::from_utf8_lossy(&out).contains("a=T"), "帧后应发图");

        app.show_help = true;
        let text = render(&mut app, 120, 34).1;
        assert!(text.contains('▀'), "浮层打开时退回字符格");
        out.clear();
        app.cover.flush_graphics(&mut out).unwrap();
        assert!(
            String::from_utf8_lossy(&out).contains("a=d"),
            "并撤掉已放的图"
        );
    }

    /// sixel 模式：图是缓冲区里的一格。画面不变时 diff 为空（不重发），浮层打开、切到列表页
    /// 时原来被图占住的每一格都会重画，哪怕新内容是空白——终端里的图靠这个擦掉。
    #[test]
    fn sixel_cover_is_sent_once_and_erased_cell_by_cell() {
        let url = "https://example.invalid/cover.jpg";
        let mut app = demo_app();
        app.view = ViewMode::Play;
        app.snap.paused = true; // 停掉顶栏转圈，让两帧完全相同
        app.cover = CoverState::sixel(ratatui_image::picker::Picker::halfblocks());
        set_current_cover(&mut app, Some(url));
        load_cover(&mut app, url);

        let frame = |app: &mut App| {
            let mut term = Terminal::new(TestBackend::new(120, 34)).unwrap();
            term.draw(|f| draw(f, app)).unwrap().buffer.clone()
        };
        let blocks = frame(&mut app);
        let job = app.cover.next_sixel_job().expect("应请求编码");
        app.cover.accept_sixel(job.run());

        let shown = frame(&mut app);
        let is_image = |c: &ratatui::buffer::Cell| c.symbol().contains("\x1bP");
        assert_eq!(shown.content.iter().filter(|c| is_image(c)).count(), 1);
        let sent = blocks.diff(&shown);
        assert_eq!(sent.iter().filter(|(_, _, c)| is_image(c)).count(), 1);
        let again = frame(&mut app);
        assert!(shown.diff(&again).is_empty(), "画面稳定时不重发");

        // 图占住的格子：左上角那格 + 被标记为跳过的其余格
        let covered: Vec<(u16, u16)> = shown
            .area
            .positions()
            .filter(|p| shown[*p].diff_option != ratatui::buffer::CellDiffOption::None)
            .map(|p| (p.x, p.y))
            .collect();
        assert!(covered.len() > 400, "{}", covered.len());
        let erased_by = |next: &Buffer| {
            let cells: Vec<_> = shown.diff(next).iter().map(|(x, y, _)| (*x, *y)).collect();
            covered.iter().all(|pos| {
                cells.contains(pos)
                    // 宽字符的续格不单独输出，由它左边那格一并覆盖
                    || (pos.0 > 0 && next[(pos.0 - 1, pos.1)].symbol().width() > 1)
            })
        };
        app.show_help = true;
        let overlay = frame(&mut app);
        assert!(
            !overlay.content.iter().any(is_image),
            "浮层打开时退回字符格"
        );
        assert!(erased_by(&overlay));
        app.show_help = false;
        assert!(frame(&mut app).content.iter().any(is_image), "关掉就恢复");

        app.view = ViewMode::List;
        assert!(erased_by(&frame(&mut app)), "切到列表页不留残影");
        app.view = ViewMode::Play;
        set_current_cover(&mut app, None);
        assert!(erased_by(&frame(&mut app)), "换到没有封面的歌不留残影");

        // 各种尺寸都不越界；放不下的尺寸根本不画
        set_current_cover(&mut app, Some(url));
        for (w, h) in [(200u16, 60u16), (80, 24), (60, 15), (40, 10), (20, 8)] {
            render(&mut app, w, h);
            if let Some(job) = app.cover.next_sixel_job() {
                app.cover.accept_sixel(job.run());
            }
            render(&mut app, w, h);
        }
    }

    /// 搜索态标签行显示各平台进度；空列表说明是还在搜还是真没有。
    #[test]
    fn search_view_shows_per_source_progress() {
        let mut app = demo_app();
        app.search_results.clear();
        app.focus = FocusPane::Search;
        let (generation, _) = app.search.begin("晴天", Platform::Qq, false);

        let text = render(&mut app, 120, 34).1;
        for want in [
            "QQ 搜索中",
            "网易云 搜索中",
            "B站 未登录",
            "音乐 0 …",
            "正在搜索「晴天」",
        ] {
            assert!(text.contains(want), "缺「{want}」: {text}");
        }

        assert!(app.search.accept(crate::tui::search::SearchReply {
            generation,
            platform: Platform::Netease,
            result: Ok(vec![song("先到的歌", Platform::Netease)]),
        }));
        app.search_results = app.search.results();
        let text = render(&mut app, 120, 34).1;
        assert!(
            text.contains("网易云 1") && text.contains("QQ 搜索中"),
            "{text}"
        );
        assert!(text.contains("先到的歌"), "快源结果立即上屏");
        assert!(text.contains("音乐 1 …"), "音乐标签下还有平台在等");

        // B 站标签：未登录没发请求，不是「搜索中」
        app.search_tab = SearchTab::Bilibili;
        let text = render(&mut app, 120, 34).1;
        assert!(text.contains("这个来源没有结果"), "{text}");

        for (w, h) in [(80u16, 24u16), (40, 10), (20, 8)] {
            render(&mut app, w, h);
        }
    }

    /// 队列树：同视频分 P 折叠到父行下，含当前曲时展开 前1+当前+后3 窗口。
    #[test]
    fn queue_lines_collapse_bilibili_parts_into_tree() {
        let mut songs = vec![song("普通歌", Platform::Netease)];
        let bvid = "BV1xx411c7mD";
        for p in 1..=10u32 {
            songs.push(Song {
                platform: Platform::Bilibili,
                id: crate::api::canonical_id(bvid, p),
                name: format!("示例合集（P{p}·第{p}讲）"),
                artists: vec!["UP".into()],
                album: None,
                duration_ms: Some(180_000),
                cover_url: None,
            });
        }
        songs.push(song("队尾歌", Platform::Qq));

        // 当前在 P5（队列下标 5）：父行 + 前省 + P4..P8 + 后省
        let lines = build_queue_lines(&songs, 5, 46);
        let texts: Vec<String> = lines
            .iter()
            .map(|(l, _)| l.spans.iter().map(|s| s.content.to_string()).collect())
            .collect();
        assert!(texts[0].contains("普通歌"));
        assert!(texts[1].contains("示例合集"), "父行: {}", texts[1]);
        assert!(texts[2].contains("前 3 P"), "前省略: {}", texts[2]);
        assert!(texts[3].contains("P4·第4讲"), "前一 P: {}", texts[3]);
        assert!(texts[4].contains("P5·第5讲"), "当前 P: {}", texts[4]);
        assert!(texts[5].contains("P6·第6讲"));
        assert!(texts[6].contains("P7·第7讲"));
        assert!(texts[7].contains("P8·第8讲"), "后三 P: {}", texts[7]);
        assert!(texts[8].contains("后 2 P"), "后省略: {}", texts[8]);
        assert!(texts[9].contains("队尾歌"));
        assert_eq!(lines.len(), 10);
        // 当前行标记在 P5 子行上
        assert!(lines[4].1);
        // 树形字符：中间 ├───，窗口最后一行因后面还有 P 也用 ├───
        assert!(texts[3].contains("├───"), "{}", texts[3]);
        assert!(texts[7].contains("├───"), "截断时不用 └: {}", texts[7]);

        // 当前在 P9（下标 9）：窗口到组末尾，最后一行用 └───
        let lines = build_queue_lines(&songs, 9, 46);
        let texts: Vec<String> = lines
            .iter()
            .map(|(l, _)| l.spans.iter().map(|s| s.content.to_string()).collect())
            .collect();
        assert!(
            texts
                .iter()
                .any(|t| t.contains("P10·第10讲") && t.contains("└───")),
            "组末尾应为 └───: {texts:?}"
        );

        // 当前不在组内：该组只留父行
        let lines = build_queue_lines(&songs, 0, 46);
        let texts: Vec<String> = lines
            .iter()
            .map(|(l, _)| l.spans.iter().map(|s| s.content.to_string()).collect())
            .collect();
        assert_eq!(texts.len(), 3, "折叠后只有 普通歌/父行/队尾歌: {texts:?}");
        assert!(texts[1].contains("示例合集"));
    }

    /// 分 P 面板：所有终端尺寸下不 panic，且能列出分 P 标题。
    #[test]
    fn parts_overlay_renders_and_lists_titles() {
        use crate::api::{VideoPart, VideoParts};
        let mut app = demo_app();
        app.parts_focused = true;
        app.parts_cursor = 1;
        app.parts = Some(VideoParts {
            bvid: "BV1xx411c7mD".into(),
            title: "示例合集".into(),
            author: "示例UP主".into(),
            tname: Some("音乐".into()),
            pic: None,
            parts: (1..=50)
                .map(|i| VideoPart {
                    page: i,
                    cid: 700000 + i as u64,
                    part: format!("第 {i} 讲"),
                    duration_ms: Some(180_000),
                })
                .collect(),
        });
        for (w, h) in [(120u16, 34u16), (80, 24), (40, 10)] {
            let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
            term.draw(|f| draw(f, &mut app))
                .unwrap_or_else(|e| panic!("{w}x{h} 分 P 面板渲染失败: {e}"));
        }
        let mut term = Terminal::new(TestBackend::new(120, 34)).unwrap();
        term.draw(|f| draw(f, &mut app)).unwrap();
        let text = buffer_text(&term);
        assert!(text.contains("分 P"), "面板标题应出现: {text}");
        assert!(text.contains("第 2 讲"), "选中行应出现: {text}");
    }

    /// 歌单选择浮层：所有终端尺寸下不 panic，且列出歌单名与歌曲数。
    #[test]
    fn add_picker_overlay_renders_and_lists_playlists() {
        let mut app = demo_app();
        app.add_picker_cursor = 1;
        app.pending_add = vec![song("搜索命中", Platform::Qq)];
        for (w, h) in [(120u16, 34u16), (80, 24), (40, 10)] {
            let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
            term.draw(|f| draw(f, &mut app))
                .unwrap_or_else(|e| panic!("{w}x{h} 歌单选择浮层渲染失败: {e}"));
        }
        let mut term = Terminal::new(TestBackend::new(120, 34)).unwrap();
        term.draw(|f| draw(f, &mut app)).unwrap();
        let text = buffer_text(&term);
        assert!(text.contains("加入歌单"), "浮层标题应出现: {text}");
        assert!(text.contains("我的收藏"), "歌单名应出现: {text}");
        assert!(text.contains("通勤路上"), "歌单名应出现: {text}");
    }

    /// 登录浮层要能把三种状态、账号和过期时间全部摆出来。
    #[test]
    fn login_overlay_shows_platform_states() {
        let mut app = demo_app();
        app.show_login = true;
        app.login_infos = vec![
            PlatformLoginInfo {
                platform: Platform::Netease,
                state: LoginState::LoggedIn,
                account: None,
                expires_at: Some(4_102_444_800), // 2100-01-01
                note: None,
            },
            PlatformLoginInfo {
                platform: Platform::Qq,
                state: LoginState::NotLoggedIn,
                account: None,
                expires_at: None,
                note: Some("退出 TUI 后执行 mixly login --platform qq".into()),
            },
            PlatformLoginInfo {
                platform: Platform::Bilibili,
                state: LoginState::Expired,
                account: Some("测试UP".into()),
                expires_at: Some(1_600_000_000), // 2020-09-13
                note: Some("平台校验未通过（登录已失效），请重新扫码登录".into()),
            },
        ];
        let mut term = Terminal::new(TestBackend::new(120, 34)).unwrap();
        term.draw(|f| draw(f, &mut app)).unwrap();
        let text = buffer_text(&term);
        assert!(text.contains("登录状态"), "缺标题: {text}");
        assert!(text.contains("已登录"), "缺已登录: {text}");
        assert!(text.contains("未登录"), "缺未登录: {text}");
        assert!(text.contains("已失效"), "缺已失效: {text}");
        assert!(text.contains("测试UP"), "缺账号名: {text}");
        assert!(text.contains("2100-01-01 到期"), "缺未来到期时间: {text}");
        assert!(
            text.contains("已于 2020-09-13 过期"),
            "缺已过期时间: {text}"
        );
    }

    /// 拉取中、还没拿到任何结果时要有明确的加载提示。
    #[test]
    fn login_overlay_shows_loading_hint_before_first_fetch() {
        let mut app = demo_app();
        app.show_login = true;
        app.login_task = None; // 无任务：提示按 i 重新检查
        let mut term = Terminal::new(TestBackend::new(120, 34)).unwrap();
        term.draw(|f| draw(f, &mut app)).unwrap();
        assert!(buffer_text(&term).contains("按 i 重新检查"));
    }

    /// 播放页的封面 + 信息块要作为一个整体水平居中。
    /// 宽终端上尤其重要 —— 右栏一旦无上限就会把内容全顶到左边、右半屏空着。
    #[test]
    fn play_body_is_horizontally_centered() {
        for w in [100u16, 140, 200, 260] {
            let mut app = demo_app();
            app.view = ViewMode::Play;
            let h = 40;
            let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
            term.draw(|f| draw(f, &mut app)).unwrap();
            let buf = term.backend().buffer();

            // 只看主体区（跳过顶栏 2 行、底部分隔 + 快捷键 2 行）
            let mut min_x = w;
            let mut max_x = 0u16;
            for y in 2..(h - 2) {
                for x in 0..w {
                    if buf[(x, y)].symbol().trim().is_empty() {
                        continue;
                    }
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                }
            }
            assert!(max_x >= min_x, "宽度 {w}: 主体区什么都没画");
            let left = min_x;
            let right = w - 1 - max_x;
            assert!(
                left.abs_diff(right) <= 4,
                "宽度 {w}: 左右留白差太多 左={left} 右={right}（没居中）"
            );
            assert!(left > 0, "宽度 {w}: 内容贴着左边缘，说明右栏又把宽度吃光了");
        }
    }

    /// 空状态：没有歌单、没有队列、音量未知 —— 首次启动就是这个样子。
    #[test]
    fn empty_state_renders() {
        let mut app = demo_app();
        app.playlists.clear();
        app.search_results.clear();
        app.queue = PlayQueue::default();
        app.snap = crate::player::PlaybackSnapshot::default();
        for view in [ViewMode::List, ViewMode::Play] {
            app.view = view;
            let mut term = Terminal::new(TestBackend::new(120, 34)).unwrap();
            term.draw(|f| draw(f, &mut app)).expect("空状态渲染失败");
        }
    }

    #[test]
    #[ignore]
    fn dump_frames() {
        for (label, view, queue) in [
            ("列表页", ViewMode::List, false),
            ("列表页 + 队列浮层", ViewMode::List, true),
            ("播放页", ViewMode::Play, false),
        ] {
            let mut app = demo_app();
            app.view = view;
            app.show_queue = queue;
            let mut term = Terminal::new(TestBackend::new(120, 34)).unwrap();
            term.draw(|f| draw(f, &mut app)).unwrap();
            println!("\n===== {label} (120x34) =====");
            let buf = term.backend().buffer();
            for y in 0..buf.area.height {
                let mut line = String::new();
                let mut x = 0u16;
                while x < buf.area.width {
                    let sym = buf[(x, y)].symbol();
                    line.push_str(sym);
                    x += UnicodeWidthStr::width(sym).max(1) as u16;
                }
                println!("{}", line.trim_end());
            }
        }
    }

    #[test]
    fn long_input_keeps_its_end_visible() {
        assert_eq!(tail("abc", 5), "abc");
        assert_eq!(tail("abcdef", 4), "…def");
        assert_eq!(tail("一二三", 5), "…二三");
        assert_eq!(tail("一二三", 4), "…三");
        assert_eq!(tail("abc", 0), "");
        let mut app = demo_app();
        app.input_mode = InputMode::CreatePlaylist;
        app.input_buffer = format!("https://music.163.com/{}?id=42", "x".repeat(200));
        let (_, text) = render(&mut app, 80, 24);
        assert!(text.lines().next().unwrap().contains("?id=42▏"));
    }

    #[test]
    fn trunc_respects_cjk_width() {
        assert_eq!(str_width("晴天"), 4);
        assert_eq!(trunc("晴天", 4), "晴天");
        assert!(str_width(&trunc("周杰伦的歌单", 6)) <= 6);
    }

    #[test]
    fn marquee_passthrough_when_fits() {
        assert_eq!(marquee("晴天", 10, 3), "晴天");
        assert_eq!(marquee("晴天", 4, 0), "晴天");
        assert_eq!(marquee("abc", 0, 5), "");
    }

    #[test]
    fn marquee_scrolls_full_cycle_at_exact_width() {
        // 「周杰伦最长的电影」16 格 + 4 格间隔 = 20 格循环
        let name = "周杰伦最长的电影";
        // 任意相位输出宽度都恰好等于窗口宽（宽字符不会被切半）
        for phase in 0..20 {
            assert_eq!(str_width(&marquee(name, 8, phase)), 8, "phase={phase}");
        }
        assert_eq!(marquee(name, 8, 0), "周杰伦最");
        assert_eq!(marquee(name, 8, 8), "长的电影");
        // 越过结尾绕回开头：影 + 4 格间隔 + 周
        assert_eq!(marquee(name, 8, 14), "影    周");
        // 左边界切进宽字符中间时补空格，右边界放不下的宽字符也补空格
        assert_eq!(marquee(name, 8, 1), " 杰伦最 ");
    }

    #[test]
    fn cell_pads_to_exact_width() {
        // 表格对齐的全部依据：无论中英文、无论截断与否，宽度都必须精确等于列宽。
        for (s, w) in [
            ("晴天", 10),
            ("Beyond", 10),
            ("夜空中最亮的星", 6),
            ("", 4),
            ("A", 1),
        ] {
            assert_eq!(str_width(&cell(s, w)), w, "cell({s:?}, {w})");
        }
    }

    #[test]
    fn columns_fit_the_given_width() {
        for w in [60usize, 80, 100, 120, 200] {
            let c = columns(w);
            let total = 1 + NO_W + TAG_W + c.name + c.artist + c.album + DUR_W + 1;
            assert!(total <= w, "width {w}: 列宽合计 {total} 超了");
        }
    }

    #[test]
    fn list_view_records_song_rows_and_playlist_tabs() {
        let mut app = demo_app();
        let mut term = Terminal::new(TestBackend::new(120, 34)).unwrap();
        term.draw(|f| draw(f, &mut app)).unwrap();

        // 两个歌单 = 两个标签命中区；第二个标签的区域里确实是它的名字
        assert_eq!(app.hits.playlist_tabs.len(), 2);
        let (tab_rect, tab_idx) = app.hits.playlist_tabs[1];
        assert_eq!(tab_idx, 1);
        let buf = term.backend().buffer();
        let tab_text: String = (tab_rect.x..tab_rect.x + tab_rect.width)
            .map(|x| buf[(x, tab_rect.y)].symbol())
            .collect();
        // 宽字符的占位格会读出空格，去空格后再比
        let tab_text = tab_text.replace(' ', "");
        assert!(
            tab_text.contains("通勤路上"),
            "标签命中区没盖住歌单名: {tab_text}"
        );

        // 主列表：4 首歌不滚动，first_row = 0；点屏幕行 y+1 应映射到数据下标 1
        let rows = app.hits.song_rows.expect("列表页应记录主列表命中区");
        assert_eq!(rows.len, 4);
        assert_eq!(rows.first_row, 0);
        assert_eq!(rows.index_at(rows.area.x + 5, rows.area.y + 1), Some(1));
    }

    /// 搜索态：标签行换成「音乐 / B站」两个源标签，各自带命中区，可点击切源。
    #[test]
    fn search_view_shows_two_source_tabs_with_hit_zones() {
        let mut app = demo_app();
        app.focus = FocusPane::Search;
        app.search_results.bilibili = vec![song("B站视频", Platform::Bilibili)];
        let mut term = Terminal::new(TestBackend::new(120, 34)).unwrap();
        term.draw(|f| draw(f, &mut app)).unwrap();

        // 两个源标签命中区，顺序固定 音乐 → B站
        assert_eq!(app.hits.search_tabs.len(), 2);
        assert_eq!(app.hits.search_tabs[0].1, SearchTab::Music);
        assert_eq!(app.hits.search_tabs[1].1, SearchTab::Bilibili);
        // 搜索态不记录歌单标签命中区
        assert!(app.hits.playlist_tabs.is_empty());

        let buf = term.backend().buffer();
        let tab_text = |i: usize| {
            let (rect, _) = app.hits.search_tabs[i];
            (rect.x..rect.x + rect.width)
                .map(|x| buf[(x, rect.y)].symbol())
                .collect::<String>()
                .replace(' ', "")
        };
        assert!(tab_text(0).contains("音乐"), "音乐标签: {}", tab_text(0));
        assert!(tab_text(1).contains("B站"), "B站标签: {}", tab_text(1));

        // 主列表显示当前源（音乐）的 1 首结果；切到 B站 源后换内容
        assert_eq!(app.hits.song_rows.unwrap().len, 1);
        app.search_tab = SearchTab::Bilibili;
        term.draw(|f| draw(f, &mut app)).unwrap();
        let text = buffer_text(&term);
        assert!(text.contains("B站视频"), "切源后应显示 B站 结果");
    }

    #[test]
    fn empty_search_keeps_search_view_and_focus_consistent() {
        let mut app = demo_app();
        app.focus = FocusPane::Search;
        app.search_results.clear();
        let mut term = Terminal::new(TestBackend::new(120, 34)).unwrap();
        term.draw(|f| draw(f, &mut app)).unwrap();

        assert!(app.searching());
        assert_eq!(app.hits.search_tabs.len(), 2);
        assert!(app.hits.playlist_tabs.is_empty());
    }

    #[test]
    fn progress_hit_rect_covers_the_knob_in_both_views() {
        for view in [ViewMode::List, ViewMode::Play] {
            let mut app = demo_app();
            app.view = view;
            let mut term = Terminal::new(TestBackend::new(120, 34)).unwrap();
            term.draw(|f| draw(f, &mut app)).unwrap();
            let bar = app.hits.progress_bar.expect("渲染后应记录进度条命中区");
            assert!(bar.width > 0, "{view:?} 命中区宽度不应为 0");
            // demo_app 播到 120/269，● 把手一定落在条内；命中区必须正好盖住轨道
            let buf = term.backend().buffer();
            let row: String = (bar.x..bar.x + bar.width)
                .map(|x| buf[(x, bar.y)].symbol())
                .collect();
            assert!(
                row.contains('●'),
                "{view:?} 命中区没盖住轨道（行 {}）: {row}",
                bar.y
            );

            // 音量格命中区必须正好盖住 ▊/░ 格子
            let cells = app.hits.volume_cells.expect("渲染后应记录音量格命中区");
            assert_eq!(cells.width as usize, VOL_CELLS);
            let cell_row: String = (cells.x..cells.x + cells.width)
                .map(|x| buf[(x, cells.y)].symbol())
                .collect();
            assert!(
                cell_row.contains('▊') && cell_row.contains('░'),
                "{view:?} 音量命中区没盖住格子: {cell_row}"
            );

            // ▶/⏸ 按钮只在列表页播放条里
            match view {
                ViewMode::List => {
                    let btn = app.hits.pause_button.expect("列表页应有暂停按钮命中区");
                    let text: String = (btn.x..btn.x + btn.width)
                        .map(|x| buf[(x, btn.y)].symbol())
                        .collect();
                    assert!(text.contains('▶'), "暂停按钮命中区没盖住图标: {text}");
                }
                ViewMode::Play => assert!(app.hits.pause_button.is_none()),
            }
        }
    }

    #[test]
    fn progress_bar_has_constant_width_and_a_knob() {
        for bar_w in [2usize, 10, 40] {
            for (pos, dur) in [(0.0, 100.0), (50.0, 100.0), (100.0, 100.0), (0.0, 0.0)] {
                let spans = progress_spans(pos, dur, bar_w);
                assert_eq!(width_of(&spans), bar_w + 12, "bar_w={bar_w} pos={pos}");
                let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
                assert!(text.contains('●'), "把手不见了: {text}");
            }
        }
    }

    #[test]
    fn volume_gauge_is_constant_width_and_none_shows_dashes() {
        let some = volume_spans(Some(65.0));
        let none = volume_spans(None);
        assert_eq!(width_of(&some), width_of(&none));
        let filled = some
            .iter()
            .map(|s| s.content.matches('▊').count())
            .sum::<usize>();
        assert_eq!(filled, 7, "65% 在 10 格上应该点亮 7 格（四舍五入）");
        let text: String = none.iter().map(|s| s.content.as_ref()).collect();
        assert!(text.contains("--"), "音量未知时要显示 --，实际: {text}");
        assert!(!text.contains('▊'), "音量未知时不能画出任何实心格");
    }

    #[test]
    fn volume_gauge_endpoints() {
        let zero: String = volume_spans(Some(0.0))
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(!zero.contains('▊'));
        let full = volume_spans(Some(100.0));
        let filled = full
            .iter()
            .map(|s| s.content.matches('▊').count())
            .sum::<usize>();
        assert_eq!(filled, VOL_CELLS);
    }

    #[test]
    fn fmt_date_matches_known_days() {
        assert_eq!(fmt_date(0), "1970-01-01");
        assert_eq!(fmt_date(86_400), "1970-01-02");
        assert_eq!(fmt_date(-86_400), "1969-12-31");
        assert_eq!(fmt_date(1_700_000_000), "2023-11-14");
        assert_eq!(fmt_date(4_102_444_800), "2100-01-01");
    }

    #[test]
    fn fmt_expiry_distinguishes_past_and_future() {
        assert_eq!(fmt_expiry(1_600_000_000), "已于 2020-09-13 过期");
        assert_eq!(fmt_expiry(4_102_444_800), "2100-01-01 到期");
    }

    #[test]
    fn window_start_centers_cursor() {
        assert_eq!(window_start(0, 24, 10), 0);
        assert_eq!(window_start(12, 24, 10), 7);
        assert_eq!(window_start(23, 24, 10), 14);
        assert_eq!(window_start(3, 4, 10), 0);
    }

    #[test]
    fn fmt_time_and_ms() {
        assert_eq!(fmt_time(73.4), "1:13");
        assert_eq!(fmt_ms(Some(269_000)), "4:29");
        assert_eq!(fmt_ms(None), "--:--");
    }

    #[test]
    fn settings_overlay_lists_items_and_proxy() {
        let mut app = demo_app();
        app.show_settings = true;
        app.proxy_active = true;
        let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();
        term.draw(|f| draw(f, &mut app)).unwrap();
        let text = buffer_text(&term);
        assert!(text.contains("设置"), "{text}");
        assert!(text.contains("优先平台"), "{text}");
        assert!(text.contains("代理 已启用"), "{text}");
        assert!(text.contains("mixly login/logout --platform"), "{text}");
        assert!(
            app.hits
                .overlays
                .iter()
                .any(|z| z.kind == OverlayKind::Settings),
            "设置浮层应登记命中区"
        );
    }

    #[test]
    fn settings_overlay_renders_at_any_terminal_size() {
        for (w, h) in [(120u16, 40u16), (80, 24), (60, 15), (40, 10), (20, 8)] {
            let mut app = demo_app();
            app.show_settings = true;
            let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
            term.draw(|f| draw(f, &mut app))
                .unwrap_or_else(|e| panic!("{w}x{h} 设置浮层渲染失败: {e}"));
        }
    }
}
