use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

use crate::calibration::{CalibrationPoint, FitResult};

const CALIBRATION_FILE: &str = "data/calibration.json";
const RUNS_DIR: &str = "data/runs";

/// 门校准参数
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GateParams {
    pub l_eff_um: i32,
    pub tau_offset_ns: i32,
}

/// 本地校准存档
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedCalibration {
    pub version: u32,
    pub gates: HashMap<u8, GateParams>,
    pub last_updated: String,
}

impl Default for SavedCalibration {
    fn default() -> Self {
        let mut gates = HashMap::new();
        gates.insert(
            0,
            GateParams {
                l_eff_um: 10000,
                tau_offset_ns: 0,
            },
        );
        gates.insert(
            1,
            GateParams {
                l_eff_um: 10000,
                tau_offset_ns: 0,
            },
        );
        Self {
            version: 1,
            gates,
            last_updated: String::new(),
        }
    }
}

/// 一次校准运行的完整数据存档
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunData {
    pub timestamp: String,
    pub gate: u8,
    pub data_points: Vec<CalibrationPoint>,
    pub result: FitResult,
}

/// 加载本地校准存档，若文件不存在则返回默认值
pub fn load() -> SavedCalibration {
    let path = Path::new(CALIBRATION_FILE);
    if !path.exists() {
        tracing::info!("calibration.json not found, using defaults");
        return SavedCalibration::default();
    }
    match fs::read_to_string(path) {
        Ok(content) => match serde_json::from_str(&content) {
            Ok(cal) => {
                tracing::info!("loaded calibration.json");
                cal
            }
            Err(e) => {
                tracing::warn!("failed to parse calibration.json: {e}, using defaults");
                SavedCalibration::default()
            }
        },
        Err(e) => {
            tracing::warn!("failed to read calibration.json: {e}, using defaults");
            SavedCalibration::default()
        }
    }
}

/// 保存校准存档到本地文件
pub fn save(cal: &SavedCalibration) {
    let path = Path::new(CALIBRATION_FILE);
    if let Some(parent) = path.parent() {
        if let Err(e) = fs::create_dir_all(parent) {
            tracing::warn!("failed to create calibration data dir: {e}");
        }
    }
    match serde_json::to_string_pretty(cal) {
        Ok(json) => {
            if let Err(e) = fs::write(path, json) {
                tracing::error!("failed to write calibration.json: {e}");
            } else {
                tracing::info!("saved calibration.json");
            }
        }
        Err(e) => tracing::error!("failed to serialize calibration: {e}"),
    }
}

/// 保存一次校准运行的原始数据
pub fn save_run(gate_id: u8, points: &[CalibrationPoint], result: &FitResult) -> String {
    let now = chrono::Local::now().format("%Y-%m-%d_%H%M%S").to_string();
    let filename = format!("{now}_gate{gate_id}.json");
    let path = Path::new(RUNS_DIR).join(&filename);

    let run = RunData {
        timestamp: now,
        gate: gate_id,
        data_points: points.to_vec(),
        result: result.clone(),
    };

    fs::create_dir_all(RUNS_DIR).ok();
    match serde_json::to_string_pretty(&run) {
        Ok(json) => {
            if let Err(e) = fs::write(&path, json) {
                tracing::error!("failed to save run {filename}: {e}");
            } else {
                tracing::info!("saved run {filename}");
            }
        }
        Err(e) => tracing::error!("failed to serialize run: {e}"),
    }

    filename
}

/// 加载一次历史校准运行
pub fn load_run(filename: &str) -> Option<RunData> {
    // 路径安全检查：必须放 join() 之前
    if filename.contains("..") || filename.contains('/') || filename.contains('\\') || filename.is_empty() {
        tracing::warn!("rejected unsafe run filename: {filename}");
        return None;
    }
    let path = Path::new(RUNS_DIR).join(filename);
    match fs::read_to_string(&path) {
        Ok(content) => match serde_json::from_str(&content) {
            Ok(run) => Some(run),
            Err(e) => {
                tracing::warn!("failed to parse run {filename}: {e}");
                None
            }
        },
        Err(e) => {
            tracing::warn!("failed to read run {filename}: {e}");
            None
        }
    }
}

/// 列出所有历史校准 run 文件名
pub fn list_runs() -> Vec<String> {
    let dir = Path::new(RUNS_DIR);
    if !dir.exists() {
        return vec![];
    }
    let mut names: Vec<String> = match fs::read_dir(dir) {
        Ok(entries) => entries
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.ends_with(".json"))
            .collect(),
        Err(_) => vec![],
    };
    names.sort_by(|a, b| b.cmp(a)); // 最新在前
    names
}
