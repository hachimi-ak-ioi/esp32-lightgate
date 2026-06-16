//! 单摆测重力加速度 g。
//!
//! 两种运行模式：
//! - **Web UI**（默认）：浏览器中操作的 Web 界面
//! - **TUI**（`--tui`）：终端交互界面
//!
//! 所有数据由用户手动输入，不连接任何硬件。

mod app;
mod physics;
mod ui;
mod web;

use clap::Parser;
use std::net::SocketAddr;

/// 单摆测量重力加速度 — 最小二乘法拟合
#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// 使用 TUI 模式（终端界面）
    #[arg(long)]
    tui: bool,

    /// Web 服务器监听端口（默认 3000）
    #[arg(long, default_value = "3000")]
    port: u16,
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();

    if cli.tui {
        run_tui().unwrap();
    } else {
        run_web(cli.port).await;
    }
}

// ── Web 模式 ─────────────────────────────────────────────────────────

async fn run_web(port: u16) {
    let app = web::build_router();
    let addr = SocketAddr::from(([127, 0, 0, 1], port));

    println!("╔══════════════════════════════════════════════╗");
    println!("║   单摆测重力加速度 g — Web 界面               ║");
    println!("╠══════════════════════════════════════════════╣");
    println!("║                                              ║");
    println!("║   打开浏览器访问:                             ║");
    println!("║   http://{:<34} ║", addr);
    println!("║                                              ║");
    println!("║   使用 --tui 切换到终端模式                   ║");
    println!("║   按 Ctrl+C 退出                              ║");
    println!("╚══════════════════════════════════════════════╝");

    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    axum::serve(listener, app).await.unwrap();
}

// ── TUI 模式 ─────────────────────────────────────────────────────────

fn run_tui() -> std::io::Result<()> {
    use crossterm::{
        execute,
        terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
    };
    use ratatui::backend::CrosstermBackend;
    use std::io::stdout;

    enable_raw_mode()?;
    let mut stdout = stdout();
    execute!(stdout, EnterAlternateScreen)?;

    let backend = CrosstermBackend::new(stdout);
    let mut terminal = ratatui::Terminal::new(backend)?;

    let mut app = app::App::new();
    let result = tui_loop(&mut terminal, &mut app);

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;

    result
}

fn tui_loop(
    terminal: &mut ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
    app: &mut app::App,
) -> std::io::Result<()> {
    use crossterm::event::{self, Event, KeyCode, KeyEventKind};
    use std::time::Duration;

    let tick = Duration::from_millis(50);

    loop {
        terminal.draw(|frame| ui::render(frame, app))?;

        if event::poll(tick)? {
            if let Event::Key(key) = event::read()? {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                match key.code {
                    KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                    _ => app.handle_key(key),
                }
            }
        }
    }
}
