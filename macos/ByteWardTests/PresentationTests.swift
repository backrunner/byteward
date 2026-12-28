import XCTest
@testable import ByteWard

final class PresentationTests: XCTestCase {
    private func item(_ path: String, _ size: UInt64, recent: Bool = false, eligible: Bool = true,
                      action: String = "safe_clean", tier: String = "safe", name: String? = nil) -> MatchedCacheEntry {
        MatchedCacheEntry(
            name: name ?? path, path: path, size_bytes: size, latest_mtime: 0,
            is_recently_active: recent, default_selected: eligible, bulk_eligible: eligible,
            ai_verdict: DecisionVerdict(
                reclaim_score: 0.90, confidence: 0.99, predicted_class: "ephemeral_cache", badge_label: "",
                recommended_action: action, safety_tier: tier, hard_protected: false, reasons: [], class_probabilities: []
            )
        )
    }

    private func group(_ id: String, title: String = "标题", tier: String = "safe", _ items: [MatchedCacheEntry]) -> CacheRuleMatchGroup {
        CacheRuleMatchGroup(
            rule_id: id, category: "c", title: title, description: "", safety_tier: tier,
            total_bytes: 0, item_count: 0, items: []
        ).replacingItems(items)
    }

    private func report(_ groups: [CacheRuleMatchGroup]) -> CacheRulesScanReport {
        CacheRulesScanReport(
            scan_duration_ms: 1, total_reclaimable_bytes: 0, safe_reclaimable_bytes: 0,
            total_matched_items: 0, groups: groups
        )
    }

    func testNestedPathsCollapseToTheirRoot() {
        let roots = Set(PathSet.roots(["/a/b", "/a/b/c", "/a/b-c", "/a/b/c/d", "/x"]))
        XCTAssertEqual(roots, ["/a/b", "/a/b-c", "/x"])
    }

    func testTotalCountsNestedAndRepeatedPathsOnce() {
        let r = report([group("1", [item("/a", 100), item("/b", 5)]), group("2", [item("/a", 100), item("/a/c", 40)])])
        XCTAssertEqual(r.totalBytes(of: ["/a", "/a/c"]), 100)
        XCTAssertEqual(r.totalBytes(of: ["/a/c", "/b"]), 45)
        XCTAssertEqual(r.allItemsBytes, 105)
    }

    func testRemovingItemsUpdatesTotalsAndDropsEmptyGroups() {
        let r = report([group("1", [item("/a", 100), item("/b", 5)]), group("2", [item("/c", 1)])])
            .removingItems { $0 == "/a" || $0 == "/c" }
        XCTAssertEqual(r.groups.map(\.rule_id), ["1"])
        XCTAssertEqual(r.groups[0].total_bytes, 5)
        XCTAssertEqual(r.total_matched_items, 1)
    }

    func testTrashRuleIsNotOffered() {
        let r = report([group("macos.trash", [item("/t", 9)]), group("1", [item("/a", 1)])]).withoutTrashRule()
        XCTAssertEqual(r.groups.map(\.rule_id), ["1"])
        XCTAssertEqual(r.total_reclaimable_bytes, 1)
    }

    func testDisplayTitleDropsPathHint() {
        XCTAssertEqual(group("1", title: "日志 (~/Library/Logs)", []).displayTitle, "日志")
        XCTAssertEqual(group("1", title: "Arc 浏览器缓存", []).displayTitle, "Arc 浏览器缓存")
    }

    func testCleaningFiltersRespectCategoryNameAndPathWithoutChangingSelectionScope() {
        let named = item("/a/target", 10, eligible: false, name: "Tool / Builds")
        let r = report([group("1", title: "构建缓存", [named, item("/b/other", 20)])])
        XCTAssertTrue(r.matchingGroups(category: "elsewhere", query: "tool").isEmpty)
        XCTAssertEqual(r.matchingGroups(category: "c", query: "tool").first?.items, [named])
        XCTAssertEqual(r.matchingGroups(category: nil, query: "/b").first?.total_bytes, 20)
        XCTAssertEqual(r.matchingGroups(category: nil, query: "构建").first?.items.count, 2)
        XCTAssertEqual(r.totalBytes(of: ["/a/target", "/b/other"]), 30)
    }

    func testDefaultSelectionPresetsAndFilteredGroupRespectManualReview() {
        let ordinary = item("/safe", 80)
        let recent = item("/active", 40, recent: true)
        let keep = item("/keep", 100, action: "keep", tier: "protected")
        let review = item("/review", 200, action: "review", tier: "review")
        let download = item("/rebuild", 50, action: "rebuildable_clean", tier: "recreate_cost")
        let r = report([
            group("cache", [ordinary, recent, keep, review]),
            group("dependencies", tier: "recreate_cost", [download]),
            group("stale", tier: "review", [item("/must-not-auto-select", 99)])
        ])
        XCTAssertEqual(r.defaultSelection, ["/safe", "/rebuild"])
        XCTAssertEqual(r.preset(includeRebuildable: false), ["/safe"])
        XCTAssertEqual(r.preset(includeRebuildable: true), ["/safe", "/rebuild"])
        XCTAssertEqual(r.groups[0].togglingGroup(in: ["/review"]), ["/review", "/safe"])
        XCTAssertEqual(r.groups[0].togglingGroup(in: ["/review", "/safe"]), ["/review"])
        XCTAssertTrue(r.matchingGroups(category: nil, query: "/active")[0].bulkPaths.isEmpty)
        XCTAssertFalse(keep.isCheckable)
        XCTAssertTrue(review.isCheckable)
        XCTAssertEqual(r.candidates(for: ["/review", "/keep"]).keys.sorted(), ["/review"])
    }

    func testGroupToggleIgnoresTheCheckedCopyBeforeDecidingWhetherToDeselect() {
        let source = item("/project/node_modules", 50, eligible: false, action: "review", tier: "review")
        let cache = group("cache", [
            item("/saved", 50), item("/saved/child", 20), item("/saved-extra", 10), item("/ordinary", 30),
        ])
        var checks = CopyChecks()
        let check = checks.begin(source.candidate, reference: "/saved")
        let original: Set<String> = ["/other-group"]
        let expected: Set<String> = ["/other-group", "/saved-extra", "/ordinary"]
        func toggle(_ paths: Set<String>) -> Set<String> {
            cache.togglingGroup(in: paths, excluding: checks)
        }
        XCTAssertEqual(toggle(original), expected)
        XCTAssertEqual(toggle(expected), original)
        checks.complete(check, report: nil)
        XCTAssertEqual(toggle(expected), original)
        checks.clear(source.path)
        XCTAssertEqual(toggle(original), expected.union(["/saved", "/saved/child"]))
    }

    func testRunningAppsDowngradeEverySelectionPathWithoutDuplicateGroups() {
        let a = "/home/Library/Caches/com.example.One"
        let b = "/home/Library/Caches/com.example.Two"
        let c = "/home/Library/Caches/Google/Chrome"
        let running = RunningApplications(identifiers: ["com.example.one", "com.google.Chrome"])
        XCTAssertTrue(running.owns(a + "/Data"))
        XCTAssertTrue(running.owns("/home/Library/Saved Application State/com.example.One.savedState"))
        XCTAssertFalse(running.owns(a + ".backup"))
        XCTAssertFalse(running.owns("/home/Projects/com.example.One"))
        let initial = report([group("apps", [item(a, 40), item(b, 30),
            item(c, 20, eligible: false, action: "review", tier: "review")])])
        let first = initial.protecting(running)
        XCTAssertEqual(first.defaultSelection, [b])
        XCTAssertEqual(first.safe_reclaimable_bytes, 30)
        XCTAssertEqual(first.total_reclaimable_bytes, 90)
        XCTAssertTrue(first.candidates(for: [a, c]).isEmpty)
        let second = first.protecting(RunningApplications(identifiers: ["com.example.Two"]))
        XCTAssertEqual(second.groups.map(\.id), ["apps.running"])
        XCTAssertEqual(second.total_matched_items, 3)
        XCTAssertTrue(second.preset(includeRebuildable: true).isEmpty)
        XCTAssertTrue(second.protecting(.init(identifiers: [])).defaultSelection.isEmpty)
    }

    func testSizesUseFinderUnitsAndMemoryUsesBinary() {
        XCTAssertEqual(ByteFormatter.string(from: 1_500_000_000), "1.5 GB")
        XCTAssertEqual(ByteFormatter.string(from: 994_662_584_320), "995 GB")
        XCTAssertEqual(ByteFormatter.memoryCapacity(from: 68_719_476_736), "64 GB")
    }

    func testReadoutSeparatesValueFromUnit() {
        func parts(_ text: String) -> [String] { let p = Readout.split(text); return [p.value, p.unit] }
        XCTAssertEqual(parts("268 GB"), ["268", "GB"])
        XCTAssertEqual(parts("5.5 MB/s"), ["5.5", "MB/s"])
        XCTAssertEqual(parts("41%"), ["41", "%"])
        XCTAssertEqual(parts("65°C"), ["65", "°C"])
        XCTAssertEqual(parts("1,998 转/分"), ["1,998", "转/分"])
        XCTAssertEqual(parts("–"), ["–", ""])
    }

    @MainActor func testHoverFindsNearestSampleAndStaysInRange() {
        let width: CGFloat = 8 + CGFloat(AppStore.historyCapacity - 1) * 10
        XCTAssertEqual(SparklineView.index(at: width, width: width, count: 5), 4)
        XCTAssertEqual(SparklineView.index(at: width - 4 - 20, width: width, count: 5), 2)
        XCTAssertEqual(SparklineView.index(at: 0, width: width, count: 5), 0)
        XCTAssertNil(SparklineView.index(at: 10, width: width, count: 0))
    }

    func testSpaceGroupsFollowTheSelectedColourMode() {
        func tile(action: String, category: String, aggregated: Bool = false) -> TreemapTile {
            TreemapTile(
                node_id: 1, name: "a", path: "/a", is_dir: true, is_aggregated_other: aggregated,
                is_unscanned_space: false, is_scanning_subtree: false, size_bytes: 1, shared_clone_bytes: 0,
                purgeable_bytes: 0, share_of_parent: 1, file_count: 1, latest_mtime: 0, category: category,
                rect: TreemapRect(x: 0, y: 0, width: 1, height: 1),
                ai_verdict: DecisionVerdict(
                    reclaim_score: 0.5, confidence: 0.5, predicted_class: "", badge_label: "",
                    recommended_action: action, safety_tier: "", hard_protected: false, reasons: [], class_probabilities: []
                )
            )
        }
        XCTAssertEqual(tile(action: "rebuildable_clean", category: "build").group(mode: .aiScore), .clean)
        XCTAssertEqual(tile(action: "review", category: "build").group(mode: .aiScore), .review)
        XCTAssertEqual(tile(action: "keep", category: "build").group(mode: .aiScore), .keep)
        XCTAssertEqual(tile(action: "keep", category: "build").group(mode: .category), .build)
        // A verdict name must never leak in as a file type.
        XCTAssertEqual(tile(action: "keep", category: "clean").group(mode: .category), .other)
        XCTAssertEqual(tile(action: "safe_clean", category: "cache", aggregated: true).group(mode: .aiScore), .other)
        for mode in TreemapColorMode.allCases {
            XCTAssertEqual(TileGroup.all(for: mode).last, .other)
        }
    }
}
