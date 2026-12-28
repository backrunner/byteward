import Darwin
import Foundation
import XCTest
@testable import ByteWard

/// All moves in these tests are renames between fixtures in one private directory.
/// No test calls the application's Trash operation.
final class SelectionIntegrityTests: XCTestCase {
    private let fm = FileManager.default
    private let old = Date(timeIntervalSince1970: 1_650_000_000)

    private func project(in parent: URL? = nil) throws -> URL {
        let root = (parent ?? fm.temporaryDirectory.resolvingSymlinksInPath()).appendingPathComponent(UUID().uuidString)
        try fm.createDirectory(at: root, withIntermediateDirectories: false)
        addTeardownBlock { try FileManager.default.removeItem(at: root) }
        let manifest = root.appendingPathComponent("Cargo.toml")
        try Data("[package]".utf8).write(to: manifest)
        try age(manifest)
        let sources = root.appendingPathComponent("src")
        let file = sources.appendingPathComponent("lib.rs")
        try fm.createDirectory(at: sources, withIntermediateDirectories: false)
        try Data("fn demo() {}".utf8).write(to: file)
        try age(file)
        try age(sources)
        try makeOutput(in: root.appendingPathComponent("target"), byte: 11)
        return root
    }

    private func age(_ url: URL) throws {
        try fm.setAttributes([.modificationDate: old], ofItemAtPath: url.path)
    }

    private func makeOutput(in output: URL, byte: UInt8) throws {
        let nested = output.appendingPathComponent("release")
        try fm.createDirectory(at: nested, withIntermediateDirectories: true)
        let object = nested.appendingPathComponent("lib.o")
        try Data(repeating: byte, count: 3 << 20).write(to: object)
        for url in [object, nested, output] { try age(url) }
    }

    private func scan(_ bridge: RustBridge, _ project: URL, force: Bool = true) throws -> TreemapQueryResponse {
        XCTAssertTrue(bridge.startDiskScan(rootPath: project.path, maxThreads: 2, forceFullRescan: force))
        let deadline = Date().addingTimeInterval(10)
        while bridge.getScanProgress().isScanning && Date() < deadline {
            Thread.sleep(forTimeInterval: 0.01)
        }
        XCTAssertTrue(bridge.getScanProgress().isCompleted)
        return try XCTUnwrap(bridge.queryTreemap(nodeId: 0, viewportWidth: 1000, viewportHeight: 800))
    }

    private func selection(_ bridge: RustBridge, _ project: URL, review: Bool = false) throws -> CleanupCandidate {
        let tree = try scan(bridge, project)
        let item = try XCTUnwrap(tree.tiles.first { $0.name == "target" })
        XCTAssertEqual(item.ai_verdict.recommended_action, review ? "review" : "rebuildable_clean")
        let selected = item.candidate(threshold: 0.65)
        XCTAssertEqual(bridge.recheckCleanup(selected)?.valid_paths, [item.path])
        return selected
    }

    private func checkStale(_ bridge: RustBridge, _ project: URL, _ old: CleanupCandidate) throws {
        let fresh = try selection(bridge, project, review: old.recommended_action == "review")
        XCTAssertEqual(fresh.path, old.path)
        XCTAssertEqual(fresh.size_bytes, old.size_bytes)
        XCTAssertEqual(fresh.latest_mtime, old.latest_mtime)
        XCTAssertEqual(fresh.recommended_action, old.recommended_action)
        XCTAssertEqual(fresh.reasons, old.reasons)
        XCTAssertNotEqual(fresh.change_token, old.change_token)
        let result = try XCTUnwrap(bridge.recheckCleanup(old))
        XCTAssertTrue(result.valid_paths.isEmpty)
        XCTAssertEqual(result.blocked_paths.map(\.path), [old.path])
        XCTAssertEqual(result.estimated_freed_bytes, 0)
    }

    func testRewritingOrRemovingOnlyTheSourceInvalidatesBuildSelection() throws {
        let root = try project()
        let bridge = RustBridge()
        let original = try selection(bridge, root)
        let source = root.appendingPathComponent("src/lib.rs")
        try Data("fn test() {}".utf8).write(to: source, options: .atomic)
        try age(source)
        try age(source.deletingLastPathComponent())
        try checkStale(bridge, root, original)
        let fresh = try selection(bridge, root)
        try fm.removeItem(at: source)
        try age(source.deletingLastPathComponent())
        XCTAssertEqual(bridge.recheckCleanup(fresh)?.valid_paths, [])
        let tree = try scan(bridge, root)
        let tile = try XCTUnwrap(tree.tiles.first { $0.path == fresh.path })
        XCTAssertEqual(tile.ai_verdict.recovery, "missing_source")
        XCTAssertFalse(tile.recommended(at: 0))
        XCTAssertTrue(tile.ai_verdict.canCompareCopy)
        XCTAssertEqual(bridge.evaluateFolderAI(path: fresh.path)?.recovery, "missing_source")
    }

    func testVirtualEnvironmentMarkerRevokesAnExistingPythonBuildSelection() throws {
        let root = fm.temporaryDirectory.resolvingSymlinksInPath().appendingPathComponent(UUID().uuidString)
        let module = root.appendingPathComponent("venv")
        let cache = module.appendingPathComponent("__pycache__")
        try fm.createDirectory(at: cache, withIntermediateDirectories: true)
        addTeardownBlock { try FileManager.default.removeItem(at: root) }
        let manifest = module.appendingPathComponent("pyproject.toml")
        let source = module.appendingPathComponent("module.py")
        let bytecode = cache.appendingPathComponent("module.pyc")
        try Data("[project]\nname = \"venv\"\n".utf8).write(to: manifest)
        try Data("print(42)".utf8).write(to: source)
        try Data(repeating: 17, count: 3 << 20).write(to: bytecode)
        for input in [manifest, source, bytecode, cache, module] { try age(input) }
        let bridge = RustBridge()
        let tree = try scan(bridge, module)
        let tile = try XCTUnwrap(tree.tiles.first { $0.name == cache.lastPathComponent })
        XCTAssertEqual(tile.ai_verdict.recovery, "project_build")
        XCTAssertTrue(tile.recommended(at: 0.65))
        let item = tile.candidate(threshold: 0.65)
        XCTAssertTrue(try XCTUnwrap(bridge.recheckCleanup(item)).authorizes(item))

        // Nothing inside the selected cache changed. Even a broken environment
        // marker outside it must prevent a stale source-based bulk move.
        let marker = module.appendingPathComponent("pyvenv.cfg")
        try fm.createSymbolicLink(atPath: marker.path, withDestinationPath: "missing")
        try age(module)
        XCTAssertEqual(bridge.recheckCleanup(item)?.valid_paths, [])
        let fresh = try scan(bridge, module)
        let reviewed = try XCTUnwrap(fresh.tiles.first { $0.path == item.path })
        XCTAssertFalse(reviewed.recommended(at: 0))
        XCTAssertEqual(reviewed.ai_verdict.recommended_action, "review")
        XCTAssertEqual(bridge.evaluateFolderAI(path: item.path)?.recommended_action, "review")
    }

    func testExplicitCopyCheckCatchesAnEditedBuildFromBeforeTheFirstScan() throws {
        let root = try project()
        let saved = root.appendingPathComponent("saved")
        try makeOutput(in: saved, byte: 11)
        let object = root.appendingPathComponent("target/release/lib.o")
        let handle = try FileHandle(forWritingTo: object)
        try handle.write(contentsOf: Data([88]))
        try handle.close()
        try age(object)
        let bridge = RustBridge()
        let tree = try scan(bridge, root)
        let tile = try XCTUnwrap(tree.tiles.first { $0.name == "target" })
        let item = tile.candidate(threshold: 0.65)
        XCTAssertEqual(tile.ai_verdict.recovery, "project_build")
        XCTAssertTrue(tile.ai_verdict.canCompareCopy)
        // This edit predates the scan, so the ordinary metadata check cannot distinguish it.
        XCTAssertTrue(tile.recommended(at: 0.65))
        let ordinary = try XCTUnwrap(bridge.recheckCleanup(item))
        XCTAssertTrue(ordinary.authorizes(item))
        XCTAssertNil(ordinary.copy_status)
        var checks = CopyChecks()
        let pending = checks.begin(item, reference: saved.path)
        let result = try XCTUnwrap(bridge.recheckCleanup(pending.request))
        checks.complete(pending, report: result)
        XCTAssertEqual(result.copy_status, "different")
        XCTAssertTrue(result.blocked_paths.first?.reason.contains("release/lib.o") == true)
        XCTAssertFalse(checks.selectable(item))
        XCTAssertFalse(checks.available(item.path))
        XCTAssertThrowsError(try checks.binding([item.path: item]))
    }

    func testSameNameSameSizeReplacementNeedsFreshConsent() throws {
        let root = try project()
        let bridge = RustBridge()
        let old = try selection(bridge, root)
        let target = root.appendingPathComponent("target")
        try fm.moveItem(at: target, to: root.appendingPathComponent("old-target"))
        try makeOutput(in: target, byte: 17)
        try checkStale(bridge, root, old)
    }

    func testInPlaceRewriteWithRestoredModificationDate() throws {
        let root = try project()
        let bridge = RustBridge()
        let old = try selection(bridge, root)
        let object = root.appendingPathComponent("target/release/lib.o")
        let handle = try FileHandle(forWritingTo: object)
        try handle.write(contentsOf: Data([23]))
        try handle.close()
        try age(object)
        try checkStale(bridge, root, old)
    }

    func testExtraRiskBehindSameManualReviewReason() throws {
        let root = try project()
        let bridge = RustBridge()
        let folder = root.appendingPathComponent("target/release")
        func add(_ name: String) throws {
            let path = folder.appendingPathComponent(name)
            try Data().write(to: path)
            try age(path)
            try age(folder)
        }
        try add("backup.bak")
        let old = try selection(bridge, root, review: true)
        try add("unexpected.sqlite")
        try checkStale(bridge, root, old)
    }

    func testLargeFileRoundTripDoesNotReuseOldConsent() throws {
        let root = try project()
        let bridge = RustBridge()
        let release = root.appendingPathComponent("target/release")
        let file = release.appendingPathComponent("lib.o")
        let backup = release.appendingPathComponent("data.backup")
        func read() throws -> CleanupCandidate {
            let tree = try scan(bridge, release)
            let tile = try XCTUnwrap(tree.tiles.first { $0.name == backup.lastPathComponent })
            return tile.candidate(threshold: 0.65)
        }
        // A lone object file outside a known cache is protected. Exercise a
        // reviewable file instead, including the large-file FFI callback.
        try fm.moveItem(at: file, to: backup)
        let old = try read()
        XCTAssertEqual(old.recommended_action, "review")
        XCTAssertEqual(bridge.recheckCleanup(old)?.valid_paths, [old.path])
        try Data(repeating: 1, count: 3 << 20).write(to: backup, options: .atomic)
        try age(backup)
        let refreshed = try read()
        XCTAssertNotEqual(old.change_token, refreshed.change_token)
        XCTAssertEqual(bridge.recheckCleanup(old)?.valid_paths, [])
        XCTAssertEqual(bridge.recheckCleanup(refreshed)?.valid_paths, [old.path])
    }

    // The basename feeds the classifier. Keep it fixed while varying the
    // contents. Each run already has its own disposable home.
    private func cacheFixture(in caches: URL, named name: String) throws -> URL {
        try fm.createDirectory(at: caches, withIntermediateDirectories: true)
        let root = caches.appendingPathComponent(name)
        try fm.createDirectory(at: root, withIntermediateDirectories: false)
        addTeardownBlock { try FileManager.default.removeItem(at: root) }
        return root
    }

    func testModelAbstentionBlocksBothBulkSelectorsEvenAtMinimumThreshold() throws {
        let env = ProcessInfo.processInfo.environment
        try XCTSkipUnless(env["BYTEWARD_TEST_HOME"] != nil && env["BYTEWARD_TEST_HOME"] == env["HOME"],
                          "Use the isolated decision validation runner")
        let home = try XCTUnwrap(env["BYTEWARD_TEST_HOME"])
        let caches = URL(fileURLWithPath: home).appendingPathComponent("Library/Caches")
        let control = try cacheFixture(in: caches, named: "org.test.ordinary")
        let uncertain = try cacheFixture(in: caches, named: "org.test.CCC4567D-A235-40FB-A2B7-EDB9A44CA1FF")
        for cache in [control, uncertain] { try makeOutput(in: cache, byte: 5) }
        let bridge = RustBridge()
        let tree = try scan(bridge, caches)
        let normal = try XCTUnwrap(tree.tiles.first { $0.path == control.path })
        let review = try XCTUnwrap(tree.tiles.first { $0.path == uncertain.path })
        XCTAssertEqual(normal.size_bytes, review.size_bytes)
        XCTAssertTrue(normal.recommended(at: 0.65))
        XCTAssertGreaterThan(review.ai_verdict.class_probabilities[3], 0.15)
        XCTAssertEqual(review.ai_verdict.recommended_action, "review")
        XCTAssertFalse(review.recommended(at: 0))
        let report = try XCTUnwrap(bridge.scanCacheRules(extraWorkspaceRoots: []))
        for selection in [report.defaultSelection, report.preset(includeRebuildable: true)] {
            XCTAssertTrue(selection.contains(control.path))
            XCTAssertFalse(selection.contains(uncertain.path))
        }
    }

    // Opt in only with a disposable HOME. A real journal and a persisted
    // snapshot are required here, with a separate deterministic Rust replay.
    func testRescanningInsideAReviewedTreeDoesNotRestoreBatchSelection() throws {
        let env = ProcessInfo.processInfo.environment
        try XCTSkipUnless(env["BYTEWARD_TEST_HOME"] != nil && env["BYTEWARD_TEST_HOME"] == env["HOME"],
                          "Use the isolated decision validation runner")
        let home = try XCTUnwrap(env["BYTEWARD_TEST_HOME"])
        let caches = URL(fileURLWithPath: home).appendingPathComponent("Library/Caches")
        let root = try cacheFixture(in: caches, named: "org.test.boundary")
        let bridge = RustBridge()
        let ordinary = root.appendingPathComponent("target-data")
        try makeOutput(in: ordinary, byte: 5)
        try age(root)
        let first = try scan(bridge, caches)
        let eligible = try XCTUnwrap(first.tiles.first { $0.path == root.path })
        XCTAssertTrue(eligible.recommended(at: 0.65))
        let before = eligible.candidate(threshold: 0.65)
        XCTAssertEqual(bridge.recheckCleanup(before)?.valid_paths, [root.path])

        for name in ["node_modules", "archive.bak", "history.sqlite", "Editor.app", ".env.local"] {
            let marked = root.appendingPathComponent(name)
            try fm.moveItem(at: ordinary, to: marked)
            try age(root)
            let report = try XCTUnwrap(bridge.scanCacheRules(extraWorkspaceRoots: []))
            let item = try XCTUnwrap(report.groups.flatMap(\.items).first { $0.path == root.path })
            XCTAssertEqual(item.size_bytes, eligible.size_bytes, name)
            XCTAssertFalse(item.canBulkSelect, name)
            XCTAssertFalse(report.defaultSelection.contains(root.path), name)
            XCTAssertFalse(report.preset(includeRebuildable: true).contains(root.path), name)
            XCTAssertEqual(bridge.recheckCleanup(before)?.valid_paths, [], name)
            let inside = try scan(bridge, marked)
            let child = try XCTUnwrap(inside.tiles.first { $0.name == "release" })
            XCTAssertFalse(child.recommended(at: 0), name)
            XCTAssertEqual(child.ai_verdict.hard_protected, name == ".env.local", name)
            XCTAssertEqual(child.isCheckable, name != ".env.local", name)
            let standalone = try XCTUnwrap(bridge.evaluateFolderAI(path: child.path))
            XCTAssertEqual(standalone.recommended_action, child.ai_verdict.recommended_action, name)
            XCTAssertEqual(standalone.hard_protected, child.ai_verdict.hard_protected, name)
            try fm.moveItem(at: marked, to: ordinary)
            try age(root)
        }
        let restored = try XCTUnwrap(bridge.scanCacheRules(extraWorkspaceRoots: []))
        XCTAssertTrue(restored.defaultSelection.contains(root.path))
    }

    func testParentWarningCannotTurnProtectedSourcesIntoAManualSelection() throws {
        let bridge = RustBridge()
        let root = try project()
        for name in ["node_modules", "archive.bak", "data.sqlite", "Viewer.app", "task.download"] {
            let parent = root.appendingPathComponent(".cache").appendingPathComponent(name)
            let source = parent.appendingPathComponent("original")
            try fm.createDirectory(at: source, withIntermediateDirectories: true)
            let program = source.appendingPathComponent("main.swift")
            try Data("print(1)".utf8).write(to: program)
            let cache = source.appendingPathComponent("items.cache")
            try Data(repeating: 0, count: 256 << 10).write(to: cache)
            for item in [program, cache, source, parent] { try age(item) }
            let tree = try scan(bridge, parent)
            let child = try XCTUnwrap(tree.tiles.first { $0.name == "original" }, name)
            // Foundation can shorten /private/var to /var. Rust returns realpath(3).
            XCTAssertEqual(URL(fileURLWithPath: child.path).resolvingSymlinksInPath(),
                           source.resolvingSymlinksInPath(), name)
            XCTAssertEqual(child.ai_verdict.recommended_action, "keep", name)
            XCTAssertFalse(child.isCheckable, name)
            XCTAssertFalse(child.recommended(at: 0), name)
            let current = try XCTUnwrap(bridge.evaluateFolderAI(path: source.path))
            XCTAssertFalse(current.allowsManualSelection, name)
            XCTAssertEqual(bridge.recheckCleanup(child.candidate(threshold: 0))?.valid_paths, [], name)
        }
    }

    func testLiveJournalAndImmediateRuleRevalidation() throws {
        let env = ProcessInfo.processInfo.environment
        try XCTSkipUnless(env["BYTEWARD_TEST_HOME"] != nil, "Use the isolated decision validation runner")
        let home = try XCTUnwrap(env["BYTEWARD_TEST_HOME"])
        guard !home.isEmpty, home == env["HOME"] else {
            return XCTFail("The live test requires an isolated HOME")
        }
        let bridge = RustBridge()
        let root = try project()
        for index in 0..<270 {
            let directory = root.appendingPathComponent("other/\(index)")
            try fm.createDirectory(at: directory, withIntermediateDirectories: true)
            try Data([1]).write(to: directory.appendingPathComponent("tiny.tmp"))
        }
        let selected = try selection(bridge, root)
        let target = root.appendingPathComponent("target")
        func rules() throws -> CacheRulesScanReport {
            try XCTUnwrap(bridge.scanCacheRules(extraWorkspaceRoots: [root.path]))
        }
        func cachedScan(afterChange: Bool) throws -> TreemapTile {
            let end = Date().addingTimeInterval(15)
            repeat {
                // Snapshot writes and FSEvents delivery are asynchronous.
                Thread.sleep(forTimeInterval: 0.2)
                let tree = try scan(bridge, root, force: false)
                let tile = try XCTUnwrap(tree.tiles.first { $0.path == selected.path })
                let hasBuildHint = tile.ai_verdict.recovery == "project_build"
                if tree.is_from_cache && hasBuildHint != afterChange { return tile }
            } while Date() < end
            throw NSError(domain: "Timed out waiting for FSEvents replay, changed=\(afterChange)", code: 1)
        }
        let warm = try cachedScan(afterChange: false)
        XCTAssertEqual(warm.ai_verdict.change_token, selected.change_token)
        let original = try rules()
        XCTAssertEqual(original.total_matched_items, original.groups.reduce(0) { $0 + $1.items.count })
        XCTAssertTrue(original.defaultSelection.isSubset(of: original.preset(includeRebuildable: true)))
        XCTAssertTrue(original.defaultSelection.contains(selected.path))
        XCTAssertTrue(original.preset(includeRebuildable: true).contains(selected.path))
        XCTAssertFalse(original.preset(includeRebuildable: false).contains(selected.path))
        XCTAssertTrue(warm.isCheckable)
        XCTAssertTrue(warm.recommended(at: 0.65))
        let candidate = try XCTUnwrap(original.candidates(for: [selected.path])[selected.path])
        XCTAssertEqual(bridge.recheckCleanup(candidate)?.valid_paths, [selected.path])
        let release = target.appendingPathComponent("release")
        let backup = release.appendingPathComponent("only.bak.3")
        try Data().write(to: backup)
        try age(backup)
        try age(release)
        // No wait or refresh before asking the live engine to use the old arena.
        let changed = try rules()
        let row = try XCTUnwrap(changed.groups.flatMap(\.items).first { $0.path == selected.path })
        XCTAssertFalse(changed.preset(includeRebuildable: true).contains(selected.path))
        XCTAssertFalse(changed.defaultSelection.contains(selected.path))
        XCTAssertFalse(row.canBulkSelect)
        XCTAssertEqual(row.ai_verdict.recommended_action, "review")
        XCTAssertEqual(bridge.evaluateFolderAI(path: selected.path)?.recommended_action, "review")
        XCTAssertEqual(bridge.recheckCleanup(selected)?.valid_paths, [])
        XCTAssertEqual(bridge.recheckCleanup(candidate)?.valid_paths, [])
        let replayed = try cachedScan(afterChange: true)
        XCTAssertFalse(replayed.recommended(at: 0.5))
        XCTAssertEqual(replayed.size_bytes, selected.size_bytes)
        XCTAssertTrue(fm.fileExists(atPath: backup.path))
    }

    func testBatchOnlyMovesCurrentConfirmedPathsAndAccountsForSuccess() throws {
        let bridge = RustBridge()
        let changed = try project()
        let stable = try project()
        let stale = try selection(bridge, changed)
        let confirmed = try selection(bridge, stable)
        // This edit is outside the chosen directory. Only the project's
        // activity changes, so metadata equality alone cannot authorize a move.
        let source = changed.appendingPathComponent("src")
        try Data("fn main() {}".utf8).write(to: source.appendingPathComponent("lib.rs"))
        try age(source)

        let valid = try XCTUnwrap(bridge.recheckCleanup(confirmed))
        let invalid = try XCTUnwrap(bridge.recheckCleanup(stale))
        XCTAssertEqual(invalid.blocked_paths.map(\.path), [stale.path])
        var batch = CleanupBatchResult()
        for (item, check, running) in [
            (stale, invalid, false), (stale, valid, false),
            (confirmed, valid, true), (confirmed, nil, false)
        ] as [(CleanupCandidate, CleanupValidationReport?, Bool)] {
            batch.apply(item, check: check, running: running) { _ in
                XCTFail("The move must not be attempted")
            }
        }
        batch.apply(confirmed, check: valid, running: false) { _ in
            throw CocoaError(.fileWriteNoPermission)
        }
        XCTAssertTrue(batch.trashed.isEmpty)
        XCTAssertEqual(batch.freedBytes, 0)
        XCTAssertEqual(batch.skipped, 5)
        let holding = stable.appendingPathComponent("holding")
        batch.apply(confirmed, check: valid, running: false) { url in
            try fm.moveItem(at: url, to: holding)
        }
        XCTAssertEqual(batch.trashed, [confirmed.path])
        XCTAssertEqual(batch.freedBytes, confirmed.size_bytes)
        XCTAssertEqual(batch.skipped, 5)
        XCTAssertTrue(fm.fileExists(atPath: stale.path))
        XCTAssertTrue(fm.fileExists(atPath: holding.appendingPathComponent("release/lib.o").path))
    }

    func testRunningAppPathBoundaries() {
        let running = RunningApplications(identifiers: ["com.google.Chrome", "org.mozilla.firefox"])
        XCTAssertTrue(running.owns("/home/library/caches/google/chrome/Default"))
        XCTAssertTrue(running.owns("/home/Library/Caches/Mozilla"))
        XCTAssertTrue(running.owns("/home/Library/Caches/Google"))
        XCTAssertFalse(running.owns("/home/Library/Caches/Google/Chrome-old"))
        XCTAssertFalse(running.owns("/home/Library/Caches/Google/Other"))
        XCTAssertFalse(running.owns("/home/Library/Caches/Google/Other/Library"))
        XCTAssertTrue(running.owns("/home/Library/Caches/Google/Chrome/"))
        XCTAssertFalse(running.owns("/home/projects/Google/Chrome"))
    }
}

extension SelectionIntegrityTests {
    /// Two independently written directory trees, including a zero-length
    /// file and an empty directory. Never install or run package scripts.
    private func installation(_ bridge: RustBridge) throws -> (URL, URL, TreemapTile) {
        let root = try project()
        let source = root.appendingPathComponent("node_modules")
        let copy = root.appendingPathComponent("saved/clean")
        for input in ["package.json", "package-lock.json"] {
            let file = root.appendingPathComponent(input)
            try Data("{}".utf8).write(to: file)
            try age(file)
        }
        for folder in [source, copy] {
            let library = folder.appendingPathComponent("table")
            let empty = library.appendingPathComponent("empty")
            try fm.createDirectory(at: empty, withIntermediateDirectories: true)
            for name in ["table/package.json", ".package-lock.json", "table/index.js", "table/zero"] {
                let leaf = folder.appendingPathComponent(name)
                let bytes = name.hasSuffix(".js") ? Data(repeating: 120, count: (2 << 20) + 17)
                    : (name.hasSuffix("zero") ? Data() : Data("{}".utf8))
                try bytes.write(to: leaf)
                try age(leaf)
            }
            for url in [empty, library, folder] { try age(url) }
        }
        let tree = try scan(bridge, root)
        let tile = try XCTUnwrap(tree.tiles.first { $0.name == "node_modules" })
        XCTAssertTrue(tile.isCheckable)
        XCTAssertTrue(tile.ai_verdict.canCompareCopy)
        XCTAssertEqual(tile.ai_verdict.recovery, "installed_dependency")
        XCTAssertEqual(tile.verdict, .review)
        XCTAssertFalse(tile.recommended(at: 0))
        return (root, copy, tile)
    }

    func testInstallerCommandLinksKeepTheHintButBlockSelectionPresetsAndComparison() throws {
        let bridge = RustBridge()
        let (root, copy, tile) = try installation(bridge)
        let previous = tile.candidate(threshold: 0.65)
        let modules = root.appendingPathComponent("node_modules")
        let commands = modules.appendingPathComponent(".bin")
        try fm.createDirectory(at: commands, withIntermediateDirectories: false)
        try fm.createSymbolicLink(atPath: commands.appendingPathComponent("table").path,
                                  withDestinationPath: "../table/index.js")
        try age(commands)
        try age(modules)
        let tree = try scan(bridge, root)
        let linked = try XCTUnwrap(tree.tiles.first { $0.path == tile.path })
        XCTAssertEqual(linked.ai_verdict.recovery, "installed_with_links")
        XCTAssertEqual(linked.ai_verdict.recommended_action, "rebuildable_clean")
        XCTAssertEqual(linked.verdict, .review)
        XCTAssertTrue(linked.isCheckable)
        XCTAssertFalse(linked.recommended(at: 0))
        XCTAssertFalse(linked.ai_verdict.canCompareCopy)
        XCTAssertFalse(linked.ai_verdict.reasons.isEmpty)
        XCTAssertEqual(bridge.recheckCleanup(previous)?.valid_paths, [])
        var manual = linked.candidate(threshold: 0.65)
        XCTAssertEqual(bridge.recheckCleanup(manual)?.valid_paths, [linked.path])
        manual.reference_path = CopyChecks.localPath(copy.path)
        XCTAssertEqual(bridge.recheckCleanup(manual)?.copy_status, "blocked")
    }

    func testMatchedCopyIsRequiredAgainAndAChangedLastByteBlocksTheMove() throws {
        let bridge = RustBridge()
        let (_, copy, tile) = try installation(bridge)
        let selected = tile.candidate(threshold: 0.65)
        var checks = CopyChecks()
        let check = checks.begin(selected, reference: copy.path)
        XCTAssertEqual(checks.status(for: selected), .checking)
        XCTAssertFalse(checks.selectable(selected))
        XCTAssertThrowsError(try checks.binding([tile.path: selected]))
        let preview = try XCTUnwrap(bridge.recheckCleanup(check.request))
        XCTAssertEqual(preview.copy_status, "matched")
        XCTAssertEqual(preview.valid_paths, [tile.path])
        checks.complete(check, report: preview)
        XCTAssertEqual(checks.status(for: selected), .matched)
        XCTAssertTrue(checks.selectable(selected))
        XCTAssertFalse(checks.available(tile.path))
        // Cross-view manual confirmation uses the same evidence even when
        // the treemap was given a different threshold.
        let pending = try checks.binding([tile.path: tile.candidate(threshold: 0.50)])
        XCTAssertEqual(pending.copyCount, 1)
        let confirmed = try XCTUnwrap(try checks.binding(pending)[tile.path])
        XCTAssertEqual(confirmed.reference_path, check.reference)
        let file = copy.appendingPathComponent("table/index.js")
        let handle = try FileHandle(forWritingTo: file)
        try handle.seek(toOffset: (2 << 20) + 16)
        try handle.write(contentsOf: Data([1]))
        try handle.close()
        try age(file)
        let mismatch = try XCTUnwrap(bridge.recheckCleanup(confirmed))
        XCTAssertEqual(mismatch.copy_status, "different")
        let reason = try XCTUnwrap(mismatch.blocked_paths.first?.reason)
        XCTAssertTrue(reason.contains("文件内容不同"))
        XCTAssertTrue(reason.contains("table/index.js"))
        XCTAssertFalse(reason.contains(copy.path))
        XCTAssertFalse(reason.contains(tile.path))
        XCTAssertTrue(mismatch.valid_paths.isEmpty)
        XCTAssertEqual(mismatch.estimated_freed_bytes, 0)
        var batch = CleanupBatchResult()
        batch.apply(confirmed, check: mismatch, running: false) { _ in XCTFail("unexpected move") }
        XCTAssertEqual(batch.skipped, 1)
        try fm.moveItem(at: copy, to: copy.deletingLastPathComponent().appendingPathComponent("moved"))
        XCTAssertEqual(bridge.recheckCleanup(confirmed)?.copy_status, "blocked")
        // An ordinary recheck with no comparison does not inspect that copy.
        XCTAssertEqual(bridge.recheckCleanup(selected)?.valid_paths, [tile.path])
        XCTAssertNil(bridge.recheckCleanup(selected)?.copy_status)
    }

    func testMoveRequiresTheExactRequestedKindOfRecheck() throws {
        let bridge = RustBridge()
        let (root, copy, tile) = try installation(bridge)
        let plain = tile.candidate(threshold: 0.65)
        var checks = CopyChecks()
        let item = checks.begin(plain, reference: copy.path).request
        let valid = try XCTUnwrap(bridge.recheckCleanup(item))
        let ordinary = try XCTUnwrap(bridge.recheckCleanup(plain))
        XCTAssertTrue(valid.authorizes(item))
        XCTAssertTrue(ordinary.authorizes(plain))
        var batch = CleanupBatchResult()
        for status in [nil, "different", "blocked", "unknown"] as [String?] {
            var report = valid
            report.copy_status = status
            batch.apply(item, check: report, running: false) { _ in XCTFail("missing copy check") }
        }
        batch.apply(plain, check: valid, running: false) { _ in XCTFail("wrong request") }
        batch.apply(item, check: ordinary, running: false) { _ in XCTFail("lost reference") }
        let inflated = CleanupValidationReport(valid_paths: [item.path], blocked_paths: [],
                                               estimated_freed_bytes: item.size_bytes + 1, copy_status: "matched")
        batch.apply(item, check: inflated, running: false) { _ in XCTFail("inflated estimate") }
        XCTAssertTrue(batch.trashed.isEmpty)
        XCTAssertEqual(batch.skipped, 7)
        XCTAssertEqual(batch.freedBytes, 0)
        let holding = root.appendingPathComponent("holding")
        batch.apply(item, check: valid, running: false) { url in try fm.moveItem(at: url, to: holding) }
        XCTAssertEqual(batch.trashed, [item.path])
        XCTAssertEqual(batch.freedBytes, item.size_bytes)
        XCTAssertTrue(fm.fileExists(atPath: copy.appendingPathComponent("table/index.js").path))
    }

    func testNeverBindAStaleResultOrMoveAnyPartOfTheIndependentCopy() throws {
        let bridge = RustBridge()
        let (_, copy, tile) = try installation(bridge)
        let item = tile.candidate(threshold: 0.65)
        var checks = CopyChecks()
        let initial = checks.begin(item, reference: copy.path)
        let matched = try XCTUnwrap(bridge.recheckCleanup(initial.request))
        let other = checks.begin(item, reference: copy.path)
        checks.complete(initial, report: matched)
        XCTAssertEqual(checks.status(for: item), .checking)
        checks.complete(other, report: bridge.recheckCleanup(item))
        XCTAssertFalse(checks.selectable(item)) // plain validation lacks explicit content evidence
        let current = checks.begin(item, reference: copy.path)
        checks.complete(current, report: matched)
        let confirmed = try checks.binding([tile.path: item])
        for path in [current.reference, current.reference + "/table", current.reference.uppercased(),
                     (current.reference as NSString).deletingLastPathComponent, tile.path + "/table",
                     (tile.path as NSString).deletingLastPathComponent] {
            let conflict = CleanupCandidate(path: path, bytes: item.size_bytes, modified: item.latest_mtime,
                                            verdict: tile.ai_verdict, threshold: 0.65)
            XCTAssertThrowsError(try checks.binding([tile.path: item, path: conflict]), path)
            XCTAssertFalse(checks.available(path))
        }
        XCTAssertTrue(checks.available(tile.path + "-retained"))
        XCTAssertTrue(checks.available(current.reference + "-other"))
        XCTAssertTrue(CopyChecks.overlap("/tmp/é", "/private/tmp/e\u{301}/a"))
        XCTAssertTrue(CopyChecks.overlap("/System/Volumes/Data/Users/demo/log", "/Users/demo"))
        checks.clear(tile.path)
        checks.complete(current, report: matched)
        XCTAssertNil(checks.status(for: item))
        XCTAssertThrowsError(try checks.binding(confirmed))
        XCTAssertNil(try checks.binding([tile.path: item])[tile.path]?.reference_path)
    }

    func testRefuseOverlappingLinkedOrIncompleteCopies() throws {
        let bridge = RustBridge()
        let (root, copy, tile) = try installation(bridge)
        var item = tile.candidate(threshold: 0.65)
        func status(_ url: URL) -> String? {
            item.reference_path = CopyChecks.localPath(url.path)
            let result = bridge.recheckCleanup(item)
            XCTAssertEqual(result?.valid_paths, [])
            return result?.copy_status
        }
        XCTAssertEqual(status(root), "blocked")
        XCTAssertEqual(status(URL(fileURLWithPath: tile.path)), "blocked")
        let link = root.appendingPathComponent("alias")
        try fm.createSymbolicLink(at: link, withDestinationURL: copy)
        XCTAssertEqual(status(link), "blocked")
        let extra = copy.appendingPathComponent("extra")
        try fm.createDirectory(at: extra, withIntermediateDirectories: false)
        XCTAssertEqual(status(copy), "different")
        try fm.removeItem(at: extra)
        let secret = copy.appendingPathComponent(".env.local")
        try Data().write(to: secret)
        XCTAssertEqual(status(copy), "blocked")
        try fm.removeItem(at: secret)
        let leaf = copy.appendingPathComponent("table/index.js")
        let original = URL(fileURLWithPath: tile.path).appendingPathComponent("table/index.js")
        try fm.removeItem(at: leaf)
        XCTAssertEqual(status(copy), "different")
        try fm.createSymbolicLink(at: leaf, withDestinationURL: original)
        XCTAssertEqual(status(copy), "blocked")
        try fm.removeItem(at: leaf)
        try fm.linkItem(at: original, to: leaf)
        XCTAssertEqual(status(copy), "blocked")
    }

    func testProjectLockReplacementInvalidatesEvenAMatchingDependencyCopy() throws {
        let bridge = RustBridge()
        let (root, copy, tile) = try installation(bridge)
        let item = tile.candidate(threshold: 0.65)
        var checks = CopyChecks()
        let check = checks.begin(item, reference: copy.path)
        let preview = try XCTUnwrap(bridge.recheckCleanup(check.request))
        checks.complete(check, report: preview)
        XCTAssertEqual(preview.copy_status, "matched")
        let lock = root.appendingPathComponent("package-lock.json")
        try Data("[]".utf8).write(to: lock, options: .atomic)
        try age(lock)
        let updated = try XCTUnwrap(try scan(bridge, root).tiles.first { $0.name == "node_modules" })
        XCTAssertEqual(updated.size_bytes, item.size_bytes)
        XCTAssertEqual(updated.latest_mtime, item.latest_mtime)
        XCTAssertEqual(updated.ai_verdict.recovery, tile.ai_verdict.recovery)
        XCTAssertNotEqual(updated.ai_verdict.change_token, item.change_token)
        XCTAssertFalse(checks.selectable(updated.candidate(threshold: 0.65)))
        XCTAssertEqual(bridge.recheckCleanup(item)?.valid_paths, [])
        XCTAssertEqual(bridge.recheckCleanup(check.request)?.copy_status, "blocked")
    }

    func testBothPresetsExcludeIntactInstallationsEvenWithHighConfidence() throws {
        let env = ProcessInfo.processInfo.environment
        try XCTSkipUnless(env["BYTEWARD_TEST_HOME"] != nil && env["BYTEWARD_TEST_HOME"] == env["HOME"],
                          "Use the isolated decision validation runner")
        let bridge = RustBridge()
        let (root, copy, tile) = try installation(bridge)
        let report = try XCTUnwrap(bridge.scanCacheRules(extraWorkspaceRoots: [root.path]))
        let row = try XCTUnwrap(report.groups.flatMap(\.items).first { $0.path == tile.path })
        XCTAssertTrue(row.is_directory)
        XCTAssertTrue(row.ai_verdict.canCompareCopy)
        XCTAssertTrue(row.isCheckable)
        XCTAssertEqual(row.ai_verdict.change_token, tile.ai_verdict.change_token)
        XCTAssertFalse(row.canBulkSelect)
        XCTAssertFalse(report.defaultSelection.contains(tile.path))
        XCTAssertFalse(report.preset(includeRebuildable: false).contains(tile.path))
        XCTAssertFalse(report.preset(includeRebuildable: true).contains(tile.path))
        var checks = CopyChecks()
        let check = checks.begin(row.candidate, reference: copy.path)
        checks.complete(check, report: bridge.recheckCleanup(check.request))
        let individual = report.candidates(for: [row.path])
        let bound = try checks.binding(individual)
        XCTAssertEqual(bound[row.path]?.reference_path, check.reference)
        XCTAssertFalse(report.preset(includeRebuildable: true).contains(tile.path))
    }
}

extension SelectionIntegrityTests {
    func testAddingFinderMetadataPreventsAStoredSelectionOrPlainCopyFromAuthorizingAMove() throws {
        let bridge = RustBridge()
        let root = try project()
        let item = try selection(bridge, root)
        let file = root.appendingPathComponent("target/release/lib.o")
        let data = Data("mock, no user tags".utf8)
        let rc = data.withUnsafeBytes { bytes in
            setxattr(file.path, "com.apple.metadata:_kMDItemUserTags", bytes.baseAddress, bytes.count, 0, 0)
        }
        XCTAssertEqual(rc, 0)
        try age(file)
        XCTAssertTrue(bridge.recheckCleanup(item)?.valid_paths.isEmpty == true)
        let tree = try scan(bridge, root)
        let tile = try XCTUnwrap(tree.tiles.first { $0.path == item.path })
        XCTAssertEqual(tile.ai_verdict.recovery, "extra_data")
        XCTAssertEqual(tile.size_bytes, item.size_bytes)
        XCTAssertFalse(tile.ai_verdict.canCompareCopy)
        XCTAssertFalse(tile.recommended(at: 0))
        var request = tile.candidate(threshold: 0.65)
        let saved = root.appendingPathComponent("backup")
        try makeOutput(in: saved, byte: 11)
        request.reference_path = CopyChecks.localPath(saved.path)
        XCTAssertEqual(bridge.recheckCleanup(request)?.copy_status, "blocked")
    }

    func testNewLinksPipesAndBackupFoldersInvalidateAnEqualSizeSelection() throws {
        let bridge = RustBridge()
        let root = try project()
        let folder = root.appendingPathComponent("target/release")
        for name in ["ref", "pipe", "work.bak"] {
            let selected = try selection(bridge, root)
            let extra = folder.appendingPathComponent(name)
            switch name {
            case "ref": try fm.createSymbolicLink(at: extra, withDestinationURL: root)
            case "pipe": XCTAssertEqual(mkfifo(extra.path, 0o600), 0)
            default: try fm.createDirectory(at: extra, withIntermediateDirectories: false)
            }
            let timestamp = timespec(tv_sec: Int(old.timeIntervalSince1970), tv_nsec: 0)
            XCTAssertEqual(utimensat(AT_FDCWD, extra.path, [timestamp, timestamp], AT_SYMLINK_NOFOLLOW), 0)
            try age(folder)
            let tree = try scan(bridge, root)
            let tile = try XCTUnwrap(tree.tiles.first { $0.path == selected.path })
            XCTAssertEqual(tile.latest_mtime, selected.latest_mtime)
            XCTAssertEqual(tile.size_bytes, selected.size_bytes)
            XCTAssertFalse(tile.recommended(at: 0))
            XCTAssertFalse(tile.ai_verdict.canCompareCopy)
            XCTAssertEqual(tile.isCheckable, name != "pipe")
            XCTAssertEqual(bridge.recheckCleanup(selected)?.valid_paths, [])
            try fm.removeItem(at: extra)
            try age(folder)
        }
    }

    func testLockedChildAndLockedRootAreProtectedEvenWhenAFileIsTheOnlyChange() throws {
        let bridge = RustBridge()
        let root = try project()
        let item = try selection(bridge, root)
        for locked in [root.appendingPathComponent("target/release/lib.o"), root.appendingPathComponent("target")] {
            XCTAssertEqual(chflags(locked.path, UInt32(UF_IMMUTABLE)), 0)
            defer { XCTAssertEqual(chflags(locked.path, 0), 0) }
            let tree = try scan(bridge, root)
            let tile = try XCTUnwrap(tree.tiles.first { $0.path == item.path })
            XCTAssertFalse(tile.isCheckable)
            XCTAssertEqual(tile.ai_verdict.safety_tier, "protected")
            XCTAssertEqual(bridge.recheckCleanup(item)?.valid_paths, [])
        }
    }

    func testCompensatingScopeForSharedBlocksDoesNotWaiveByteChecks() throws {
        let bridge = RustBridge()
        let root = try project()
        let tree = try scan(bridge, root)
        let tile = try XCTUnwrap(tree.tiles.first { $0.name == "target" })
        let scoped = CleanupCandidate(path: tile.path, bytes: tile.size_bytes - 4096, modified: tile.latest_mtime,
                                      verdict: tile.ai_verdict, threshold: 0.65, shared: 4096)
        let matched = try XCTUnwrap(bridge.recheckCleanup(scoped))
        XCTAssertEqual(matched.valid_paths, [tile.path])
        XCTAssertEqual(matched.estimated_freed_bytes, scoped.size_bytes)
        let wrong = CleanupCandidate(path: tile.path, bytes: tile.size_bytes - 4096, modified: tile.latest_mtime,
                                     verdict: tile.ai_verdict, threshold: 0.65, shared: 4095)
        XCTAssertEqual(bridge.recheckCleanup(wrong)?.valid_paths, [])
        let invalid = CleanupCandidate(path: tile.path, bytes: UInt64.max, modified: tile.latest_mtime,
                                       verdict: tile.ai_verdict, threshold: 0.65, shared: 1)
        XCTAssertEqual(bridge.recheckCleanup(invalid)?.valid_paths, [])
    }
}

extension SelectionIntegrityTests {
    @MainActor
    func testProjectBuildDefaultsAndOptionalCopyAcrossBothViews() async throws {
        let env = ProcessInfo.processInfo.environment
        try XCTSkipUnless(env["BYTEWARD_TEST_HOME"] != nil && env["BYTEWARD_TEST_HOME"] == env["HOME"],
                          "Use the isolated decision validation runner")
        let home = try XCTUnwrap(env["BYTEWARD_TEST_HOME"])
        let projects = URL(fileURLWithPath: home).appendingPathComponent("Projects")
        try fm.createDirectory(at: projects, withIntermediateDirectories: true)
        let root = try project(in: projects)
        let saved = root.appendingPathComponent("saved")
        try makeOutput(in: saved, byte: 11)
        let bridge = RustBridge()
        let tree = try scan(bridge, root)
        let tile = try XCTUnwrap(tree.tiles.first { $0.name == "target" })
        let store = AppStore.shared
        let previous = (store.cacheReport, store.treemapResponse, store.selectedCachePaths, store.checkedTreemapItems)
        defer {
            store.clearCopyCheck(tile.path)
            (store.cacheReport, store.treemapResponse, store.selectedCachePaths, store.checkedTreemapItems) = previous
        }
        // Never scan configured user directories from a test.
        guard store.extraWorkspaceRoots.isEmpty else { return XCTFail("Expected isolated workspace settings") }
        func rescan() async throws {
            store.runCacheRulesScan()
            let deadline = Date().addingTimeInterval(15)
            while store.isScanningCaches && Date() < deadline {
                try await Task.sleep(for: .milliseconds(10))
            }
            XCTAssertFalse(store.isScanningCaches)
        }
        store.treemapResponse = tree
        store.checkedTreemapItems = [:]
        try await rescan()
        let report = try XCTUnwrap(store.cacheReport)
        let group = try XCTUnwrap(report.groups.first { $0.items.contains { $0.path == tile.path } })
        let item = try XCTUnwrap(group.items.first { $0.path == tile.path })
        XCTAssertEqual(group.safety_tier, "recreate_cost")
        XCTAssertTrue(item.canBulkSelect && item.default_selected && item.ai_verdict.canCompareCopy)
        XCTAssertTrue(store.selectedCachePaths.contains(tile.path))
        XCTAssertTrue(group.togglingGroup(in: []).contains(tile.path))
        store.selectCachePreset(includeRebuildable: false)
        XCTAssertFalse(store.selectedCachePaths.contains(tile.path))
        store.selectCachePreset(includeRebuildable: true)
        store.checkRecommendedTiles()
        XCTAssertTrue(store.selectedCachePaths.contains(tile.path))
        let fromTree = try XCTUnwrap(store.checkedTreemapItems[tile.path])
        let plain = store.prepareCleanup(report.candidates(for: [tile.path]))
        XCTAssertEqual(plain.unverifiedBuildCount, 1)
        XCTAssertEqual(plain.copyCount, 0)
        XCTAssertTrue(try XCTUnwrap(bridge.recheckCleanup(fromTree)).authorizes(fromTree))
        var altered = tile.ai_verdict
        altered.recovery = "installed_dependency"
        let wrongEvidence = CleanupCandidate(path: tile.path, bytes: tile.size_bytes, modified: tile.latest_mtime,
                                             verdict: altered, threshold: 0.65, shared: tile.shared_clone_bytes)
        XCTAssertEqual(bridge.recheckCleanup(wrongEvidence)?.valid_paths, [])

        let check = try XCTUnwrap(store.checkCopy(for: item.candidate, against: saved))
        XCTAssertFalse(store.selectedCachePaths.contains(tile.path))
        XCTAssertNil(store.checkedTreemapItems[tile.path])
        await check.value
        XCTAssertEqual(store.copyChecks.status(for: fromTree), .matched)
        try await rescan()
        XCTAssertFalse(store.selectedCachePaths.contains(tile.path))
        store.selectCachePreset(includeRebuildable: true)
        store.checkRecommendedTiles()
        XCTAssertFalse(store.selectedCachePaths.contains(tile.path))
        XCTAssertNil(store.checkedTreemapItems[tile.path])
        XCTAssertFalse(group.togglingGroup(in: [], excluding: store.copyChecks).contains(tile.path))
        store.toggleChecked(tile)
        let bound = store.prepareCleanup(store.checkedTreemapItems)
        XCTAssertEqual(bound.unverifiedBuildCount, 0)
        XCTAssertEqual(bound.copyCount, 1)
        let confirmed = try XCTUnwrap(bound[tile.path])
        XCTAssertTrue(try XCTUnwrap(bridge.recheckCleanup(confirmed)).authorizes(confirmed))
        try makeOutput(in: saved, byte: 12)
        XCTAssertEqual(bridge.recheckCleanup(confirmed)?.copy_status, "different")
        store.clearCopyCheck(tile.path)
        XCTAssertNil(store.checkedTreemapItems[tile.path])
        XCTAssertThrowsError(try store.copyChecks.binding(bound))
        store.checkRecommendedTiles()
        XCTAssertEqual(store.checkedTreemapItems.unverifiedBuildCount, 1)
    }

    @MainActor
    func testStoreProtectsACopyThatWasAlreadySelectedInBothViews() async throws {
        let env = ProcessInfo.processInfo.environment
        try XCTSkipUnless(env["BYTEWARD_TEST_HOME"] != nil && env["BYTEWARD_TEST_HOME"] == env["HOME"],
                          "Use the isolated decision validation runner")
        let home = try XCTUnwrap(env["BYTEWARD_TEST_HOME"])
        let logs = URL(fileURLWithPath: home).appendingPathComponent("Library/Logs")
        let original = logs.appendingPathComponent(UUID().uuidString)
        try makeOutput(in: original, byte: 11)
        addTeardownBlock { try FileManager.default.removeItem(at: original) }

        // Use an actual bulk-eligible application cache as the reference.
        let caches = URL(fileURLWithPath: home).appendingPathComponent("Library/Caches")
        let saved = try cacheFixture(in: caches, named: "org.test.reference")
        try makeOutput(in: saved, byte: 11)
        let bridge = RustBridge()
        let sourceTree = try scan(bridge, logs)
        let source = try XCTUnwrap(sourceTree.tiles.first { $0.path == original.path })
        XCTAssertEqual(source.ai_verdict.recovery, "log")
        let referenceTree = try scan(bridge, caches)
        let ref = try XCTUnwrap(referenceTree.tiles.first { $0.path == saved.path })
        XCTAssertTrue(ref.recommended(at: 0.65))
        let report = try XCTUnwrap(bridge.scanCacheRules(extraWorkspaceRoots: []))
        XCTAssertTrue(report.defaultSelection.contains(ref.path))
        XCTAssertFalse(report.defaultSelection.contains(original.path))

        let store = AppStore.shared
        let previousReport = store.cacheReport
        let previousTree = store.treemapResponse
        let previousCache = store.selectedCachePaths
        let previousTiles = store.checkedTreemapItems
        defer {
            store.clearCopyCheck(original.path)
            store.cacheReport = previousReport
            store.treemapResponse = previousTree
            store.selectedCachePaths = previousCache
            store.checkedTreemapItems = previousTiles
        }
        store.cacheReport = report
        store.treemapResponse = referenceTree
        store.checkedTreemapItems = [:]
        store.toggleChecked(ref)
        store.toggleChecked(source)
        store.selectedCachePaths = report.defaultSelection.union([original.path])
        XCTAssertEqual(Set(store.checkedTreemapItems.keys), [original.path, ref.path])
        let item = source.candidate(threshold: store.aiConfidenceThreshold)
        let reference = URL(fileURLWithPath: ref.path)
        let task = try XCTUnwrap(store.checkCopy(for: item, against: reference))
        XCTAssertNil(store.checkCopy(for: item, against: reference))
        XCTAssertTrue(store.checkedTreemapItems.isEmpty)
        XCTAssertTrue(store.selectedCachePaths.isDisjoint(with: [original.path, ref.path]))
        await task.value
        XCTAssertEqual(store.copyChecks.status(for: item), .matched)
        store.selectCachePreset(includeRebuildable: true)
        store.checkRecommendedTiles()
        XCTAssertTrue(store.selectedCachePaths.isDisjoint(with: [original.path, ref.path]))
        XCTAssertNil(store.checkedTreemapItems[ref.path])

        store.treemapResponse = sourceTree
        store.toggleChecked(source)
        store.selectedCachePaths.insert(original.path)
        let fromCleaner = store.prepareCleanup(report.candidates(for: [original.path]))
        let fromTree = store.prepareCleanup(store.checkedTreemapItems)
        XCTAssertEqual(fromCleaner[original.path]?.reference_path, ref.path)
        XCTAssertEqual(fromTree[original.path]?.reference_path, ref.path)
        store.clearCopyCheck(original.path)
        XCTAssertFalse(store.selectedCachePaths.contains(original.path))
        XCTAssertNil(store.checkedTreemapItems[original.path])
        XCTAssertThrowsError(try store.copyChecks.binding(fromTree))
        store.selectCachePreset(includeRebuildable: true)
        XCTAssertTrue(store.selectedCachePaths.contains(ref.path))
    }
}
