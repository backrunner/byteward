#ifndef BYTEWARD_CORE_H
#define BYTEWARD_CORE_H

#include <stdint.h>
#include <stdbool.h>
#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

// Opaque engine handle holding telemetry state, progressive disk arena, and local AI model.
typedef struct BWEngine BWEngine;

// Bitflags controlling which hardware subsystems are sampled on a telemetry tick.
// Disabled subsystems incur ZERO syscalls when neither requested nor visible.
enum BWSensorFlags {
    BW_SENSOR_DISK    = 1 << 0,
    BW_SENSOR_CPU     = 1 << 1,
    BW_SENSOR_MEMORY  = 1 << 2,
    BW_SENSOR_GPU     = 1 << 3,
    BW_SENSOR_THERMAL = 1 << 4,
    BW_SENSOR_FAN     = 1 << 5,
    BW_SENSOR_NETWORK = 1 << 6,
    BW_SENSOR_ALL     = 0x7F
};

typedef struct {
    char name[32];
    int32_t current_rpm;
    int32_t min_rpm;
    int32_t max_rpm;
    float load_percent;
} BWFanReading;

// Zero-allocation flat telemetry snapshot returned across FFI in < 1 microsecond.
typedef struct {
    uint64_t timestamp_ms;
    uint32_t active_flags;

    // Primary Disk (root volume "/")
    uint64_t disk_total_bytes;
    uint64_t disk_used_bytes;
    uint64_t disk_avail_bytes;
    float disk_usage_percent;
    double disk_read_bytes_per_sec;
    double disk_write_bytes_per_sec;

    // CPU
    float cpu_total_percent;
    float cpu_user_percent;
    float cpu_system_percent;
    float cpu_efficiency_cluster_percent;
    float cpu_performance_cluster_percent;
    uint32_t cpu_core_count;
    uint32_t cpu_perf_core_count;
    uint32_t cpu_eff_core_count;
    float cpu_core_usages[32];
    double load_avg_1m;
    double load_avg_5m;
    double load_avg_15m;

    // Memory
    uint64_t mem_total_bytes;
    uint64_t mem_used_bytes;
    uint64_t mem_app_bytes;
    uint64_t mem_wired_bytes;
    uint64_t mem_compressed_bytes;
    uint64_t mem_cached_bytes;
    uint64_t swap_total_bytes;
    uint64_t swap_used_bytes;
    float mem_usage_percent;
    uint32_t mem_pressure_level; // 1 = Normal, 2 = Warn, 4 = Critical

    // GPU (Apple Silicon / IOKit IOAccelerator)
    bool gpu_available;
    float gpu_device_percent;
    float gpu_renderer_percent;
    float gpu_tiler_percent;
    uint64_t gpu_in_use_memory_bytes;
    uint64_t gpu_alloc_memory_bytes;

    // Thermal & Fans (AppleSMC + IOHID)
    bool thermal_available;
    float cpu_temp_celsius;
    float gpu_temp_celsius;
    float soc_max_temp_celsius;
    uint32_t thermal_pressure_state; // 0 = Nominal, 1 = Fair, 2 = Serious, 3 = Critical

    uint32_t fan_count;
    BWFanReading fans[4];

    // Network (Active physical interfaces)
    double net_rx_bytes_per_sec;
    double net_tx_bytes_per_sec;
    uint64_t net_total_rx_bytes;
    uint64_t net_total_tx_bytes;
    char net_primary_interface[16];
} BWTelemetrySnapshot;

// Zero-allocation live progress snapshot for progressive disk scanning.
typedef struct {
    bool is_scanning;
    bool is_completed;
    bool was_cancelled;
    uint64_t scanned_files;
    uint64_t scanned_dirs;
    uint64_t scanned_bytes;
    uint64_t elapsed_ms;
    uint32_t root_node_id;
    char current_path[256];
} BWScanProgress;

// Owned UTF-8 JSON buffer returned by Rust; caller frees via bw_free_string().
typedef struct {
    char *ptr;
    size_t len;
} BWStringBuffer;

// Engine lifecycle
BWEngine *bw_engine_create(void);
void bw_engine_destroy(BWEngine *engine);

// Hardware metadata JSON (CPU brand, GPU model, cluster names, all mounted volumes)
BWStringBuffer bw_engine_system_info_json(BWEngine *engine);

// Fast selective telemetry poll (zero heap allocation)
BWTelemetrySnapshot bw_engine_poll_telemetry(BWEngine *engine, uint32_t sensor_flags);

// Progressive disk scan lifecycle (instant non-blocking cancellation + FSEvents warm cache support)
bool bw_engine_start_disk_scan(BWEngine *engine, const char *root_path, uint32_t max_threads);
bool bw_engine_start_disk_scan_ex(
    BWEngine *engine,
    const char *root_path,
    uint32_t max_threads,
    bool force_full_rescan
);
void bw_engine_set_scan_focus(const BWEngine *engine, uint32_t focus_node_id);
void bw_engine_cancel_disk_scan(BWEngine *engine);
BWScanProgress bw_engine_get_scan_progress(const BWEngine *engine);

// Query squarified treemap layout + AI decision model evaluations (works LIVE during progressive scanning!)
BWStringBuffer bw_engine_query_treemap_json(
    const BWEngine *engine,
    uint32_t node_id,
    double viewport_width,
    double viewport_height,
    uint32_t max_tiles
);

// Evaluate any standalone folder path with the local TinyDecisionModel on demand
BWStringBuffer bw_engine_evaluate_folder_ai_json(const BWEngine *engine, const char *folder_path);

// Scan built-in cache cleanup rules (reuses ProgressiveArena in-memory subtrees with zero duplicate I/O!)
BWStringBuffer bw_engine_scan_cache_rules_json(
    const BWEngine *engine,
    const char *extra_workspace_roots_json
);

// Lightweight path validation and size estimate.
BWStringBuffer bw_engine_validate_cleanup_paths_json(
    const BWEngine *engine,
    const char *paths_json
);

// Re-read one selection without a cached scan. Pair the original recovery
// value with recommended_action, reasons and change_token. Optional reference_path is
// supplied only on an explicit local copy check and reads regular-file bytes.
// The result's copy_status is matched, different, blocked, or null when absent.
BWStringBuffer bw_engine_recheck_cleanup_json(const BWEngine *engine, const char *candidate_json);

// Notify the arena after items were moved to Trash so Treemap updates instantaneously without full rescan!
bool bw_engine_prune_deleted_paths(BWEngine *engine, const char *paths_json);

// Run micro-benchmark of the local Accelerate AMX + NEON AI decision model
BWStringBuffer bw_engine_benchmark_model_json(const BWEngine *engine, uint32_t iterations);

// Free string buffers returned by Rust
void bw_free_string(BWStringBuffer buf);

#ifdef __cplusplus
}
#endif

#endif // BYTEWARD_CORE_H
