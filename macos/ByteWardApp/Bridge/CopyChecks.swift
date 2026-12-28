import Foundation

/// Session-only evidence shared by the cleaner and space view. A match never
/// changes the recommendation. It adds a condition to any later manual move.
struct CopyChecks: Sendable {
    enum Status: Equatable, Sendable {
        case checking, matched, blocked(String)
    }

    struct Check: Sendable {
        let id = UUID()
        let source: CleanupCandidate
        let reference: String
        var status: Status = .checking

        func matches(_ candidate: CleanupCandidate) -> Bool {
            // The two views can have different score thresholds. The actual
            // item and the explanation the user reviewed must be identical.
            let before = source.size_bytes.addingReportingOverflow(source.shared_bytes)
            let current = candidate.size_bytes.addingReportingOverflow(candidate.shared_bytes)
            return source.path.utf8.elementsEqual(candidate.path.utf8)
                && source.change_token == candidate.change_token
                && !before.overflow && !current.overflow && before.partialValue == current.partialValue
                && source.latest_mtime == candidate.latest_mtime
                && source.recommended_action == candidate.recommended_action
                && source.recovery == candidate.recovery
                && source.reasons == candidate.reasons
        }

        var request: CleanupCandidate {
            var item = source
            item.reference_path = reference
            return item
        }
    }

    struct Conflict: LocalizedError {
        let message: String
        var errorDescription: String? { message }
    }

    private var checks: [String: Check] = [:]

    var paths: [String] { Array(checks.keys) }
    var isChecking: Bool { checks.values.contains { $0.status == .checking } }

    func reference(for path: String) -> String? { checks[path]?.reference }

    static func localPath(_ path: String) -> String {
        // Normalize only standard macOS aliases. Rust rejects other links.
        if path.hasPrefix("/tmp/") || path.hasPrefix("/var/") { return "/private" + path }
        return path
    }

    private static func key(_ path: String) -> String {
        let path = localPath((path as NSString).standardizingPath)
        let prefix = "/System/Volumes/Data"
        let normalized = path.hasPrefix(prefix + "/") ? String(path.dropFirst(prefix.count)) : path
        return normalized.folding(options: .caseInsensitive, locale: Locale(identifier: "en_US_POSIX"))
            .precomposedStringWithCanonicalMapping
    }

    static func overlap(_ a: String, _ b: String) -> Bool {
        let lhs = key(a), rhs = key(b)
        return lhs == "/" || rhs == "/" || lhs == rhs || lhs.hasPrefix(rhs + "/") || rhs.hasPrefix(lhs + "/")
    }

    mutating func begin(_ source: CleanupCandidate, reference: String) -> Check {
        let check = Check(source: source, reference: Self.localPath(reference))
        checks[source.path] = check
        return check
    }

    mutating func complete(_ check: Check, report: CleanupValidationReport?) {
        let path = check.source.path
        guard checks[path]?.id == check.id, checks[path]?.status == .checking else { return }
        if report?.authorizes(check.request) == true {
            checks[path]?.status = .matched
        } else {
            checks[path]?.status = .blocked(report?.blocked_paths.first?.reason ?? "无法核对副本，请重新选择")
        }
    }

    mutating func clear(_ path: String) {
        checks.removeValue(forKey: path)
    }

    mutating func invalidate(_ path: String, reason: String) {
        checks[path]?.status = .blocked(reason)
    }

    func status(for candidate: CleanupCandidate) -> Status? {
        guard let check = checks[candidate.path] else { return nil }
        guard check.matches(candidate) else { return .blocked("目录信息已变，请重新核对") }
        return check.status
    }

    /// Keep a batch or another tab from silently selecting a checked tree,
    /// any of its parents or children, or an independent reference directory.
    func available(_ path: String) -> Bool {
        !checks.values.contains {
            Self.overlap(path, $0.reference) || Self.overlap(path, $0.source.path)
        }
    }

    func selectable(_ item: CleanupCandidate) -> Bool {
        if checks.isEmpty { return item.reference_path == nil }
        return (try? bound(item)) != nil
    }

    private func bound(_ item: CleanupCandidate) throws -> CleanupCandidate {
        var result = item
        for check in checks.values {
            if Self.overlap(item.path, check.reference) {
                throw Conflict(message: "所选项目包含核对副本或其内容，请取消勾选副本")
            }
            if Self.overlap(item.path, check.source.path) {
                guard check.matches(item), check.status == .matched else {
                    throw Conflict(message: "请逐项核对副本，不能连同上级目录或子项一起移动")
                }
                result.reference_path = check.reference
            }
        }
        if let path = item.reference_path,
           checks[item.path]?.reference != path || result.reference_path != path {
            throw Conflict(message: "副本核对已更改，请重新确认")
        }
        return result
    }

    /// Check the entire original selection before reducing it to roots or
    /// starting the first move. A stale confirmation cannot shed its reference.
    func binding(_ candidates: [String: CleanupCandidate]) throws -> [String: CleanupCandidate] {
        guard candidates.allSatisfy({ $0.key.utf8.elementsEqual($0.value.path.utf8) }) else {
            throw Conflict(message: "路径已变化，请重新扫描")
        }
        return try candidates.mapValues(bound)
    }
}
