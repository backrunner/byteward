import XCTest
import CByteWardCore
@testable import ByteWard

final class ByteWardBridgeTests: XCTestCase {
    func testPreflightRechecksNestedEvidenceWithoutMovingFiles() throws {
        let bridge = RustBridge()
        let fm = FileManager.default
        let root = fm.temporaryDirectory.resolvingSymlinksInPath().appendingPathComponent(UUID().uuidString)
        let target = root.appendingPathComponent("target")
        let deps = target.appendingPathComponent("release/deps")
        try fm.createDirectory(at: deps, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: root) }
        let manifest = root.appendingPathComponent("Cargo.toml")
        try Data("[package]".utf8).write(to: manifest)
        let source = root.appendingPathComponent("lib.rs")
        try Data("fn demo() {}".utf8).write(to: source)
        let object = deps.appendingPathComponent("library.o")
        try Data(repeating: 7, count: 524_288).write(to: object)
        let old = Date(timeIntervalSinceNow: -110 * 86_400)
        func age(_ url: URL) throws {
            try fm.setAttributes([.modificationDate: old], ofItemAtPath: url.path)
        }
        for url in [manifest, source, object, deps, deps.deletingLastPathComponent(), target] { try age(url) }

        XCTAssertTrue(bridge.startDiskScan(rootPath: root.path, maxThreads: 2, forceFullRescan: true))
        for _ in 0..<100 where bridge.getScanProgress().isScanning {
            Thread.sleep(forTimeInterval: 0.025)
        }
        let tree = try XCTUnwrap(bridge.queryTreemap(nodeId: 0, viewportWidth: 800, viewportHeight: 500))
        let item = try XCTUnwrap(tree.tiles.first { $0.name == "target" })
        XCTAssertEqual(item.ai_verdict.recovery, "project_build")
        XCTAssertEqual(item.verdict, .rebuildable)
        XCTAssertGreaterThanOrEqual(item.ai_verdict.reclaim_score, 0.65)
        XCTAssertTrue(item.isCheckable)
        XCTAssertTrue(item.recommended(at: 0.65))
        XCTAssertFalse(item.recommended(at: 0.90))
        let frozen = item.candidate(threshold: 0.65)
        XCTAssertEqual(bridge.recheckCleanup(frozen)?.valid_paths, [item.path])
        let backup = deps.appendingPathComponent("sole-copy.BAK")
        try Data().write(to: backup)
        // Size, top-level mtime and even the newest descendant mtime stay the same.
        try age(backup)
        try age(deps)
        let changed = try XCTUnwrap(bridge.recheckCleanup(frozen))
        XCTAssertTrue(changed.valid_paths.isEmpty)
        XCTAssertEqual(changed.blocked_paths.first?.path, item.path)
        XCTAssertTrue(fm.fileExists(atPath: backup.path))
        let standalone = try XCTUnwrap(bridge.evaluateFolderAI(path: target.path))
        XCTAssertEqual(RustBridge().evaluateFolderAI(path: target.path)?.recommended_action, standalone.recommended_action)
        XCTAssertEqual(standalone.recommended_action, "review")
        XCTAssertEqual(standalone.reclaim_score, 0)
        XCTAssertTrue(standalone.reasons.first?.contains(".bak") == true)

        // A manual review applies only to what was shown at selection time.
        let reviewed = CleanupCandidate(path: item.path, bytes: item.size_bytes, modified: item.latest_mtime,
                                        verdict: standalone, threshold: 0.65)
        XCTAssertEqual(bridge.recheckCleanup(reviewed)?.valid_paths, [item.path])
        let mesh = deps.appendingPathComponent("only-copy.obj")
        try fm.moveItem(at: backup, to: mesh)
        try age(deps)
        XCTAssertEqual(bridge.recheckCleanup(reviewed)?.valid_paths, [])
        let key = deps.appendingPathComponent("id_ed25519")
        try fm.moveItem(at: mesh, to: key)
        try age(deps)
        let protected = try XCTUnwrap(bridge.evaluateFolderAI(path: target.path))
        XCTAssertTrue(protected.hard_protected)
        XCTAssertFalse(protected.allowsManualSelection)
        XCTAssertEqual(bridge.recheckCleanup(frozen)?.valid_paths, [])
        XCTAssertTrue(fm.fileExists(atPath: key.path))
    }

    func testSwiftToRustTelemetryAndModelPipeline() throws {
        guard let engine = bw_engine_create() else {
            XCTFail("bw_engine_create returned nil")
            return
        }
        defer { bw_engine_destroy(engine) }

        // 1. Hardware Info JSON across FFI
        let infoBuf = bw_engine_system_info_json(engine)
        defer { bw_free_string(infoBuf) }
        XCTAssertNotNil(infoBuf.ptr)
        XCTAssertGreaterThan(infoBuf.len, 10)
        let infoJSON = String(bytes: Data(bytes: infoBuf.ptr!, count: infoBuf.len), encoding: .utf8) ?? ""
        XCTAssertTrue(infoJSON.contains("volumes"))

        // 2. Zero-allocation Telemetry Poll across FFI
        let allFlags = UInt32(BW_SENSOR_ALL.rawValue)
        let snap = bw_engine_poll_telemetry(engine, allFlags)
        XCTAssertGreaterThan(snap.disk_total_bytes, 0)
        XCTAssertGreaterThan(snap.mem_total_bytes, 0)
        XCTAssertGreaterThan(snap.cpu_core_count, 0)

        // 3. Parallel Disk Scan + Squarified Treemap + TinyDecisionModel across FFI
        let fm = FileManager.default
        let project = fm.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let output = project.appendingPathComponent("target")
        try fm.createDirectory(at: output, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: project) }
        let manifest = project.appendingPathComponent("Cargo.toml")
        let source = project.appendingPathComponent("lib.rs")
        try Data("fn demo() {}".utf8).write(to: source)
        let object = output.appendingPathComponent("app.o")
        try Data("[package]".utf8).write(to: manifest)
        try Data(repeating: 1, count: 3 << 20).write(to: object)
        let modified = Date(timeIntervalSinceNow: -90 * 86400)
        for url in [manifest, source, object, output] {
            try fm.setAttributes([.modificationDate: modified], ofItemAtPath: url.path)
        }
        XCTAssertTrue(project.path.withCString { bw_engine_start_disk_scan_ex(engine, $0, 4, true) })
        let deadline = Date().addingTimeInterval(10)
        var prog = bw_engine_get_scan_progress(engine)
        while prog.is_scanning && Date() < deadline {
            Thread.sleep(forTimeInterval: 0.01)
            prog = bw_engine_get_scan_progress(engine)
        }
        XCTAssertTrue(prog.is_completed)
        XCTAssertEqual(prog.scanned_files, 3)

        let treeBuf = bw_engine_query_treemap_json(engine, 0, 800.0, 500.0, 60)
        defer { bw_free_string(treeBuf) }
        let tree = try JSONDecoder().decode(TreemapQueryResponse.self,
            from: Data(bytes: try XCTUnwrap(treeBuf.ptr), count: treeBuf.len))
        let item = try XCTUnwrap(tree.tiles.first { $0.name == "target" })
        XCTAssertFalse(tree.is_from_cache)
        XCTAssertEqual(item.ai_verdict.recommended_action, "rebuildable_clean")
        XCTAssertEqual(item.ai_verdict.recovery, "project_build")
        XCTAssertEqual(item.verdict, .rebuildable)
        XCTAssertGreaterThanOrEqual(item.ai_verdict.reclaim_score, 0.65)
        XCTAssertTrue(item.isCheckable)
        XCTAssertTrue(item.recommended(at: 0.65))
        XCTAssertFalse(item.recommended(at: 0.90))
        XCTAssertEqual(tree.reclaimable_recommended_bytes, item.size_bytes)
        XCTAssertEqual(item.ai_verdict.class_probabilities.reduce(0, +), 1, accuracy: 0.00001)

        // 4. Cache rules are exercised in the live journal test with an isolated HOME.
        // Verify SIP / credential paths are strictly blocked by Rust validation
        let guardBuf = "[\"/System/Library\",\"/Users\"]".withCString { cBlocked in
            bw_engine_validate_cleanup_paths_json(engine, cBlocked)
        }
        defer { bw_free_string(guardBuf) }
        let guardJSON = String(bytes: Data(bytes: guardBuf.ptr!, count: guardBuf.len), encoding: .utf8) ?? ""
        XCTAssertTrue(guardJSON.contains("\"valid_paths\":[]"))

        // 5. TinyDecisionModel Micro-benchmark
        let benchBuf = bw_engine_benchmark_model_json(engine, 5000)
        defer { bw_free_string(benchBuf) }
        let bench = try JSONDecoder().decode(ModelBenchmarkReport.self,
            from: Data(bytes: try XCTUnwrap(benchBuf.ptr), count: benchBuf.len))
        XCTAssertEqual(bench.model_id, "ByteWard-TinyDM-v2")
        XCTAssertTrue(bench.architecture.contains("96"))
        XCTAssertTrue((0...1).contains(bench.validation_accuracy))
        XCTAssertGreaterThan(bench.parameter_footprint_bytes, 0)
    }
}
