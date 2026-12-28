import AppKit

/// Session-only application activity. Match bundle IDs as complete path
/// components, plus known applications whose storage uses a different name.
struct RunningApplications: Sendable {
    private let identifiers: Set<String>
    private let ownedPaths: [String]

    init(identifiers: Set<String>) {
        let ids = Set(identifiers.map { $0.lowercased() })
        self.identifiers = ids
        let aliases = [
            ("com.google.chrome", "/library/caches/google/chrome/"),
            ("org.mozilla.firefox", "/library/caches/mozilla/firefox/"),
            ("com.apple.dt.xcode", "/library/developer/xcode/"),
            ("com.microsoft.vscode", "/library/application support/code/"),
        ]
        ownedPaths = aliases.compactMap { ids.contains($0.0) ? $0.1 : nil }
    }

    @MainActor static var current: Self {
        Self(identifiers: Set(NSWorkspace.shared.runningApplications.compactMap(\.bundleIdentifier)))
    }

    func owns(_ path: String) -> Bool {
        guard !identifiers.isEmpty else { return false }
        let lower = path.lowercased() + (path.hasSuffix("/") ? "" : "/")
        guard let library = lower.range(of: "/library/") else { return false }
        let suffix = lower[library.lowerBound...]
        // An enclosing folder also moves active app data. Trailing separators
        // keep adjacent names such as Chrome-old outside of Chrome.
        if ownedPaths.contains(where: { lower.contains($0) || $0.hasPrefix(suffix) }) { return true }
        for part in lower.split(separator: "/") {
            if identifiers.contains(String(part)) { return true }
            let suffix = ".savedstate"
            if part.hasSuffix(suffix), identifiers.contains(String(part.dropLast(suffix.count))) { return true }
        }
        return false
    }
}

extension DecisionVerdict {
    var whileRunning: Self {
        Self(reclaim_score: 0, confidence: confidence, predicted_class: predicted_class,
             badge_label: "应用正在运行", recommended_action: "review", safety_tier: "protected", hard_protected: false,
             reasons: ["对应的应用正在运行，请退出后重新扫描"], class_probabilities: class_probabilities)
    }
}

extension TreemapQueryResponse {
    func protecting(_ apps: RunningApplications, threshold: Double) -> Self {
        var result = self
        if focus_ai_verdict.allowsManualSelection && apps.owns(focus_path) {
            result.focus_ai_verdict = focus_ai_verdict.whileRunning
        }
        for index in tiles.indices where tiles[index].ai_verdict.allowsManualSelection && apps.owns(tiles[index].path) {
            result.tiles[index].ai_verdict = tiles[index].ai_verdict.whileRunning
        }
        result.reclaimable_recommended_bytes = result.tiles.filter { $0.recommended(at: threshold) }
            .reduce(0) { $0 + $1.size_bytes }
        return result
    }
}

/// Snapshot of what the user saw at selection time. Verification reads the
/// current disk state again before Finder sees a request to move the item.
struct CleanupCandidate: Encodable, Sendable {
    let path: String
    let size_bytes: UInt64
    let shared_bytes: UInt64
    let latest_mtime: Int64
    let change_token: UInt64
    let recommended_action: String
    let recovery: String
    let minimum_score: Float
    let reasons: [String]
    var reference_path: String? = nil

    init(path: String, bytes: UInt64, modified: Int64, verdict: DecisionVerdict, threshold: Float, shared: UInt64 = 0) {
        self.path = path
        size_bytes = bytes
        shared_bytes = shared
        latest_mtime = modified
        change_token = verdict.change_token
        recommended_action = verdict.recommended_action
        recovery = verdict.recovery
        minimum_score = min(threshold, verdict.reclaim_score)
        reasons = verdict.reasons
    }
}

extension CleanupValidationReport {
    /// A plain validation cannot substitute for a requested content check.
    /// Swift's String equality also treats some distinct UTF-8 names as equal.
    func authorizes(_ item: CleanupCandidate) -> Bool {
        guard valid_paths.count == 1, valid_paths[0].utf8.elementsEqual(item.path.utf8),
              blocked_paths.isEmpty, estimated_freed_bytes <= item.size_bytes else { return false }
        return copy_status == (item.reference_path == nil ? nil : "matched")
    }
}

/// The last per-item check before asking Finder to move a path. Only a
/// successful move contributes to pruning, the toast or reclaimed bytes.
struct CleanupBatchResult: Sendable {
    private(set) var trashed: [String] = []
    private(set) var freedBytes: UInt64 = 0
    private(set) var skipped = 0
    private(set) var blockedReason: String?

    mutating func apply(_ item: CleanupCandidate, check: CleanupValidationReport?, running: Bool,
                        move: (URL) throws -> Void) {
        let path = item.path
        guard !running, let check, check.authorizes(item) else {
            skipped += 1
            blockedReason = blockedReason ?? (running ? "对应的应用正在运行，退出后请重新扫描" :
                (check?.blocked_paths.first?.reason ?? "无法复查，请重新扫描"))
            return
        }
        do {
            try move(URL(fileURLWithPath: path))
            trashed.append(path)
            freedBytes += check.estimated_freed_bytes
        } catch {
            skipped += 1
        }
    }
}

extension Dictionary where Key == String, Value == CleanupCandidate {
    var copyCount: Int { values.lazy.filter { $0.reference_path != nil }.count }

    var unverifiedBuildCount: Int {
        values.lazy.filter { $0.recovery == "project_build" && $0.reference_path == nil }.count
    }

    var totalBytes: UInt64 {
        PathSet.roots(keys).reduce(0) { $0 + (self[$1]?.size_bytes ?? 0) }
    }
}

extension TreemapTile {
    func candidate(threshold: Double) -> CleanupCandidate {
        CleanupCandidate(path: path, bytes: size_bytes, modified: latest_mtime,
                         verdict: ai_verdict, threshold: Float(threshold), shared: shared_clone_bytes)
    }

    func recommended(at threshold: Double) -> Bool {
        isCheckable && ai_verdict.supportsBulkSelection && ai_verdict.reclaim_score >= Float(threshold)
    }
}

extension MatchedCacheEntry {
    var isCheckable: Bool { ai_verdict.allowsManualSelection }
    var canBulkSelect: Bool { bulk_eligible && !is_recently_active && ai_verdict.supportsBulkSelection }
    var candidate: CleanupCandidate {
        CleanupCandidate(path: path, bytes: size_bytes, modified: latest_mtime, verdict: ai_verdict, threshold: 0.65, shared: shared_bytes)
    }
}

extension CacheRuleMatchGroup {
    var bulkPaths: Set<String> {
        eligiblePaths(defaultOnly: false)
    }

    func eligiblePaths(defaultOnly: Bool) -> Set<String> {
        guard safety_tier == "safe" || safety_tier == "recreate_cost" else { return [] }
        return Set(items.lazy.filter {
            $0.canBulkSelect && $0.ai_verdict.safety_tier == safety_tier && (!defaultOnly || $0.default_selected)
        }.map(\.path))
    }

    func togglingGroup(in selection: Set<String>, excluding checks: CopyChecks = CopyChecks()) -> Set<String> {
        // Exclude reserved copies before the subset test. They cannot be
        // selected, so counting them would prevent toggling the group off.
        let eligible = bulkPaths.filter(checks.available)
        if eligible.isSubset(of: selection) {
            return selection.subtracting(eligible)
        }
        return selection.union(eligible)
    }
}

extension CacheRulesScanReport {
    func candidates(for paths: Set<String>) -> [String: CleanupCandidate] {
        var result: [String: CleanupCandidate] = [:]
        for group in groups {
            for item in group.items where item.isCheckable && paths.contains(item.path) {
                result[item.path] = item.candidate
            }
        }
        return result
    }

    var defaultSelection: Set<String> {
        groups.reduce(into: Set<String>()) { selection, group in
            selection.formUnion(group.eligiblePaths(defaultOnly: true))
        }
    }

    func preset(includeRebuildable: Bool) -> Set<String> {
        groups.reduce(into: Set<String>()) { selection, group in
            if group.safety_tier == "safe" || includeRebuildable {
                selection.formUnion(group.bulkPaths)
            }
        }
    }

    /// A running app only downgrades items. Quitting never silently selects
    /// something the user may have unchecked while inspecting the results.
    func protecting(_ apps: RunningApplications) -> Self {
        var newGroups: [CacheRuleMatchGroup] = []
        func append(_ group: CacheRuleMatchGroup) {
            if let i = newGroups.firstIndex(where: { $0.id == group.id }) {
                let items = (newGroups[i].items + group.items).sorted { $0.size_bytes > $1.size_bytes }
                newGroups[i] = group.replacingItems(items)
            } else {
                newGroups.append(group)
            }
        }
        for group in groups {
            let active = group.items.filter { $0.isCheckable && apps.owns($0.path) }
            guard !active.isEmpty else {
                append(group)
                continue
            }
            let paths = Set(active.map(\.path))
            let remaining = group.items.filter { !paths.contains($0.path) }
            if !remaining.isEmpty { append(group.replacingItems(remaining)) }
            let items = active.map { item in
                var copy = item
                copy.ai_verdict = item.ai_verdict.whileRunning
                copy.is_recently_active = true
                copy.bulk_eligible = false
                copy.default_selected = false
                return copy
            }
            append(CacheRuleMatchGroup(
                rule_id: group.rule_id + ".running", category: group.category, title: group.title,
                description: "应用正在运行，退出后请重新扫描", safety_tier: "review",
                total_bytes: items.reduce(0) { $0 + $1.size_bytes }, item_count: items.count, items: items
            ))
        }
        return rebuilt(newGroups)
    }
}
