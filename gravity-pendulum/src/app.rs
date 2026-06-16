//! TUI 应用状态管理。

use crate::physics::{summarize, GSummary, PendulumPoint};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    ConfigLm,
    ConfigL,
    ConfigApply,
    InputTheta,
    InputDt,
    AddPoint,
    DataTable,
    FitButton,
}

impl Focus {
    fn next(self) -> Self {
        match self {
            Self::ConfigLm => Self::ConfigL,
            Self::ConfigL => Self::ConfigApply,
            Self::ConfigApply => Self::InputTheta,
            Self::InputTheta => Self::InputDt,
            Self::InputDt => Self::AddPoint,
            Self::AddPoint => Self::DataTable,
            Self::DataTable => Self::FitButton,
            Self::FitButton => Self::ConfigLm,
        }
    }
    fn prev(self) -> Self {
        match self {
            Self::ConfigLm => Self::FitButton,
            Self::ConfigL => Self::ConfigLm,
            Self::ConfigApply => Self::ConfigL,
            Self::InputTheta => Self::ConfigApply,
            Self::InputDt => Self::InputTheta,
            Self::AddPoint => Self::InputDt,
            Self::DataTable => Self::AddPoint,
            Self::FitButton => Self::DataTable,
        }
    }
}

pub struct App {
    pub lm_str: String,
    pub l_str: String,
    pub lm: Option<f64>,
    pub l: Option<f64>,
    pub theta_str: String,
    pub dt_str: String,
    pub points: Vec<PendulumPoint>,
    pub selected_index: usize,
    pub summary: Option<GSummary>,
    pub focus: Focus,
    pub status: String,
    pub status_is_error: bool,
    pub configured: bool,
}

impl App {
    pub fn new() -> Self {
        Self {
            lm_str: String::new(),
            l_str: String::new(),
            lm: None,
            l: None,
            theta_str: String::new(),
            dt_str: String::new(),
            points: vec![],
            selected_index: 0,
            summary: None,
            focus: Focus::ConfigLm,
            status: "输入 L（球心距支点）和 l（光电门距支点），然后添加 θ 和 Δt".into(),
            status_is_error: false,
            configured: false,
        }
    }

    pub fn handle_key(&mut self, key: crossterm::event::KeyEvent) {
        use crossterm::event::{KeyCode, KeyModifiers};
        match key.code {
            KeyCode::Tab => {
                self.focus = if key.modifiers.contains(KeyModifiers::SHIFT) {
                    self.focus.prev()
                } else {
                    self.focus.next()
                };
            }
            KeyCode::Up => {
                if self.focus == Focus::DataTable && self.selected_index > 0 {
                    self.selected_index -= 1;
                }
            }
            KeyCode::Down => {
                if self.focus == Focus::DataTable
                    && !self.points.is_empty()
                    && self.selected_index < self.points.len() - 1
                {
                    self.selected_index += 1;
                }
            }
            KeyCode::Enter => self.handle_enter(),
            KeyCode::Char('d') | KeyCode::Delete => self.delete_selected(),
            KeyCode::Char('r') => self.reset_points(),
            KeyCode::Char('f') => self.run_fit(),
            KeyCode::Backspace => self.handle_backspace(),
            KeyCode::Char(c) => self.handle_char(c),
            _ => {}
        }
    }

    fn handle_enter(&mut self) {
        match self.focus {
            Focus::ConfigApply => self.apply_config(),
            Focus::AddPoint => self.add_point(),
            Focus::FitButton => self.run_fit(),
            Focus::DataTable => self.focus = Focus::FitButton,
            _ => self.focus = self.focus.next(),
        }
    }

    fn handle_backspace(&mut self) {
        match self.focus {
            Focus::ConfigLm => { self.lm_str.pop(); }
            Focus::ConfigL => { self.l_str.pop(); }
            Focus::InputTheta => { self.theta_str.pop(); }
            Focus::InputDt => { self.dt_str.pop(); }
            _ => {}
        }
    }

    fn handle_char(&mut self, c: char) {
        if !c.is_ascii_digit() && c != '.' && c != '-' { return; }
        match self.focus {
            Focus::ConfigLm if self.lm_str.len() < 20 => self.lm_str.push(c),
            Focus::ConfigL if self.l_str.len() < 20 => self.l_str.push(c),
            Focus::InputTheta if self.theta_str.len() < 20 => self.theta_str.push(c),
            Focus::InputDt if self.dt_str.len() < 20 => self.dt_str.push(c),
            _ => {}
        }
    }

    fn apply_config(&mut self) {
        let lm: f64 = match self.lm_str.trim().parse::<f64>() {
            Ok(v) if v > 0.0 && v.is_finite() => v,
            _ => { self.set_error("球心距支点 L 必须为正数"); return; }
        };
        let l: f64 = match self.l_str.trim().parse::<f64>() {
            Ok(v) if v > 0.0 && v.is_finite() => v,
            _ => { self.set_error("光电门距支点 l 必须为正数"); return; }
        };
        if lm <= l {
            self.set_error("L 必须大于 l（光电门在支点和球心之间）");
            return;
        }
        self.lm = Some(lm);
        self.l = Some(l);
        self.configured = true;
        self.set_ok(format!("✓ L={:.3}m, l={:.3}m, ℓ={:.3}m", lm, l, lm - l));
    }

    fn add_point(&mut self) {
        if !self.configured {
            self.set_error("请先配置几何参数");
            return;
        }
        let theta: f64 = match self.theta_str.trim().parse::<f64>() {
            Ok(v) => v,
            _ => { self.set_error("角度必须是有效数字"); return; }
        };
        let dt: f64 = match self.dt_str.trim().parse::<f64>() {
            Ok(v) => v,
            _ => { self.set_error("Δt 必须是有效数字"); return; }
        };
        let l = self.l.unwrap();
        let lm = self.lm.unwrap();
        match PendulumPoint::from_raw(theta, dt, l, lm) {
            Ok(p) => {
                let idx = self.points.len() + 1;
                let g = p.g_ms2;
                self.points.push(p);
                self.theta_str.clear();
                self.dt_str.clear();
                self.summary = None;
                self.selected_index = self.points.len().saturating_sub(1);
                self.set_ok(format!("✓ #{}: θ={:.1}°, Δt={:.4}s, g={:.4} m/s²", idx, theta, dt, g));
                self.focus = Focus::InputTheta;
            }
            Err(e) => self.set_error(&e),
        }
    }

    fn delete_selected(&mut self) {
        if self.points.is_empty() { return; }
        let i = self.selected_index;
        if i < self.points.len() {
            let p = &self.points[i];
            let theta = p.theta_deg;
            let dt = p.dt_s;
            self.points.remove(i);
            self.summary = None;
            if self.selected_index >= self.points.len() {
                self.selected_index = self.points.len().saturating_sub(1);
            }
            self.set_ok(format!("✓ 已删除: θ={:.1}°, Δt={:.4}s", theta, dt));
        }
    }

    fn reset_points(&mut self) {
        let n = self.points.len();
        self.points.clear();
        self.summary = None;
        self.selected_index = 0;
        self.set_ok(format!("✓ 已清除 {} 个点", n));
    }

    fn run_fit(&mut self) {
        if self.points.is_empty() {
            self.set_error("没有数据点");
            return;
        }
        match summarize(&self.points) {
            Ok(s) => {
                let g = s.g_mean;
                let n = s.n;
                self.set_ok(format!("ḡ = {:.5} m/s² ({n} 个点)", g));
                self.summary = Some(s);
            }
            Err(e) => self.set_error(&e),
        }
    }

    fn set_ok(&mut self, msg: String) {
        self.status = msg;
        self.status_is_error = false;
    }
    fn set_error(&mut self, msg: &str) {
        self.status = format!("✗ {msg}");
        self.status_is_error = true;
    }
    pub fn is_editing(&self) -> bool {
        matches!(self.focus, Focus::ConfigLm | Focus::ConfigL | Focus::InputTheta | Focus::InputDt)
    }
}
