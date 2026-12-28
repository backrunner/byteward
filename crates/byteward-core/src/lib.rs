pub mod ffi;
pub mod model;
pub mod rules;
pub mod scanner;
pub mod telemetry;

use ffi::{BWScanProgress, BWStringBuffer, BWTelemetrySnapshot};
use libc::c_char;
use model::TinyDecisionModel;
use rules::cleaner::validate_cleanup_paths;
use scanner::arena::ProgressiveArena;
use scanner::treemap::build_treemap_response;
use scanner::{launch_progressive_scan, scan_directory_parallel, LiveScanState};
use std::ffi::CStr;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;
use telemetry::TelemetryCollector;

pub struct BWEngine {
    pub telemetry: Mutex<TelemetryCollector>,
    pub model: Arc<TinyDecisionModel>,
    pub arena: Arc<RwLock<Option<Arc<ProgressiveArena>>>>,
    pub active_scan: RwLock<Arc<LiveScanState>>,
}

impl BWEngine {
    pub fn new() -> Self {
        Self {
            telemetry: Mutex::new(TelemetryCollector::new()),
            model: Arc::new(TinyDecisionModel::load_embedded()),
            arena: Arc::new(RwLock::new(None)),
            active_scan: RwLock::new(Arc::new(LiveScanState::default())),
        }
    }
}

impl Default for BWEngine {
    fn default() -> Self {
        Self::new()
    }
}

#[no_mangle]
pub extern "C" fn bw_engine_create() -> *mut BWEngine {
    Box::into_raw(Box::new(BWEngine::new()))
}

#[no_mangle]
pub unsafe extern "C" fn bw_engine_destroy(engine: *mut BWEngine) {
    if !engine.is_null() {
        let eng = Box::from_raw(engine);
        if let Ok(st) = eng.active_scan.read() {
            st.cancel_flag.store(true, Ordering::Release);
        }
        drop(eng);
    }
}

#[no_mangle]
pub unsafe extern "C" fn bw_engine_system_info_json(engine: *mut BWEngine) -> BWStringBuffer {
    if engine.is_null() {
        return BWStringBuffer::empty();
    }
    let eng = &*engine;
    let Ok(tel) = eng.telemetry.lock() else {
        return BWStringBuffer::empty();
    };
    let info = tel.system_info();
    serde_json::to_string(&info)
        .map(BWStringBuffer::from_string)
        .unwrap_or_else(|_| BWStringBuffer::empty())
}

#[no_mangle]
pub unsafe extern "C" fn bw_engine_poll_telemetry(
    engine: *mut BWEngine,
    sensor_flags: u32,
) -> BWTelemetrySnapshot {
    if engine.is_null() {
        return BWTelemetrySnapshot::default();
    }
    let eng = &*engine;
    let Ok(mut tel) = eng.telemetry.lock() else {
        return BWTelemetrySnapshot::default();
    };
    tel.poll(sensor_flags)
}

#[no_mangle]
pub unsafe extern "C" fn bw_engine_start_disk_scan(
    engine: *mut BWEngine,
    root_path: *const c_char,
    max_threads: u32,
) -> bool {
    bw_engine_start_disk_scan_ex(engine, root_path, max_threads, false)
}

#[no_mangle]
pub unsafe extern "C" fn bw_engine_start_disk_scan_ex(
    engine: *mut BWEngine,
    root_path: *const c_char,
    max_threads: u32,
    force_full_rescan: bool,
) -> bool {
    if engine.is_null() || root_path.is_null() {
        return false;
    }
    let eng = &*engine;
    let Ok(path_str) = CStr::from_ptr(root_path).to_str() else {
        return false;
    };
    let target = PathBuf::from(path_str);
    if !target.exists() {
        return false;
    }

    // Non-blocking instant cancellation of any previous scan session (0ms caller wait!)
    if let Ok(prev_guard) = eng.active_scan.read() {
        prev_guard.cancel_flag.store(true, Ordering::Release);
    }

    let fresh_state = Arc::new(LiveScanState::default());
    if let Ok(mut st) = fresh_state.started_at.lock() {
        *st = Some(Instant::now());
    }
    if let Ok(mut cp) = fresh_state.current_path.write() {
        *cp = path_str.to_string();
    }
    fresh_state.is_scanning.store(true, Ordering::Release);

    if let Ok(mut slot) = eng.active_scan.write() {
        *slot = Arc::clone(&fresh_state);
    }

    launch_progressive_scan(
        &target,
        max_threads as usize,
        force_full_rescan,
        fresh_state,
        Arc::clone(&eng.arena),
    )
}

#[no_mangle]
pub unsafe extern "C" fn bw_engine_set_scan_focus(
    engine: *const BWEngine,
    focus_node_id: u32,
) {
    if engine.is_null() {
        return;
    }
    let eng = &*engine;
    if let Ok(st) = eng.active_scan.read() {
        st.focus_node_id.store(focus_node_id, Ordering::Release);
    }
}

#[no_mangle]
pub unsafe extern "C" fn bw_engine_cancel_disk_scan(engine: *mut BWEngine) {
    if engine.is_null() {
        return;
    }
    let eng = &*engine;
    if let Ok(st) = eng.active_scan.read() {
        st.cancel_flag.store(true, Ordering::Release);
    }
}

#[no_mangle]
pub unsafe extern "C" fn bw_engine_get_scan_progress(engine: *const BWEngine) -> BWScanProgress {
    if engine.is_null() {
        return LiveScanState::default().snapshot(0);
    }
    let eng = &*engine;
    let root_id = eng
        .arena
        .read()
        .ok()
        .and_then(|g| g.as_ref().and_then(|a| a.root_id))
        .unwrap_or(0);
    if let Ok(st) = eng.active_scan.read() {
        st.snapshot(root_id)
    } else {
        LiveScanState::default().snapshot(root_id)
    }
}

#[no_mangle]
pub unsafe extern "C" fn bw_engine_query_treemap_json(
    engine: *const BWEngine,
    node_id: u32,
    viewport_width: f64,
    viewport_height: f64,
    max_tiles: u32,
) -> BWStringBuffer {
    if engine.is_null() {
        return BWStringBuffer::empty();
    }
    let eng = &*engine;
    // Clone only the `Arc<ProgressiveArena>` under brief read lock so queries run 100% lock-free concurrently!
    let arena_arc = eng
        .arena
        .read()
        .ok()
        .and_then(|g| g.as_ref().cloned());
    let Some(arena) = arena_arc else {
        return BWStringBuffer::empty();
    };
    let Some(resp) = build_treemap_response(
        &arena,
        &eng.model,
        node_id,
        viewport_width,
        viewport_height,
        max_tiles as usize,
    ) else {
        return BWStringBuffer::empty();
    };
    serde_json::to_string(&resp)
        .map(BWStringBuffer::from_string)
        .unwrap_or_else(|_| BWStringBuffer::empty())
}

#[no_mangle]
pub unsafe extern "C" fn bw_engine_evaluate_folder_ai_json(
    engine: *const BWEngine,
    folder_path: *const c_char,
) -> BWStringBuffer {
    if engine.is_null() || folder_path.is_null() {
        return BWStringBuffer::empty();
    }
    let eng = &*engine;
    let Ok(p_str) = CStr::from_ptr(folder_path).to_str() else {
        return BWStringBuffer::empty();
    };

    // Explicit folder evaluation asks about the current disk state. A
    // previous treemap can predate edits anywhere below this directory.
    let temp_state = Arc::new(LiveScanState::default());
    if let Some(temp_arena) = scan_directory_parallel(&PathBuf::from(p_str), 3, &temp_state) {
        if let Some(rid) = temp_arena.root_id {
            if let Some(node) = temp_arena.snapshot_disk_node(rid) {
                let verdict = eng.model.evaluate_node(&node);
                return serde_json::to_string(&verdict)
                    .map(BWStringBuffer::from_string)
                    .unwrap_or_else(|_| BWStringBuffer::empty());
            }
        }
    }
    BWStringBuffer::empty()
}

#[no_mangle]
pub unsafe extern "C" fn bw_engine_scan_cache_rules_json(
    engine: *const BWEngine,
    extra_workspace_roots_json: *const c_char,
) -> BWStringBuffer {
    if engine.is_null() {
        return BWStringBuffer::empty();
    }
    let eng = &*engine;
    let extra_roots: Vec<String> = if !extra_workspace_roots_json.is_null() {
        CStr::from_ptr(extra_workspace_roots_json)
            .to_str()
            .ok()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let arena_arc = eng.arena.read().ok().and_then(|g| g.as_ref().cloned());
    let report = rules::scan_with_model(&extra_roots, arena_arc.as_deref(), &eng.model);
    serde_json::to_string(&report)
        .map(BWStringBuffer::from_string)
        .unwrap_or_else(|_| BWStringBuffer::empty())
}

#[no_mangle]
pub unsafe extern "C" fn bw_engine_validate_cleanup_paths_json(
    engine: *const BWEngine,
    paths_json: *const c_char,
) -> BWStringBuffer {
    if engine.is_null() || paths_json.is_null() {
        return BWStringBuffer::empty();
    }
    let eng = &*engine;
    let Ok(json_str) = CStr::from_ptr(paths_json).to_str() else {
        return BWStringBuffer::empty();
    };
    let paths: Vec<String> = serde_json::from_str(json_str).unwrap_or_default();
    let arena_arc = eng.arena.read().ok().and_then(|g| g.as_ref().cloned());
    let report = validate_cleanup_paths(&paths, arena_arc.as_deref());
    serde_json::to_string(&report)
        .map(BWStringBuffer::from_string)
        .unwrap_or_else(|_| BWStringBuffer::empty())
}

/// # Safety
/// The engine must remain live during the call, and candidate_json must
/// reference a NUL-terminated string. Release the result with bw_free_string.
#[no_mangle]
pub unsafe extern "C" fn bw_engine_recheck_cleanup_json(
    engine: *const BWEngine,
    candidate_json: *const c_char,
) -> BWStringBuffer {
    if engine.is_null() || candidate_json.is_null() {
        return BWStringBuffer::empty();
    }
    let Ok(candidate) = serde_json::from_slice(CStr::from_ptr(candidate_json).to_bytes()) else {
        return BWStringBuffer::empty();
    };
    let report = rules::cleaner::recheck_cleanup(&candidate, &(*engine).model);
    serde_json::to_string(&report)
        .map(BWStringBuffer::from_string)
        .unwrap_or_else(|_| BWStringBuffer::empty())
}

#[no_mangle]
pub unsafe extern "C" fn bw_engine_prune_deleted_paths(
    engine: *mut BWEngine,
    paths_json: *const c_char,
) -> bool {
    if engine.is_null() || paths_json.is_null() {
        return false;
    }
    let eng = &*engine;
    let Ok(json_str) = CStr::from_ptr(paths_json).to_str() else {
        return false;
    };
    let paths: Vec<String> = serde_json::from_str(json_str).unwrap_or_default();
    if paths.is_empty() {
        return false;
    }
    let arena_arc = eng.arena.read().ok().and_then(|g| g.as_ref().cloned());
    if let Some(arena) = arena_arc {
        return arena.prune_paths(&paths) > 0;
    }
    false
}

#[no_mangle]
pub unsafe extern "C" fn bw_engine_benchmark_model_json(
    engine: *const BWEngine,
    iterations: u32,
) -> BWStringBuffer {
    if engine.is_null() {
        return BWStringBuffer::empty();
    }
    let eng = &*engine;
    let report = eng.model.benchmark(iterations);
    serde_json::to_string(&report)
        .map(BWStringBuffer::from_string)
        .unwrap_or_else(|_| BWStringBuffer::empty())
}

#[no_mangle]
pub unsafe extern "C" fn bw_free_string(buf: BWStringBuffer) {
    if !buf.ptr.is_null() && buf.len > 0 {
        let slice = std::slice::from_raw_parts_mut(buf.ptr as *mut u8, buf.len);
        let _ = Box::from_raw(slice as *mut [u8]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ffi::BW_SENSOR_ALL;
    use crate::scanner::arena::{NodeComposition, EXT_BUCKET_BUILD, EXT_BUCKET_SOURCE};
    use crate::scanner::treemap::{squarify_layout, TreemapRect};

    #[test]
    fn test_live_macos_hardware_telemetry() {
        let mut collector = TelemetryCollector::new();
        let info = collector.system_info();
        println!("System Info: {:?}", info);
        assert!(info.cpu_total_cores >= 1);
        assert!(info.memory_total_bytes >= 1024 * 1024 * 1024);
        assert!(!info.volumes.is_empty());

        std::thread::sleep(std::time::Duration::from_millis(40));
        let snap = collector.poll(BW_SENSOR_ALL);
        println!(
            "Telemetry: Disk {:.1}%, CPU {:.1}%, Mem {:.1}%, GPU avail={} {:.1}%, Thermal avail={} CPU={:.1}C GPU={:.1}C Fans={}",
            snap.disk_usage_percent,
            snap.cpu_total_percent,
            snap.mem_usage_percent,
            snap.gpu_available,
            snap.gpu_device_percent,
            snap.thermal_available,
            snap.cpu_temp_celsius,
            snap.gpu_temp_celsius,
            snap.fan_count
        );
        assert!(snap.disk_total_bytes > 0);
        assert!(snap.mem_used_bytes > 0);
    }

    #[test]
    fn test_squarified_treemap_geometry() {
        let weights = vec![600.0, 600.0, 400.0, 300.0, 200.0, 200.0, 100.0];
        let bounds = TreemapRect {
            x: 0.0,
            y: 0.0,
            width: 800.0,
            height: 500.0,
        };
        let rects = squarify_layout(&weights, bounds);
        assert_eq!(rects.len(), weights.len());
        let total_area: f64 = rects.iter().map(|r| r.width * r.height).sum();
        assert!((total_area - 400_000.0).abs() < 1e-3);
        for r in &rects {
            assert!(r.width > 0.0 && r.height > 0.0);
            let aspect = (r.width / r.height).max(r.height / r.width);
            assert!(aspect < 4.0, "Squarified tile aspect ratio too thin: {}", aspect);
        }
    }

    #[test]
    fn test_tiny_decision_model_inference_and_guardrails() {
        let model = TinyDecisionModel::load_embedded();
        let bench = model.benchmark(25_600);
        println!("TinyDecisionModel batch benchmark: {:?}", bench);
        assert!(
            bench.avg_latency_us < 10.0,
            "Expected < 10us per dir with AMX+NEON, got {}us",
            bench.avg_latency_us
        );

        let mut target_comp = NodeComposition::default();
        target_comp.parent_project.observe("Cargo.toml", false, 1_700_000_000);
        target_comp.parent_project.observe("lib.rs", false, 1_700_000_000);
        target_comp.bucket_bytes[EXT_BUCKET_BUILD] = 900 * 1024 * 1024;
        let target_node = scanner::arena::DiskNode {
            id: 1,
            parent_id: Some(0),
            name: "target".to_string(),
            path: "/Users/dev/my_project/target".to_string(),
            is_dir: true,
            is_virtual_group: false,
            is_deleted: false,
            size_bytes: 950 * 1024 * 1024,
            shared_bytes: 0,
            own_small_files_bytes: 0,
            own_small_files_count: 0,
            file_count: 4200,
            dir_count: 45,
            latest_mtime: 1_700_000_000,
            depth: 2,
            children: vec![],
            comp: target_comp,
        };
        let v_target = model.evaluate_node(&target_node);
        println!("Target verdict: {:?}", v_target);
        assert!(v_target.reclaim_score > 0.70);
        assert_ne!(v_target.recommended_action, "keep");

        let mut repo_comp = NodeComposition::default();
        repo_comp.has_git_repo = true;
        repo_comp.has_project_manifest = true;
        repo_comp.bucket_bytes[EXT_BUCKET_SOURCE] = 25 * 1024 * 1024;
        let repo_node = scanner::arena::DiskNode {
            id: 2,
            parent_id: Some(0),
            name: "byteward".to_string(),
            path: "/Users/dev/byteward".to_string(),
            is_dir: true,
            is_virtual_group: false,
            is_deleted: false,
            size_bytes: 28 * 1024 * 1024,
            shared_bytes: 0,
            own_small_files_bytes: 0,
            own_small_files_count: 0,
            file_count: 180,
            dir_count: 20,
            latest_mtime: 1_790_000_000,
            depth: 1,
            children: vec![],
            comp: repo_comp,
        };
        let v_repo = model.evaluate_node(&repo_node);
        println!("Repo verdict: {:?}", v_repo);
        assert_eq!(v_repo.recommended_action, "keep");

        let mut ssh_node = repo_node.clone();
        ssh_node.name = ".ssh".to_string();
        ssh_node.path = "/Users/dev/.ssh".to_string();
        let v_ssh = model.evaluate_node(&ssh_node);
        assert_eq!(v_ssh.safety_tier, "protected");
        assert_eq!(v_ssh.reclaim_score, 0.0);
    }

    #[test]
    fn test_progressive_simd_scanner_and_apfs_clone_dedup() {
        // Test our new SIMD + APFS clone-deduping ProgressiveArena on a tiny isolated directory (`crates/`)
        let crates_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let state = Arc::new(LiveScanState::default());
        let arena = scan_directory_parallel(&crates_dir, 2, &state).expect("scan crates_dir");
        assert!(arena.len() >= 5);

        let model = TinyDecisionModel::load_embedded();
        let resp = build_treemap_response(&arena, &model, 0, 800.0, 500.0, 60)
            .expect("treemap response");
        assert!(resp.focus_size_bytes > 0);
        assert!(resp.focus_file_count >= 10);
        assert!(!resp.tiles.is_empty());

        // Verify prefix-tree O(depth) path lookup & reconstruction match 100%
        let src_path = crates_dir.join("src").to_string_lossy().into_owned();
        let src_id = arena.find_by_path(&src_path).expect("find src by prefix tree");
        assert_eq!(arena.reconstruct_path(src_id), src_path);
    }
}
