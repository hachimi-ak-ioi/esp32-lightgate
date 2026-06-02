use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

use crate::calibration::{CalibrationPoint, FitResult};

const CALIBRATION_FILE: &str = "data/calibration.json";
const CALIBRATION_BAK: &str = "data/calibration.json.bak";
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
        gates.insert(0, GateParams { l_eff_um: 10000, tau_offset_ns: 0 });
        gates.insert(1, GateParams { l_eff_um: 10000, tau_offset_ns: 0 });
        Self { version: 1, gates, last_updated: String::new() }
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

/// 加载本地校准存档，若文件损坏则尝试 .bak，再失败则返回默认值
pub fn load() -> SavedCalibration {
    let path = Path::new(CALIBRATION_FILE);
    if !path.exists() {
        tracing::info!("calibration.json not found, using defaults");
        return SavedCalibration::default();
    }
    let content = match fs::read_to_string(path) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("failed to read calibration.json: {e}, trying .bak");
            return load_bak();
        }
    };
    match serde_json::from_str(&content) {
        Ok(cal) => {
            // 成功加载后创建备份
            let _ = fs::write(CALIBRATION_BAK, &content);
            tracing::info!("loaded calibration.json");
            cal
        }
        Err(e) => {
            tracing::warn!("failed to parse calibration.json: {e}, trying .bak");
            load_bak()
        }
    }
}

/// 尝试从 .bak 文件恢复
fn load_bak() -> SavedCalibration {
    let bak = Path::new(CALIBRATION_BAK);
    if !bak.exists() {
        tracing::warn!("no .bak file, using defaults");
        return SavedCalibration::default();
    }
    match fs::read_to_string(bak) {
        Ok(content) => match serde_json::from_str(&content) {
            Ok(cal) => {
                // 恢复成功 → 写回主文件
                let _ = fs::write(CALIBRATION_FILE, &content);
                tracing::info!("recovered calibration.json from .bak");
                cal
            }
            Err(_) => {
                tracing::warn!("failed to parse .bak, using defaults");
                SavedCalibration::default()
            }
        },
        Err(_) => {
            tracing::warn!("failed to read .bak, using defaults");
            SavedCalibration::default()
        }
    }
}

/// 原子写入 calibration.json（.tmp → rename），确保掉电不截断。
/// 返回 Ok(()) 或错误信息。
pub fn save(cal: &SavedCalibration) -> Result<(), String> {
    let path = Path::new(CALIBRATION_FILE);
    if let Some(parent) = path.parent() {
        if let Err(e) = fs::create_dir_all(parent) {
            return Err(format!("failed to create data dir: {e}"));
        }
    }
    let json = serde_json::to_string_pretty(cal)
        .map_err(|e| format!("failed to serialize calibration: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, &json)
        .map_err(|e| format!("failed to write tmp: {e}"))?;
    fs::rename(&tmp, path)
        .map_err(|e| format!("failed to rename tmp: {e}"))?;
    tracing::info!("saved calibration.json");
    Ok(())
}

/// 原子保存一次校准运行的原始数据（.tmp → rename），返回文件名或错误。
pub fn save_run(gate_id: u8, points: &[CalibrationPoint], result: &FitResult) -> Result<String, String> {
    let now = chrono::Local::now().format("%Y-%m-%d_%H%M%S").to_string();
    let filename = format!("{now}_gate{gate_id}.json");
    let path = Path::new(RUNS_DIR).join(&filename);

    let run = RunData {
        timestamp: now,
        gate: gate_id,
        data_points: points.to_vec(),
        result: result.clone(),
    };

    fs::create_dir_all(RUNS_DIR)
        .map_err(|e| format!("failed to create runs dir: {e}"))?;
    let json = serde_json::to_string_pretty(&run)
        .map_err(|e| format!("failed to serialize run: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, &json)
        .map_err(|e| format!("failed to write tmp: {e}"))?;
    fs::rename(&tmp, &path)
        .map_err(|e| format!("failed to rename tmp: {e}"))?;
    tracing::info!("saved run {filename}");
    Ok(filename)
}

/// 加载一次历史校准运行
pub fn load_run(filename: &str) -> Option<RunData> {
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

/// 列出所有历史校准 run 文件名（仅文件）
pub fn list_runs() -> Vec<String> {
    let dir = Path::new(RUNS_DIR);
    if !dir.exists() {
        return vec![];
    }
    let mut names: Vec<String> = match fs::read_dir(dir) {
        Ok(entries) => entries
            .filter_map(|e| match e {
                Ok(entry) => {
                    match entry.file_type() {
                        Ok(ft) if ft.is_file() => entry.file_name().into_string().ok(),
                        Ok(_) => None,
                        Err(err) => {
                            tracing::warn!("failed to stat run entry: {err}");
                            None
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!("failed to read run dir entry: {err}");
                    None
                }
            })
            .filter(|n| n.ends_with(".json"))
            .collect(),
        Err(err) => {
            tracing::warn!("failed to read runs dir: {err}");
            vec![]
        }
    };
    names.sort_by(|a, b| b.cmp(a));
    names
}
