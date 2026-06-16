//! TUI 界面渲染 — 单摆测 g（Δt 直接计算法）。

use crate::app::{App, Focus};
use ratatui::{
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Color, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Paragraph, Row, Table, TableState},
    Frame,
};

const BG_BASE: Color = Color::Rgb(12, 14, 22);
const BG_PANEL: Color = Color::Rgb(18, 20, 30);
const BG_INPUT: Color = Color::Rgb(24, 28, 40);
const BG_INPUT_FOCUS: Color = Color::Rgb(35, 42, 60);
const BG_ROW_EVEN: Color = Color::Rgb(20, 23, 33);
const BG_ROW_ODD: Color = Color::Rgb(24, 27, 38);
const BG_SELECTED: Color = Color::Rgb(50, 60, 90);
const BG_BUTTON: Color = Color::Rgb(35, 42, 60);
const BG_BUTTON_FOCUS: Color = Color::Rgb(70, 120, 200);
const BG_TITLE: Color = Color::Rgb(22, 26, 50);

const FG_PRIMARY: Color = Color::Rgb(220, 225, 240);
const FG_MUTED: Color = Color::Rgb(130, 135, 155);
const FG_ACCENT: Color = Color::Rgb(120, 180, 255);
const FG_SUCCESS: Color = Color::Rgb(80, 220, 120);
const FG_ERROR: Color = Color::Rgb(255, 100, 100);
const FG_WARNING: Color = Color::Rgb(255, 200, 80);

const BORDER_IDLE: Color = Color::Rgb(60, 65, 85);
const BORDER_FOCUS: Color = Color::Rgb(120, 160, 230);

pub fn render(frame: &mut Frame, app: &App) {
    let area = frame.area();
    frame.render_widget(Paragraph::new("").style(Style::default().bg(BG_BASE)), area);

    let main = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(8),
        Constraint::Min(6),
        Constraint::Min(7),
        Constraint::Length(1),
    ]).split(area);

    render_title(frame, main[0], app);
    render_top(frame, main[1], app);
    render_table(frame, main[2], app);
    render_results(frame, main[3], app);
    render_status(frame, main[4], app);
}

// ── title ──────────────────────────────────────────────────────

fn render_title(frame: &mut Frame, area: Rect, app: &App) {
    let hint = if app.is_editing() { "输入中..." } else { "Tab 切换 | Enter 确认 | f 计算 | q 退出" };
    let t = Line::from(vec![
        Span::styled(" 单摆测 g（Δt 法）", Style::default().fg(FG_ACCENT).bg(BG_TITLE).bold()),
        Span::styled(format!("   {hint}"), Style::default().fg(FG_MUTED).bg(BG_TITLE)),
    ]);
    frame.render_widget(Paragraph::new(t).bg(BG_TITLE), area);
}

// ── top: config + input ────────────────────────────────────────

fn render_top(frame: &mut Frame, area: Rect, app: &App) {
    let [left, right] = Layout::horizontal([Constraint::Percentage(40), Constraint::Percentage(60)]).areas(area);

    let border = |focus: bool| if focus { BORDER_FOCUS } else { BORDER_IDLE };

    // config
    let b = Block::default().title(" 配置 ").title_style(Style::default().fg(FG_ACCENT).bold())
        .borders(Borders::ALL).border_style(Style::default().fg(border(
            matches!(app.focus, Focus::ConfigLm | Focus::ConfigL | Focus::ConfigApply))))
        .style(Style::default().bg(BG_PANEL));
    let inner = b.inner(left);
    frame.render_widget(b, left);
    let rows = Layout::vertical([Constraint::Length(2), Constraint::Length(2), Constraint::Length(2)]).split(inner);
    labeled_input(frame, rows[0], "球心距支点 L (m):", &app.lm_str, app.focus == Focus::ConfigLm, app.configured.then_some(app.lm));
    labeled_input(frame, rows[1], "光电门距支点 l (m):", &app.l_str, app.focus == Focus::ConfigL, app.configured.then_some(app.l));
    let btn = if app.configured { " [已应用] " } else { " [应用] " };
    let bs = if app.focus == Focus::ConfigApply { Style::default().fg(Color::White).bg(BG_BUTTON_FOCUS).bold() } else { Style::default().fg(FG_MUTED).bg(BG_BUTTON) };
    frame.render_widget(Paragraph::new(btn).style(bs).alignment(Alignment::Center), centered(rows[2], 14, 1));

    // input
    let b = Block::default().title(" 添加数据点 ").title_style(Style::default().fg(FG_ACCENT).bold())
        .borders(Borders::ALL).border_style(Style::default().fg(border(
            matches!(app.focus, Focus::InputTheta | Focus::InputDt | Focus::AddPoint))))
        .style(Style::default().bg(BG_PANEL));
    let inner = b.inner(right);
    frame.render_widget(b, right);
    let rows = Layout::vertical([Constraint::Length(2), Constraint::Length(2), Constraint::Length(2)]).split(inner);
    labeled_input(frame, rows[0], "释放角 θ₀ (度):", &app.theta_str, app.focus == Focus::InputTheta, None);
    frame.render_widget(Paragraph::new("  (0 < θ < 180)").style(Style::default().fg(FG_MUTED).bg(BG_PANEL)), rows[0]);
    labeled_input(frame, rows[1], "中间时间 Δt (s):", &app.dt_str, app.focus == Focus::InputDt, None);
    let bs = if app.focus == Focus::AddPoint { Style::default().fg(Color::White).bg(BG_BUTTON_FOCUS).bold() } else { Style::default().fg(FG_MUTED).bg(BG_BUTTON) };
    frame.render_widget(Paragraph::new(" [添加] (Enter) ").style(bs).alignment(Alignment::Center), centered(rows[2], 18, 1));
}

// ── table ──────────────────────────────────────────────────────

fn render_table(frame: &mut Frame, area: Rect, app: &App) {
    let n = app.points.len();
    let b = Block::default().title(format!(" 数据点 (共 {n}) "))
        .title_style(Style::default().fg(FG_ACCENT).bold())
        .title_bottom(if n == 0 { "  输入 θ 和 Δt 后按 Enter 添加  " } else { "  ↑↓ 选择 | Del/d 删除 | r 清除 | f 计算  " })
        .borders(Borders::ALL).border_style(Style::default().fg(if app.focus == Focus::DataTable { BORDER_FOCUS } else { BORDER_IDLE }))
        .style(Style::default().bg(BG_PANEL));

    let hdr = Row::new(vec!["#", "θ (deg)", "Δt (s)", "θ₁ (deg)"])
        .style(Style::default().fg(FG_ACCENT).bg(BG_INPUT).bold()).height(1);
    let w = [Constraint::Length(4), Constraint::Length(10), Constraint::Length(12), Constraint::Length(12)];

    let rows: Vec<Row> = app.points.iter().enumerate().map(|(i, p)| {
        let sel = app.focus == Focus::DataTable && i == app.selected_index;
        let bg = if sel { BG_SELECTED } else if i % 2 == 0 { BG_ROW_EVEN } else { BG_ROW_ODD };
        let out = app.summary.as_ref().map(|s| s.outlier_indices.contains(&i)).unwrap_or(false);
        let fg = if out { FG_WARNING } else { FG_PRIMARY };
        Row::new(vec![
            format!(" {}{}", i+1, if sel {"▶"} else {" "}),
            format!("{:.1}", p.theta_deg),
            format!("{:.4}", p.dt_s),
            format!("{:.1}", p.theta_right_deg),
        ]).style(Style::default().fg(fg).bg(bg))
    }).collect();

    let mut ts = TableState::default().with_selected(if n == 0 { None } else { Some(app.selected_index) });
    frame.render_stateful_widget(Table::new(rows, w).header(hdr).block(b).row_highlight_style(Style::default().bg(BG_SELECTED)), area, &mut ts);
}

// ── results ────────────────────────────────────────────────────

fn render_results(frame: &mut Frame, area: Rect, app: &App) {
    let b = Block::default().title(if app.summary.is_some() { " 计算结果 " } else { " 计算结果（尚未分析） " })
        .title_style(Style::default().fg(FG_ACCENT).bold())
        .borders(Borders::ALL).border_style(Style::default().fg(if app.focus == Focus::FitButton { BORDER_FOCUS } else { BORDER_IDLE }))
        .style(Style::default().bg(BG_PANEL));
    let inner = b.inner(area);
    frame.render_widget(b, area);

    if let Some(ref s) = app.summary {
        let corr_mean = s.g_corrected.iter().sum::<f64>() / s.n as f64;
        let lines = vec![
            Line::from(vec![
                Span::styled("数据点数: ", Style::default().fg(FG_MUTED).bg(BG_PANEL)),
                Span::styled(format!("{}", s.n), Style::default().fg(FG_PRIMARY).bg(BG_PANEL).bold()),
                Span::styled("   ", Style::default().bg(BG_PANEL)),
                Span::styled("ḡ = ", Style::default().fg(FG_MUTED).bg(BG_PANEL)),
                Span::styled(format!("{:.5} m/s²", corr_mean), Style::default().fg(FG_SUCCESS).bg(BG_PANEL).bold()),
            ]),
        ];
        frame.render_widget(Paragraph::new(lines).style(Style::default().bg(BG_PANEL)), inner);
    } else {
        let h = if app.points.is_empty() { "无数据".into() } else { format!("{} 个数据点，按 f 分析", app.points.len()) };
        frame.render_widget(Paragraph::new(h).style(Style::default().fg(FG_MUTED).bg(BG_PANEL)).alignment(Alignment::Center), inner);
    }
}

// ── status ─────────────────────────────────────────────────────

fn render_status(frame: &mut Frame, area: Rect, app: &App) {
    let (fg, bg) = if app.status_is_error {
        (Color::White, FG_ERROR)
    } else if app.status.starts_with('✓') {
        (Color::White, Color::Rgb(20, 60, 30))
    } else {
        (FG_MUTED, BG_INPUT)
    };
    frame.render_widget(Paragraph::new(app.status.as_str()).style(Style::default().fg(fg).bg(bg)), area);
}

// ── helpers ────────────────────────────────────────────────────

fn labeled_input(frame: &mut Frame, area: Rect, label: &str, val: &str, focused: bool, applied: Option<Option<f64>>) {
    let [la, ri] = Layout::horizontal([Constraint::Length(label.len() as u16 + 2), Constraint::Min(10)]).areas(area);
    frame.render_widget(Paragraph::new(Span::styled(label, Style::default().fg(FG_MUTED).bg(BG_PANEL))).bg(BG_PANEL), la);
    let disp = if val.is_empty() { applied.and_then(|v| v).map(|v| format!("{:.3}", v)).unwrap_or("_".into()) } else { val.to_string() };
    let bg = if focused { BG_INPUT_FOCUS } else { BG_INPUT };
    let cur = if focused && val.is_empty() { " ▌" } else { "" };
    let inp = Paragraph::new(format!(" {disp}{cur} ")).style(Style::default().fg(FG_PRIMARY).bg(bg));
    let bcol = if focused { BORDER_FOCUS } else { BORDER_IDLE };
    let blk = Block::default().borders(Borders::ALL).border_type(BorderType::Plain).border_style(Style::default().fg(bcol)).style(Style::default().bg(bg));
    frame.render_widget(inp.block(blk), ri);
}

fn centered(r: Rect, w: u16, h: u16) -> Rect {
    Rect::new(r.x + (r.width.saturating_sub(w))/2, r.y + (r.height.saturating_sub(h))/2, w.min(r.width), h.min(r.height))
}

#[allow(dead_code)]
fn fmt_sci(v: f64, d: usize) -> String {
    if v == 0.0 { return "0".into(); }
    let a = v.abs();
    if a < 1e-4 || a >= 1e6 { format!("{:.prec$e}", v, prec = d - 1) }
    else { format!("{:.prec$}", v, prec = d) }
}
