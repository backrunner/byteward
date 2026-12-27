import XCTest
@testable import ByteWard

final class PresentationTests: XCTestCase {
    private func item(_ path: String, _ size: UInt64) -> MatchedCacheEntry {
        MatchedCacheEntry(
            name: path, path: path, size_bytes: size, latest_mtime: 0,
            is_recently_active: false, default_selected: false
        )
    }

    private func group(_ id: String, title: String = "标题", _ items: [MatchedCacheEntry]) -> CacheRuleMatchGroup {
        CacheRuleMatchGroup(
            rule_id: id, category: "c", title: title, description: "", safety_tier: "safe",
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
        let named = MatchedCacheEntry(name: "Tool / Builds", path: "/a/target", size_bytes: 10,
                                      latest_mtime: 0, is_recently_active: false, default_selected: false)
        let r = report([group("1", title: "构建缓存", [named, item("/b/other", 20)])])
        XCTAssertTrue(r.matchingGroups(category: "elsewhere", query: "tool").isEmpty)
        XCTAssertEqual(r.matchingGroups(category: "c", query: "tool").first?.items, [named])
        XCTAssertEqual(r.matchingGroups(category: nil, query: "/b").first?.total_bytes, 20)
        XCTAssertEqual(r.matchingGroups(category: nil, query: "构建").first?.items.count, 2)
        XCTAssertEqual(r.totalBytes(of: ["/a/target", "/b/other"]), 30)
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
                    recommended_action: action, safety_tier: "", reasons: [], class_probabilities: []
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
