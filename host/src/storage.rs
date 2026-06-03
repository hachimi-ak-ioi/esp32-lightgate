use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

use crate::calibration::{CalibrationPoint, FitResult};

/// Global lock to serialise tests that mutate the filesystem/current directory.
#[cfg(test)]
pub static CWD_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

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

/// Load a run by filename, returning `Result` instead of `Option`.
pub fn get_run(filename: &str) -> Result<RunData, String> {
    load_run(filename).ok_or_else(|| format!("run not found: {filename}"))
}

/// Delete a run file.
pub fn delete_run(filename: &str) -> Result<(), String> {
    if filename.contains("..") || filename.contains('/') || filename.contains('\\') || filename.is_empty() {
        return Err(format!("invalid run filename: {filename}"));
    }
    let path = Path::new(RUNS_DIR).join(filename);
    if !path.exists() {
        return Err(format!("run not found: {filename}"));
    }
    fs::remove_file(&path).map_err(|e| format!("failed to delete run: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Test helper: create a temp directory, chdir into it, restore on drop.
    struct TempDir {
        old_cwd: PathBuf,
        path: PathBuf,
        _guard: std::sync::MutexGuard<'static, ()>,
    }

    impl TempDir {
        fn new() -> Self {
            let guard = CWD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let old_cwd = std::env::current_dir().expect("current_dir");
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!("lightgate-test-{ts}"));
            std::fs::create_dir_all(&path).expect("create temp dir");
            std::env::set_current_dir(&path).expect("chdir to temp dir");
            TempDir { old_cwd, path, _guard: guard }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::env::set_current_dir(&self.old_cwd);
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    // ------------------------------------------------------------------
    // Helpers
    // ------------------------------------------------------------------

    fn make_test_run_data(gate: u8) -> RunData {
        let points = vec![
            CalibrationPoint {
                h_mm: 100.0,
                v_true_ms: 1.400_714_103_591_450_3,
                dt_meas_us: 7290.0,
                v_meas_ms: 1.399,
            },
            CalibrationPoint {
                h_mm: 200.0,
                v_true_ms: 1.980_908_882_306_301_2,
                dt_meas_us: 5132.0,
                v_meas_ms: 1.987,
            },
            CalibrationPoint {
                h_mm: 300.0,
                v_true_ms: 2.426_107_994_298_687_4,
                dt_meas_us: 4164.0,
                v_meas_ms: 2.45,
            },
        ];
        let result = FitResult {
            l_eff_um: 10386.174_159_745_711,
            tau_offset_ns: -120_311.772_237_755_94,
            r_squared: 0.999_985_952_158_816_6,
            residuals_us: vec![-4.601_901_520_091_815, 9.176_031_610_725_659, 3.309_366_675_825_003_8],
            outlier_indices: vec![],
            warning: None,
            diagnostics: None,
        };
        RunData { timestamp: String::new(), gate, data_points: points, result }
    }

    fn assert_f64_eq(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-12, "f64 mismatch: left={a}, right={b}");
    }

    fn assert_run_eq(a: &RunData, b: &RunData) {
        assert_eq!(a.gate, b.gate);
        assert_eq!(a.data_points.len(), b.data_points.len());
        for (pa, pb) in a.data_points.iter().zip(b.data_points.iter()) {
            assert_f64_eq(pa.h_mm, pb.h_mm);
            assert_f64_eq(pa.v_true_ms, pb.v_true_ms);
            assert_f64_eq(pa.dt_meas_us, pb.dt_meas_us);
            assert_f64_eq(pa.v_meas_ms, pb.v_meas_ms);
        }
        assert_f64_eq(a.result.l_eff_um, b.result.l_eff_um);
        assert_f64_eq(a.result.tau_offset_ns, b.result.tau_offset_ns);
        assert_f64_eq(a.result.r_squared, b.result.r_squared);
        assert_eq!(a.result.residuals_us.len(), b.result.residuals_us.len());
        for (ra, rb) in a.result.residuals_us.iter().zip(b.result.residuals_us.iter()) {
            assert_f64_eq(*ra, *rb);
        }
    }

    // ------------------------------------------------------------------
    // Tests — run data
    // ------------------------------------------------------------------

    #[test]
    fn test_save_load_run_roundtrip() {
        let _td = TempDir::new();
        let original = make_test_run_data(0);

        let filename = save_run(original.gate, &original.data_points, &original.result)
            .expect("save_run should succeed");
        let loaded = load_run(&filename).expect("load_run should return Some");

        // save_run overwrites the timestamp so we skip comparing it
        assert_run_eq(&loaded, &original);
    }

    #[test]
    fn test_atomic_write_tmp_file_renamed() {
        let _td = TempDir::new();
        let data = make_test_run_data(0);
        let filename = save_run(data.gate, &data.data_points, &data.result)
            .expect("save_run");

        let tmp_path = Path::new(RUNS_DIR).join(&filename).with_extension("json.tmp");
        let final_path = Path::new(RUNS_DIR).join(&filename);

        assert!(!tmp_path.exists(), ".json.tmp should have been removed after rename");
        assert!(final_path.exists(), "final .json file should exist");
    }

    #[test]
    fn test_list_runs_empty_dir() {
        let _td = TempDir::new();
        let runs = list_runs();
        assert!(runs.is_empty(), "empty runs dir should return empty list");
    }

    #[test]
    fn test_list_runs_n_runs() {
        let _td = TempDir::new();
        let n = 5;
        for i in 0..n {
            let data = make_test_run_data(i as u8);
            save_run(data.gate, &data.data_points, &data.result)
                .expect("save_run");
        }
        let runs = list_runs();
        assert_eq!(runs.len(), n, "should list {n} runs");
    }

    #[test]
    fn test_get_run_existing() {
        let _td = TempDir::new();
        let data = make_test_run_data(0);
        let filename = save_run(data.gate, &data.data_points, &data.result)
            .expect("save_run");

        let loaded = get_run(&filename).expect("get_run should return Ok for existing file");
        assert_eq!(loaded.gate, data.gate);
    }

    #[test]
    fn test_get_run_nonexistent() {
        let _td = TempDir::new();
        let result = get_run("nonexistent.json");
        assert!(result.is_err(), "get_run should fail for nonexistent file");
    }

    #[test]
    fn test_delete_run_existing() {
        let _td = TempDir::new();
        let data = make_test_run_data(0);
        let filename = save_run(data.gate, &data.data_points, &data.result)
            .expect("save_run");

        delete_run(&filename).expect("delete_run should succeed");

        let path = Path::new(RUNS_DIR).join(&filename);
        assert!(!path.exists(), "file should have been deleted");
    }

    #[test]
    fn test_delete_run_nonexistent() {
        let _td = TempDir::new();
        let result = delete_run("nonexistent.json");
        assert!(result.is_err(), "delete_run should fail for nonexistent file");
    }

    #[test]
    fn test_delete_run_removes_from_list() {
        let _td = TempDir::new();
        let data = make_test_run_data(0);
        let filename = save_run(data.gate, &data.data_points, &data.result)
            .expect("save_run");

        assert_eq!(list_runs().len(), 1, "one run visible");
        delete_run(&filename).expect("delete_run");
        assert_eq!(list_runs().len(), 0, "no runs visible after delete");
    }

    // ------------------------------------------------------------------
    // Tests — calibration
    // ------------------------------------------------------------------

    #[test]
    fn test_calibration_roundtrip() {
        let _td = TempDir::new();
        let mut gates = HashMap::new();
        gates.insert(0, GateParams { l_eff_um: 10000, tau_offset_ns: 0 });
        gates.insert(1, GateParams { l_eff_um: 10230, tau_offset_ns: -150 });
        gates.insert(7, GateParams { l_eff_um: 9876, tau_offset_ns: 42 });
        let cal = SavedCalibration {
            version: 2,
            gates,
            last_updated: "2026-06-01T12:00:00Z".to_string(),
        };

        save(&cal).expect("save calibration");
        let loaded = load();

        assert_eq!(loaded.version, cal.version);
        assert_eq!(loaded.last_updated, cal.last_updated);
        assert_eq!(loaded.gates.len(), cal.gates.len());
        for (k, expected) in &cal.gates {
            let actual = loaded.gates.get(k)
                .unwrap_or_else(|| panic!("gate key {k} present in loaded"));
            assert_eq!(actual.l_eff_um, expected.l_eff_um);
            assert_eq!(actual.tau_offset_ns, expected.tau_offset_ns);
        }
    }

    #[test]
    fn test_calibration_missing_returns_defaults() {
        let _td = TempDir::new();
        // No calibration.json exists in the temp dir
        let cal = load();
        let default = SavedCalibration::default();
        assert_eq!(cal.version, default.version);
        assert_eq!(cal.gates.len(), default.gates.len());
        for (k, expected) in &default.gates {
            let actual = cal.gates.get(k)
                .unwrap_or_else(|| panic!("gate key {k} in loaded defaults"));
            assert_eq!(actual.l_eff_um, expected.l_eff_um);
            assert_eq!(actual.tau_offset_ns, expected.tau_offset_ns);
        }
    }

    #[test]
    fn test_calibration_corrupted_json() {
        let _td = TempDir::new();
        // Create data/ and write garbage to calibration.json (no .bak)
        fs::create_dir_all("data").expect("create data dir");
        fs::write("data/calibration.json", "this is not valid json !!")
            .expect("write corrupted calibration.json");

        let cal = load();
        let default = SavedCalibration::default();
        assert_eq!(cal.version, default.version);
        assert_eq!(cal.gates.len(), default.gates.len());
    }

    #[test]
    fn test_calibration_corrupted_with_valid_bak() {
        let _td = TempDir::new();
        fs::create_dir_all("data").expect("create data dir");

        // Write a valid calibration to the .bak file
        let mut gates = HashMap::new();
        gates.insert(5, GateParams { l_eff_um: 5555, tau_offset_ns: -99 });
        let bak_cal = SavedCalibration {
            version: 3,
            gates,
            last_updated: "bak-version".to_string(),
        };
        let bak_json = serde_json::to_string(&bak_cal).unwrap();
        fs::write("data/calibration.json.bak", &bak_json).expect("write .bak");

        // Corrupt the main file
        fs::write("data/calibration.json", "garbage").expect("write corrupted main");

        // load() should recover from .bak
        let cal = load();
        assert_eq!(cal.version, 3);
        assert_eq!(cal.last_updated, "bak-version");
        assert_eq!(cal.gates.len(), 1);
        assert_eq!(cal.gates.get(&5).unwrap().l_eff_um, 5555);

        // After recovery the main file should also be restored
        let main_content = fs::read_to_string("data/calibration.json").expect("read restored main");
        let restored: SavedCalibration = serde_json::from_str(&main_content).unwrap();
        assert_eq!(restored.version, 3);
    }

    // ------------------------------------------------------------------
    // Tests — scale
    // ------------------------------------------------------------------

    #[test]
    fn test_many_runs_list_all() {
        let _td = TempDir::new();
        let n = 100;
        for i in 0..n {
            let data = make_test_run_data(i as u8);
            save_run(data.gate, &data.data_points, &data.result)
                .expect("save_run");
        }
        let runs = list_runs();
        assert_eq!(runs.len(), n, "should list all {n} runs");
    }

    #[test]
    fn test_large_run_data() {
        let _td = TempDir::new();
        let n_points = 1_000;

        let points: Vec<CalibrationPoint> = (0..n_points)
            .map(|i| {
                let h = 100.0 + i as f64 * 10.0;
                let v_true = (2.0 * 9.80665 * h / 1000.0).sqrt();
                CalibrationPoint {
                    h_mm: h,
                    v_true_ms: v_true,
                    dt_meas_us: 10_000.0 / (h / 100.0),
                    v_meas_ms: 1.0,
                }
            })
            .collect();
        let result = FitResult {
            l_eff_um: 10000.0,
            tau_offset_ns: 0.0,
            r_squared: 1.0,
            residuals_us: vec![0.0; n_points],
            outlier_indices: vec![],
            warning: None,
            diagnostics: None,
        };

        let filename = save_run(0, &points, &result).expect("save_run large payload");
        let loaded = load_run(&filename).expect("load_run large payload");

        assert_eq!(loaded.data_points.len(), n_points);
        assert_f64_eq(loaded.data_points[0].h_mm, points[0].h_mm);
        assert_f64_eq(loaded.data_points[500].h_mm, points[500].h_mm);
        assert_f64_eq(loaded.data_points[999].h_mm, points[999].h_mm);
        assert_eq!(loaded.result.residuals_us.len(), n_points);
    }

    #[test]
    fn test_concurrent_saves_no_data_loss() {
        let _td = TempDir::new();
        let n = 100;
        let mut handles = Vec::with_capacity(n);

        for i in 0..n as u8 {
            handles.push(std::thread::spawn(move || {
                let points = vec![CalibrationPoint {
                    h_mm: 100.0,
                    v_true_ms: 1.4,
                    dt_meas_us: 7290.0,
                    v_meas_ms: 1.399,
                }];
                let result = FitResult {
                    l_eff_um: 10_000.0 + i as f64,
                    tau_offset_ns: 0.0,
                    r_squared: 1.0,
                    residuals_us: vec![0.0],
                    outlier_indices: vec![],
                    warning: None,
                    diagnostics: None,
                };
                save_run(i, &points, &result)
            }));
        }

        for (i, handle) in handles.into_iter().enumerate() {
            handle
                .join()
                .expect("thread panicked")
                .unwrap_or_else(|e| panic!("save_run thread {i} failed: {e}"));
        }

        let runs = list_runs();
        assert_eq!(runs.len(), n, "all {n} runs should be present after concurrent saves");
    }

    // ------------------------------------------------------------------
    // Tests — safety / edge cases
    // ------------------------------------------------------------------

    #[test]
    fn test_load_run_rejects_path_traversal() {
        // These tests don't need filesystem mutation, so no TempDir required
        assert!(load_run("../etc/passwd").is_none(), "path traversal blocked");
        assert!(load_run("runs/../calibration.json").is_none(), "slash blocked");
        assert!(load_run("").is_none(), "empty filename blocked");
    }

    #[test]
    fn test_load_run_nonexistent_file() {
        let _td = TempDir::new();
        let result = load_run("no_such_file.json");
        assert!(result.is_none(), "nonexistent file should return None");
    }

    #[test]
    fn test_delete_run_rejects_path_traversal() {
        assert!(delete_run("../etc/passwd").is_err(), "path traversal blocked");
        assert!(delete_run("").is_err(), "empty filename blocked");
    }

    #[test]
    fn test_save_run_creates_directory() {
        let _td = TempDir::new();
        let data = make_test_run_data(0);
        // RUNS_DIR ("data/runs") does not exist yet — save_run should create it
        save_run(data.gate, &data.data_points, &data.result)
            .expect("save_run should create directory");
        let runs_dir = Path::new(RUNS_DIR);
        assert!(runs_dir.exists(), "runs directory should have been created");
    }

    #[test]
    fn test_list_runs_filters_non_json() {
        let _td = TempDir::new();
        // Save a real run
        let data = make_test_run_data(0);
        save_run(data.gate, &data.data_points, &data.result).expect("save_run");

        // Create a non-.json file in the runs dir
        fs::write(Path::new(RUNS_DIR).join("readme.txt"), "hello").expect("write txt");
        fs::write(Path::new(RUNS_DIR).join("data.csv"), "a,b,c").expect("write csv");

        let runs = list_runs();
        assert_eq!(runs.len(), 1, "only .json files should be listed");
        assert!(runs[0].ends_with(".json"), "listed names should end with .json");
    }

    #[test]
    fn test_calibration_bak_is_created_on_successful_load() {
        let _td = TempDir::new();
        fs::create_dir_all("data").expect("create data dir");

        // Write a valid calibration
        let cal = SavedCalibration {
            version: 99,
            gates: HashMap::new(),
            last_updated: "fresh".to_string(),
        };
        let json = serde_json::to_string(&cal).unwrap();
        fs::write("data/calibration.json", &json).expect("write calibration.json");

        // Load — this should create a .bak
        let loaded = load();
        assert_eq!(loaded.version, 99);

        // Verify .bak was created
        assert!(Path::new("data/calibration.json.bak").exists(), ".bak should exist after load");
        let bak_content = fs::read_to_string("data/calibration.json.bak").unwrap();
        let bak_cal: SavedCalibration = serde_json::from_str(&bak_content).unwrap();
        assert_eq!(bak_cal.version, 99);
    }

    #[test]
    fn test_calibration_atomic_write_no_tmp_left() {
        let _td = TempDir::new();
        let cal = SavedCalibration::default();
        save(&cal).expect("save calibration");

        let main_path = Path::new(CALIBRATION_FILE);
        let tmp_path = main_path.with_extension("json.tmp");

        assert!(main_path.exists(), "main calibration file exists");
        assert!(!tmp_path.exists(), "temporary calibration file should have been removed");
    }

    #[test]
    fn test_calibration_bak_fallback_chain() {
        let _td = TempDir::new();
        fs::create_dir_all("data").expect("create data dir");

        // both main and bak are corrupted — should still return defaults
        fs::write("data/calibration.json", "bad").unwrap();
        fs::write("data/calibration.json.bak", "also bad").unwrap();

        let cal = load();
        let default = SavedCalibration::default();
        assert_eq!(cal.version, default.version, "should fall back to defaults when both files corrupt");
    }
}
