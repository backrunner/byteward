import SwiftUI

/// Cleaner: everything found, grouped by how safe it is to remove.
struct SmartCleanerView: View {
    @Bindable var store: AppStore
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var collapsedSearchRules: Set<String> = []
    @State private var expandedRules: Set<String> = []
    @State private var fullyShownRules: Set<String> = []
    @State private var showConfirmation = false
    @State private var pending: [String: CleanupCandidate] = [:]

    private static let allCategories = "全部"
    private static let previewCount = 8

    private struct Tier: Identifiable {
        let id: String
        let title: String
        let subtitle: String
        let symbol: String
        let color: Color
    }

    private let tiers = [
        Tier(id: "safe", title: "缓存", subtitle: "应用会按需重建缓存", symbol: "checkmark.circle.fill", color: Palette.aqua),
        Tier(id: "recreate_cost", title: "可重新生成", subtitle: "下次使用时需要重新下载或编译", symbol: "arrow.triangle.2.circlepath.circle.fill", color: Palette.azure),
        Tier(id: "review", title: "请先确认", subtitle: "可能仍有用，默认不勾选", symbol: "exclamationmark.circle.fill", color: Palette.ember)
    ]

    private var query: String {
        store.cleanerSearchQuery.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private var categories: [String] {
        var seen = Set<String>()
        return [Self.allCategories] + (store.cacheReport?.groups ?? [])
            .map(\.category)
            .filter { seen.insert($0).inserted }
    }

    var body: some View {
        Group {
            if let started = store.cacheScanStartedAt {
                VStack(spacing: 18) {
                    ScanDial {
                        Text(started, style: .timer)
                            .font(.system(size: 34, weight: .semibold, design: .rounded))
                            .monospacedDigit()
                            .multilineTextAlignment(.center)
                        Text("已用时间").font(.callout).foregroundStyle(.secondary)
                    }
                    VStack(spacing: 5) {
                        Text("正在查找可清理的文件").font(.title3.weight(.semibold))
                        Text("切换到其他页面时，扫描会在后台继续。").foregroundStyle(.secondary)
                    }
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else if let report = store.cacheReport {
                if report.groups.isEmpty {
                    ContentUnavailableView("很干净", systemImage: "checkmark.circle", description: Text("没有找到可清理的文件。"))
                } else {
                    results(report)
                }
            } else {
                ContentUnavailableView {
                    Label("还没有扫描", systemImage: "sparkles")
                } actions: {
                    Button("开始扫描") { store.runCacheRulesScan() }
                        .buttonStyle(.borderedProminent)
                }
            }
        }
        .navigationTitle(NavigationSection.cleaner.rawValue)
        .navigationSubtitle(subtitle)
        .toolbar { toolbarContent }
        .searchable(text: $store.cleanerSearchQuery, prompt: "搜索名称或路径")
        .onChange(of: query) { collapsedSearchRules.removeAll() }
        .onChange(of: categories) { _, categories in
            if !categories.contains(store.cleanerCategoryFilter) { store.cleanerCategoryFilter = Self.allCategories }
        }
        .onAppear {
            if store.cacheReport == nil { store.runCacheRulesScan() }
        }
    }

    private var subtitle: String {
        guard let report = store.cacheReport, !store.isScanningCaches else { return "" }
        return "\(report.total_matched_items.formatted()) 项 · \(ByteFormatter.string(from: report.allItemsBytes))"
    }

    // MARK: - Toolbar

    @ToolbarContentBuilder
    private var toolbarContent: some ToolbarContent {
        ToolbarItemGroup(placement: .primaryAction) {
            Menu {
                Button("仅缓存") { store.selectCachePreset(includeRebuildable: false) }
                Button("缓存和可重新生成的项目") { store.selectCachePreset(includeRebuildable: true) }
                Divider()
                Button("全部取消") { store.selectedCachePaths.removeAll() }
                if !store.copyChecks.paths.isEmpty {
                    Button("清除全部副本核对结果并取消相关勾选") {
                        for path in store.copyChecks.paths { store.clearCopyCheck(path) }
                    }
                    .disabled(store.copyChecks.isChecking)
                }
            } label: {
                Label("勾选", systemImage: "checklist")
            }
            .help("仅勾选符合条件的项目，跳过活跃、受保护和需确认的内容")
            .disabled(store.isScanningCaches || store.cacheReport == nil || store.trashProgress != nil)

            Button { store.runCacheRulesScan() } label: {
                Label("重新扫描", systemImage: "arrow.clockwise")
            }
            .keyboardShortcut("r")
            .help("重新扫描（⌘R）")
            .disabled(store.isScanningCaches || store.trashProgress != nil)
        }
    }

    // MARK: - Results

    private func results(_ report: CacheRulesScanReport) -> some View {
        let category = store.cleanerCategoryFilter == Self.allCategories ? nil : store.cleanerCategoryFilter
        let filtered = !query.isEmpty || category != nil
        let groups = report.matchingGroups(category: category, query: query)
        let hiddenCount = filtered ? store.selectedCachePaths.subtracting(groups.flatMap { $0.items.map(\.path) }).count : 0
        return ScrollViewReader { reader in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 22) {
                    summary(report) { tier in
                        withAnimation(reduceMotion ? nil : .snappy) { reader.scrollTo(tier.id, anchor: .top) }
                    }
                    filters(matchCount: groups.reduce(0) { $0 + $1.item_count })
                        .padding(.bottom, -4)
                    if groups.isEmpty {
                        ContentUnavailableView("没有匹配的结果", systemImage: "magnifyingglass")
                            .frame(maxWidth: .infinity)
                            .padding(.top, 70)
                    }
                    ForEach(tiers) { tier in
                        let matches = groups.filter { $0.safety_tier == tier.id }
                        if !matches.isEmpty {
                            VStack(spacing: 10) {
                                tierHeader(tier, bytes: report.totalBytes(of: Set(matches.flatMap { $0.items.map(\.path) })))
                                LazyVStack(spacing: 0) {
                                    ForEach(matches) { group in
                                        if group.id != matches.first?.id { Divider().padding(.leading, 84) }
                                        groupRows(group)
                                    }
                                }
                                .padding(5)
                                .contentSurface()
                            }
                            .id(tier.id)
                        }
                    }
                }
                .padding(.horizontal, DS.pagePadding)
                .padding(.top, 8)
                .padding(.bottom, 18)
                .frame(maxWidth: 1040)
                .frame(maxWidth: .infinity)
            }
            .fadesUnderToolbar()
        }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            if !store.selectedCachePaths.isEmpty || store.trashProgress != nil {
                SelectionBar(
                    count: store.selectedCachePaths.count,
                    bytes: store.selectedCacheTotalBytes,
                    progress: store.trashProgress,
                    hiddenCount: hiddenCount,
                    onClear: { store.selectedCachePaths.removeAll() },
                    onTrash: {
                        pending = store.prepareCleanup(report.candidates(for: store.selectedCachePaths))
                        showConfirmation = !pending.isEmpty
                    }
                )
            }
        }
        .trashConfirmation(
            isPresented: $showConfirmation,
            count: pending.count,
            bytes: pending.totalBytes,
            hiddenCount: hiddenCount,
            copyCount: pending.copyCount,
            unverifiedBuildCount: pending.unverifiedBuildCount
        ) {
            store.movePathsToTrash(pending)
        }
    }

    /// What was found, split by how safe it is to remove. Clicking a tier jumps to it.
    private func summary(_ report: CacheRulesScanReport, onSelect: @escaping (Tier) -> Void) -> some View {
        let found = tiers.compactMap { tier -> (tier: Tier, bytes: UInt64, selected: UInt64)? in
            let paths = Set(report.groups.filter { $0.safety_tier == tier.id }.flatMap { $0.items.map(\.path) })
            guard !paths.isEmpty else { return nil }
            return (tier, report.totalBytes(of: paths), report.totalBytes(of: paths.intersection(store.selectedCachePaths)))
        }
        let total = report.allItemsBytes
        return VStack(alignment: .leading, spacing: 14) {
            HStack(alignment: .bottom, spacing: 24) {
                VStack(alignment: .leading, spacing: 2) {
                    Text("共找到").font(.headline)
                    Readout(ByteFormatter.string(from: total), size: 48)
                }
                .fixedSize()
                Spacer(minLength: 0)
                HStack(spacing: 6) {
                    ForEach(found, id: \.tier.id) { entry in
                        TierSummary(title: entry.tier.title, bytes: entry.bytes, selected: entry.selected,
                                    color: entry.tier.color) { onSelect(entry.tier) }
                    }
                }
            }
            SegmentedMeter(parts: found.map { .init(id: $0.tier.id, value: Double($0.bytes), color: $0.tier.color) },
                           total: Double(found.reduce(0) { $0 + $1.bytes }), height: 10)
        }
        .padding(.horizontal, 22)
        .padding(.vertical, 18)
        .contentSurface(radius: DS.heroRadius)
    }

    private func filters(matchCount: Int) -> some View {
        HStack(spacing: 12) {
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 6) {
                    ForEach(categories, id: \.self) { category in
                        FilterChip(title: category, isOn: store.cleanerCategoryFilter == category) {
                            store.cleanerCategoryFilter = category
                        }
                    }
                }
            }
            if !query.isEmpty {
                Text("\(matchCount) 个匹配项").foregroundStyle(.secondary).monospacedDigit().fixedSize()
                Button("清除搜索") { store.cleanerSearchQuery = "" }.buttonStyle(.link).fixedSize()
            }
        }
    }

    private func tierHeader(_ tier: Tier, bytes: UInt64) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Image(systemName: tier.symbol).foregroundStyle(tier.color).accessibilityHidden(true)
            Text(tier.title).font(.title3.weight(.semibold))
            Text(tier.subtitle).font(.callout).foregroundStyle(.secondary).lineLimit(1)
            Spacer()
            Readout(ByteFormatter.string(from: bytes), size: 17).fixedSize()
        }
        .padding(.leading, 6)
        .padding(.trailing, 14)
    }

    @ViewBuilder
    private func groupRows(_ group: CacheRuleMatchGroup) -> some View {
        let isExpanded = query.isEmpty ? expandedRules.contains(group.id) : !collapsedSearchRules.contains(group.id)
        GroupRow(
            group: group,
            state: checkState(group),
            canToggle: group.bulkPaths.contains(where: store.copyChecks.available),
            isExpanded: isExpanded,
            onCheck: { toggle(group) },
            onExpand: {
                withAnimation(reduceMotion ? nil : .snappy(duration: 0.2)) {
                    if !query.isEmpty {
                        if collapsedSearchRules.remove(group.id) == nil { collapsedSearchRules.insert(group.id) }
                    } else if expandedRules.remove(group.id) == nil {
                        expandedRules.insert(group.id)
                    }
                }
            }
        )

        if isExpanded {
            let showsAll = fullyShownRules.contains(group.id) || group.items.count <= Self.previewCount + 1
            ForEach(showsAll ? group.items : Array(group.items.prefix(Self.previewCount))) { item in
                ItemRow(
                    store: store,
                    item: item,
                    isChecked: store.selectedCachePaths.contains(item.path),
                    onCheck: { toggle(item) },
                    onReveal: { store.revealInFinder(item.path) }
                )
            }
            if !showsAll {
                Button("显示全部 \(group.items.count) 项") { fullyShownRules.insert(group.id) }
                    .buttonStyle(.link)
                    .padding(.leading, 84)
                    .padding(.vertical, 8)
            }
        }
    }

    // MARK: - Selection

    private func checkState(_ group: CacheRuleMatchGroup) -> CheckState {
        let selected = group.items.lazy.filter { store.selectedCachePaths.contains($0.path) }.count
        return selected == 0 ? .off : (selected == group.items.count ? .on : .mixed)
    }

    private func toggle(_ group: CacheRuleMatchGroup) {
        store.selectedCachePaths = group.togglingGroup(in: store.selectedCachePaths, excluding: store.copyChecks)
    }

    private func toggle(_ item: MatchedCacheEntry) {
        guard item.isCheckable, store.copyChecks.selectable(item.candidate) else { return }
        if store.selectedCachePaths.remove(item.path) == nil {
            store.selectedCachePaths.insert(item.path)
        }
    }
}

// MARK: - Rows

private struct TierSummary: View {
    let title: String
    let bytes: UInt64
    let selected: UInt64
    let color: Color
    let action: () -> Void
    @State private var isHovered = false

    var body: some View {
        Button(action: action) {
            HStack(spacing: 9) {
                Capsule().fill(color).frame(width: 3, height: 44)
                VStack(alignment: .leading, spacing: 1) {
                    Text(title).font(.caption).foregroundStyle(.secondary)
                    Readout(ByteFormatter.string(from: bytes), size: 19)
                    Text(selected > 0 ? "已选 \(ByteFormatter.string(from: selected))" : "未选择")
                        .font(.caption).foregroundStyle(.secondary).monospacedDigit()
                }
            }
            .fixedSize()
            .padding(.horizontal, 10)
            .padding(.vertical, 6)
            .background(isHovered ? DS.hover : .clear, in: RoundedRectangle(cornerRadius: DS.innerRadius, style: .continuous))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { isHovered = $0 }
        .help("跳到“\(title)”")
    }
}

private struct GroupRow: View {
    let group: CacheRuleMatchGroup
    let state: CheckState
    let canToggle: Bool
    let isExpanded: Bool
    let onCheck: () -> Void
    let onExpand: () -> Void
    @State private var isHovered = false

    /// Neutral on purpose: on this page colour means how safe an item is to remove.
    private var icon: String {
        switch group.rule_id.split(separator: ".").first {
        case "browser": return "globe"
        case "xcode": return "hammer.fill"
        case "pkg": return "shippingbox.fill"
        case "ide", "workspace": return "chevron.left.forwardslash.chevron.right"
        case "ai": return "cpu"
        default:
            switch group.rule_id {
            case "macos.crash_reports": return "waveform.path.ecg"
            case "macos.user_logs": return "doc.text.fill"
            case "macos.download_installers": return "arrow.down.circle.fill"
            default: return "square.stack.3d.up.fill"
            }
        }
    }

    var body: some View {
        HStack(spacing: 8) {
            Checkbox(state: state, label: group.displayTitle, action: onCheck)
                .disabled(!canToggle)
                .help(canToggle ? "勾选或取消符合清理条件的项目" : "请展开后逐项确认")

            Button(action: onExpand) {
                HStack(spacing: 12) {
                    Image(systemName: icon)
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(.secondary)
                        .frame(width: 30, height: 30)
                        .background(DS.hover, in: RoundedRectangle(cornerRadius: DS.innerRadius, style: .continuous))
                        .accessibilityHidden(true)
                    VStack(alignment: .leading, spacing: 3) {
                        Text(group.displayTitle).fontWeight(.medium).lineLimit(1)
                        Text(group.description)
                            .font(.callout)
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                    Spacer(minLength: 12)
                    Text("\(group.item_count.formatted()) 项")
                        .font(.callout).foregroundStyle(.secondary).fixedSize()
                    Text(ByteFormatter.string(from: group.total_bytes))
                        .monospacedDigit()
                        .frame(width: 76, alignment: .trailing)
                    Image(systemName: "chevron.right")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.tertiary)
                        .rotationEffect(.degrees(isExpanded ? 90 : 0))
                        .frame(width: 12)
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .help("\(group.title)\n\(group.description)")
            .accessibilityHint(isExpanded ? "收起" : "展开")
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 10)
        .background(isHovered ? DS.hover : .clear, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
        .onHover { isHovered = $0 }
    }
}

private struct ItemRow: View {
    let store: AppStore
    let item: MatchedCacheEntry
    let isChecked: Bool
    let onCheck: () -> Void
    let onReveal: () -> Void
    @State private var isHovered = false

    var body: some View {
        let selectable = item.isCheckable && store.copyChecks.selectable(item.candidate)
        HStack(spacing: 8) {
            Checkbox(state: isChecked ? .on : .off, label: item.name, action: onCheck)
                .disabled(!selectable)
            VStack(alignment: .leading, spacing: 3) {
                VStack(alignment: .leading, spacing: 1) {
                    Text(item.name).lineLimit(1)
                    Text(item.path.abbreviatedPath)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                    if !item.canBulkSelect, let reason = item.ai_verdict.reasons.first {
                        Label(reason, systemImage: item.isCheckable ? "exclamationmark.circle" : "lock")
                            .font(.caption)
                            .foregroundStyle(item.isCheckable ? AnyShapeStyle(Palette.ember) : AnyShapeStyle(.secondary))
                            .lineLimit(2)
                            .help(reason)
                    }
                }
                .contentShape(Rectangle())
                .onTapGesture { if selectable { onCheck() } }
                if item.is_directory && item.ai_verdict.canCompareCopy {
                    CopyCheckControls(store: store, item: item.candidate)
                }
            }
            Spacer(minLength: 12)
            Button(action: onReveal) {
                Image(systemName: "folder")
                    .foregroundStyle(.secondary)
                    .frame(width: 24, height: 24)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .opacity(isHovered ? 1 : 0.55)
            .help("在访达中显示")
            .accessibilityLabel("在访达中显示 \(item.name)")

            Text(ByteFormatter.relativeDays(unixTimestamp: item.latest_mtime))
                .font(.callout)
                .foregroundStyle(item.is_recently_active ? AnyShapeStyle(Palette.ember) : AnyShapeStyle(.secondary))
                .help(item.ai_verdict.reasons.first ?? "最近修改时间")
                .frame(width: 80, alignment: .trailing)
            Text(ByteFormatter.string(from: item.size_bytes))
                .monospacedDigit()
                .frame(width: 76, alignment: .trailing)
                .padding(.trailing, 20)
        }
        .padding(.leading, 52)
        .padding(.trailing, 14)
        .padding(.vertical, 4)
        .background(isHovered ? DS.hover : .clear, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
        .contentShape(Rectangle())
        .onHover { isHovered = $0 }
        .contextMenu {
            Button("在访达中显示", action: onReveal)
            Button("拷贝路径") {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(item.path, forType: .string)
            }
        }
    }
}
