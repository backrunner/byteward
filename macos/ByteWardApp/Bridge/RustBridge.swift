import Foundation
import CByteWardCore

/// Thread-safe RAII Swift bridge over the `byteward-core` Rust engine.
final class RustBridge: @unchecked Sendable {
    static let shared = RustBridge()

    private let engine: OpaquePointer
    private let decoder = JSONDecoder()
    private let encoder = JSONEncoder()

    init() {
        guard let ptr = bw_engine_create() else {
            fatalError("Failed to initialize ByteWard Rust engine")
        }
        self.engine = ptr
    }

    deinit {
        bw_engine_destroy(engine)
    }

    // MARK: - Zero-Allocation High-Frequency Calls

    func pollTelemetry(flags: UInt32) -> TelemetrySample {
        let raw = bw_engine_poll_telemetry(engine, flags)
        return TelemetrySample(cSnap: raw)
    }

    func getScanProgress() -> ScanProgressState {
        let raw = bw_engine_get_scan_progress(engine)
        return ScanProgressState(cProg: raw)
    }

    func startDiskScan(
        rootPath: String,
        maxThreads: UInt32 = 0,
        forceFullRescan: Bool = false
    ) -> Bool {
        rootPath.withCString { cPath in
            bw_engine_start_disk_scan_ex(engine, cPath, maxThreads, forceFullRescan)
        }
    }

    func setScanFocus(nodeId: UInt32) {
        bw_engine_set_scan_focus(engine, nodeId)
    }

    func cancelDiskScan() {
        bw_engine_cancel_disk_scan(engine)
    }

    func pruneDeletedPaths(_ paths: [String]) -> Bool {
        guard let jsonData = try? encoder.encode(paths),
              let jsonStr = String(data: jsonData, encoding: .utf8) else {
            return false
        }
        return jsonStr.withCString { cJson in
            bw_engine_prune_deleted_paths(engine, cJson)
        }
    }

    // MARK: - Structured JSON Payloads

    func fetchSystemInfo() -> SystemHardwareInfo {
        let buf = bw_engine_system_info_json(engine)
        return decodeBuffer(buf) ?? .placeholder
    }

    func queryTreemap(
        nodeId: UInt32,
        viewportWidth: Double,
        viewportHeight: Double,
        maxTiles: UInt32 = 120
    ) -> TreemapQueryResponse? {
        let buf = bw_engine_query_treemap_json(
            engine,
            nodeId,
            max(200, viewportWidth),
            max(200, viewportHeight),
            maxTiles
        )
        return decodeBuffer(buf)
    }

    func evaluateFolderAI(path: String) -> DecisionVerdict? {
        path.withCString { cPath in
            let buf = bw_engine_evaluate_folder_ai_json(engine, cPath)
            return decodeBuffer(buf)
        }
    }

    func scanCacheRules(extraWorkspaceRoots: [String] = []) -> CacheRulesScanReport? {
        let jsonStr: String
        if let data = try? encoder.encode(extraWorkspaceRoots),
           let s = String(data: data, encoding: .utf8) {
            jsonStr = s
        } else {
            jsonStr = "[]"
        }
        return jsonStr.withCString { cJson in
            let buf = bw_engine_scan_cache_rules_json(engine, cJson)
            return decodeBuffer(buf)
        }
    }

    func validateCleanupPaths(_ paths: [String]) -> CleanupValidationReport? {
        guard let data = try? encoder.encode(paths),
              let jsonStr = String(data: data, encoding: .utf8) else {
            return nil
        }
        return jsonStr.withCString { cJson in
            let buf = bw_engine_validate_cleanup_paths_json(engine, cJson)
            return decodeBuffer(buf)
        }
    }

    func recheckCleanup(_ candidate: CleanupCandidate) -> CleanupValidationReport? {
        guard let data = try? encoder.encode(candidate),
              let json = String(data: data, encoding: .utf8) else { return nil }
        let result: CleanupValidationReport? = json.withCString {
            decodeBuffer(bw_engine_recheck_cleanup_json(engine, $0))
        }
        // A decoder or older library ignoring the optional field is never
        // sufficient evidence for a selection bound to a comparison.
        if candidate.reference_path != nil, let result, !result.valid_paths.isEmpty,
           result.copy_status != "matched" { return nil }
        return result
    }

    func benchmarkDecisionModel(iterations: UInt32 = 51_200) -> ModelBenchmarkReport? {
        let buf = bw_engine_benchmark_model_json(engine, iterations)
        return decodeBuffer(buf)
    }

    // MARK: - Buffer Helper

    private func decodeBuffer<T: Decodable>(_ buf: BWStringBuffer) -> T? {
        defer { bw_free_string(buf) }
        guard let ptr = buf.ptr, buf.len > 0 else { return nil }
        let data = Data(bytes: ptr, count: buf.len)
        return try? decoder.decode(T.self, from: data)
    }
}
