import XCTest
import CByteWardCore

final class ByteWardBridgeTests: XCTestCase {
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
        let projectDir = FileManager.default.currentDirectoryPath
        let started = projectDir.withCString { cPath in
            bw_engine_start_disk_scan(engine, cPath, 4)
        }
        XCTAssertTrue(started)

        var prog = bw_engine_get_scan_progress(engine)
        var attempts = 0
        while prog.is_scanning && attempts < 100 {
            Thread.sleep(forTimeInterval: 0.03)
            prog = bw_engine_get_scan_progress(engine)
            attempts += 1
        }
        XCTAssertTrue(prog.is_completed)
        XCTAssertGreaterThan(prog.scanned_files, 0)

        let treeBuf = bw_engine_query_treemap_json(engine, 0, 800.0, 500.0, 60)
        defer { bw_free_string(treeBuf) }
        XCTAssertGreaterThan(treeBuf.len, 20)
        let treeJSON = String(bytes: Data(bytes: treeBuf.ptr!, count: treeBuf.len), encoding: .utf8) ?? ""
        XCTAssertTrue(treeJSON.contains("ai_verdict"))
        XCTAssertTrue(treeJSON.contains("tiles"))

        // 4. Built-in Cache Rules Engine & Path Guardrails
        let rulesBuf = "[]".withCString { cEmpty in
            bw_engine_scan_cache_rules_json(engine, cEmpty)
        }
        defer { bw_free_string(rulesBuf) }
        XCTAssertGreaterThan(rulesBuf.len, 10)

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
        XCTAssertGreaterThan(benchBuf.len, 10)
    }
}
