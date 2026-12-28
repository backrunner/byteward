import SwiftUI

/// Space: progressive interactive treemap of a disk or folder, allowing live drill-down while scanning.
struct DiskTreemapView: View {
    @Bindable var store: AppStore
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var showInspector = true
    @State private var isDropTarget = false
    @State private var pendingPaths: [String: CleanupCandidate] = [:]
    @State private var showConfirmation = false
    /// Legend entry under the pointer. The rest of the map fades back while it is set.
    @State private var spotlight: TileGroup?

    var body: some View {
        Group {
            if let response = store.treemapResponse, (!response.tiles.isEmpty || !store.scanProgress.isScanning) {
                content(response)
            } else if store.scanProgress.isScanning {
                scanningView
            } else {
                locationChooser
            }
        }
        .navigationTitle(NavigationSection.treemap.rawValue)
        .navigationSubtitle(subtitle)
        .toolbar { toolbarContent }
        .trashConfirmation(
            isPresented: $showConfirmation,
            count: pendingPaths.count,
            bytes: pendingPaths.totalBytes,
            copyCount: pendingPaths.copyCount,
            unverifiedBuildCount: pendingPaths.unverifiedBuildCount
        ) {
            store.movePathsToTrash(pendingPaths)
        }
    }

    private var subtitle: String {
        if let response = store.treemapResponse {
            let folder = response.breadcrumbs.count <= 1 ? store.scanTargetName : response.focus_name
            if store.scanProgress.isScanning {
                return "\(folder) · 正在渐进分析（已扫 \(store.scanProgress.scannedFiles.formatted()) 个文件）"
            }
            let cacheTag = response.is_from_cache ? " · 增量秒开" : ""
            return "\(folder) · \(response.focus_file_count.formatted()) 个文件\(cacheTag)"
        }
        return ""
    }

    private func requestTrash(_ items: [String: CleanupCandidate]) {
        pendingPaths = store.prepareCleanup(items)
        showConfirmation = !pendingPaths.isEmpty
    }

    // MARK: - Toolbar

    @ToolbarContentBuilder
    private var toolbarContent: some ToolbarContent {
        if store.treemapResponse != nil || store.scanProgress.isScanning {
            ToolbarItem(placement: .primaryAction) {
                Picker("方格颜色", selection: $store.treemapColorMode) {
                    ForEach(TreemapColorMode.allCases) { Text($0.rawValue).tag($0) }
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                .help("按清理建议或文件类型着色")
            }

            ToolbarItemGroup(placement: .primaryAction) {
                Menu {
                    ForEach(store.scanLocations) { location in
                        Button { store.analyze(location.path) } label: {
                            Label(location.name, systemImage: location.icon)
                        }
                    }
                    Divider()
                    Button("选择文件夹…") { store.chooseFolderAndScan() }.keyboardShortcut("o")
                } label: {
                    Label("位置", systemImage: "folder")
                } primaryAction: {
                    store.chooseFolderAndScan()
                }
                .help("选择磁盘、文件夹或切换位置")

                if store.scanProgress.isScanning {
                    Button { store.cancelScan() } label: {
                        Label("停止扫描", systemImage: "stop.circle")
                    }
                    .keyboardShortcut(.cancelAction)
                    .help("停止后台渐进扫描")
                } else {
                    Button { store.startScan(forceFullRescan: true) } label: {
                        Label("重新扫描", systemImage: "arrow.clockwise")
                    }
                    .keyboardShortcut("r")
                    .help("完整重新扫描（⌘R）")
                }
            }

            if #available(macOS 26, *) {
                ToolbarSpacer(.fixed, placement: .primaryAction)
            }

            ToolbarItem(placement: .primaryAction) {
                Button {
                    withAnimation(reduceMotion ? nil : .snappy) { showInspector.toggle() }
                } label: {
                    Label(showInspector ? "隐藏检查器" : "显示检查器", systemImage: "sidebar.trailing")
                }
                .keyboardShortcut("i", modifiers: [.command, .option])
                .help(showInspector ? "隐藏检查器（⌥⌘I）" : "显示检查器（⌥⌘I）")
            }
        }
    }

    // MARK: - Content

    private func content(_ response: TreemapQueryResponse) -> some View {
        let mode = store.treemapColorMode
        let totals = groupTotals(response, mode: mode)
        return VStack(spacing: 0) {
            pathBar(response)
            if response.tiles.isEmpty {
                ContentUnavailableView("没有可显示的项目", systemImage: "folder",
                                       description: Text("文件夹为空或没有访问权限。"))
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                SegmentedMeter(
                    parts: totals.map { .init(id: $0.group.id, value: Double($0.bytes), color: $0.group.color) },
                    total: Double(totals.reduce(0) { $0 + $1.bytes }),
                    height: 6,
                    emphasized: spotlight?.id
                )
                .padding(.horizontal, 18)
                .padding(.bottom, 8)

                TreemapCanvas(store: store, response: response, spotlight: spotlight, onTrash: requestTrash)
                    .id(response.focus_node_id)
                    .transition(.opacity.combined(with: .scale(scale: 0.985)))
                    .padding(.horizontal, 16)
                    .extendBehindSidebar()
            }
            ZStack {
                if !store.checkedTreemapItems.isEmpty || store.trashProgress != nil {
                    SelectionBar(
                        count: store.checkedTreemapItems.count,
                        bytes: store.checkedTreemapTotalBytes,
                        progress: store.trashProgress,
                        verticalInset: 6,
                        onClear: { store.checkedTreemapItems.removeAll() },
                        onTrash: { requestTrash(store.checkedTreemapItems) }
                    )
                } else {
                    footer(response, totals: totals)
                }
            }
            .frame(height: 66)
            .animation(reduceMotion ? nil : .easeInOut(duration: 0.16), value: store.checkedTreemapItems.isEmpty)
        }
        .animation(reduceMotion ? nil : .snappy(duration: 0.24), value: response.focus_node_id)
        .animation(reduceMotion ? nil : .easeOut(duration: 0.14), value: spotlight)
        .onChange(of: mode) { spotlight = nil }
        .inspector(isPresented: $showInspector) {
            TreemapInspector(store: store, response: response, onTrash: requestTrash)
                .inspectorColumnWidth(min: 256, ideal: 298, max: 380)
        }
    }

    /// Size of each colour group in the current folder, in legend order.
    private func groupTotals(_ response: TreemapQueryResponse, mode: TreemapColorMode) -> [(group: TileGroup, bytes: UInt64)] {
        let sums = response.tiles.reduce(into: [TileGroup: UInt64]()) { $0[$1.group(mode: mode), default: 0] += $1.size_bytes }
        return TileGroup.all(for: mode).compactMap { group in sums[group].map { (group, $0) } }
    }

    private func pathBar(_ response: TreemapQueryResponse) -> some View {
        HStack(spacing: 6) {
            Button { store.navigateUp() } label: {
                Image(systemName: "chevron.left")
                    .frame(width: 24, height: 24)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.borderless)
            .keyboardShortcut(.upArrow, modifiers: .command)
            .disabled(response.breadcrumbs.count < 2)
            .help("上一层（⌘↑）")
            .accessibilityLabel("上一层")

            ScrollViewReader { reader in
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 6) {
                        ForEach(response.breadcrumbs) { crumb in
                            let isLast = crumb.id == response.breadcrumbs.last?.id
                            if crumb.id != response.breadcrumbs.first?.id {
                                Image(systemName: "chevron.compact.right").foregroundStyle(.tertiary)
                            }
                            Button { store.jumpToBreadcrumb(crumb) } label: {
                                Text(crumb.name)
                                    .lineLimit(1)
                                    .truncationMode(.middle)
                                    .frame(maxWidth: 190)
                            }
                            .buttonStyle(.plain)
                            .foregroundStyle(isLast ? .primary : .secondary)
                            .fontWeight(isLast ? .medium : .regular)
                            .allowsHitTesting(!isLast)
                            .help(crumb.path.abbreviatedPath)
                            .id(crumb.id)
                        }
                    }
                }
                .onChange(of: response.focus_node_id, initial: true) { _, id in
                    reader.scrollTo(id, anchor: .trailing)
                }
            }

            if store.scanProgress.isScanning {
                HStack(spacing: 6) {
                    ProgressView().controlSize(.small)
                    Text("已扫 \(ByteFormatter.string(from: store.scanProgress.scannedBytes))")
                        .font(.callout)
                        .foregroundStyle(.secondary)
                        .monospacedDigit()
                }
                .padding(.horizontal, 8)
                .padding(.vertical, 3)
                .background(DS.track, in: Capsule())
                .help("双击任意文件夹可优先扫描该目录")
            } else {
                Readout(ByteFormatter.string(from: response.focus_size_bytes), size: 17)
                    .fixedSize()
            }
        }
        .padding(.leading, 10)
        .padding(.trailing, 18)
        .frame(height: 42)
    }

    /// Shows the hovered item, or the colour legend & APFS status when nothing is hovered.
    private func footer(_ response: TreemapQueryResponse, totals: [(group: TileGroup, bytes: UInt64)]) -> some View {
        HStack(spacing: 14) {
            if let id = store.hoveredTileId, let tile = response.tiles.first(where: { $0.id == id }) {
                let group = tile.group(mode: store.treemapColorMode)
                HStack(spacing: 6) {
                    Circle().fill(group.color).frame(width: 8, height: 8)
                    Text(tile.name).fontWeight(.medium).truncationMode(.middle)
                }
                Text(ByteFormatter.string(from: tile.size_bytes)).foregroundStyle(.secondary).fixedSize()
                if tile.is_unscanned_space {
                    Text("后台正在低开销渐进扫描").foregroundStyle(.secondary)
                } else if store.treemapColorMode == .category {
                    Text(group.name).foregroundStyle(.secondary)
                } else {
                    Text(tile.verdict.label).foregroundStyle(.secondary).help(tile.verdict.label)
                }
                Spacer(minLength: 0)
                if tile.canOpen {
                    ViewThatFits(in: .horizontal) {
                        Text(store.scanProgress.isScanning ? "双击优先扫描并打开" : "双击打开")
                            .foregroundStyle(.secondary)
                        EmptyView()
                    }
                }
            } else {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 4) {
                        ForEach(totals, id: \.group) { group, bytes in legendItem(group, bytes: bytes) }
                    }
                }
                // Lines the first dot up with the map while leaving room for its highlight.
                .padding(.leading, -8)
                Spacer(minLength: 0)
                if !response.is_scanning && response.permission_denied_dirs > 0 {
                    Button("授权完全磁盘访问以查看受限目录…") {
                        store.openFullDiskAccessSettings()
                    }
                    .buttonStyle(.link)
                    .font(.caption)
                }
            }
        }
        .font(.callout)
        .monospacedDigit()
        .lineLimit(1)
        .padding(.horizontal, 18)
        .frame(height: 36)
    }

    private func legendItem(_ group: TileGroup, bytes: UInt64) -> some View {
        HStack(spacing: 5) {
            Circle().fill(group.color).frame(width: 8, height: 8)
            Text(group.name)
            Text(ByteFormatter.string(from: bytes)).foregroundStyle(.secondary)
        }
        .padding(.horizontal, 8)
        .frame(height: 26)
        .background(spotlight == group ? DS.track : .clear, in: Capsule())
        .contentShape(Capsule())
        .onHover { inside in
            if inside { spotlight = group } else if spotlight == group { spotlight = nil }
        }
        .accessibilityElement(children: .combine)
    }

    // MARK: - Initial Brief Skeleton Loading & Location Chooser

    private var scanningView: some View {
        VStack(spacing: 18) {
            ScanDial {
                Readout(ByteFormatter.string(from: store.scanProgress.scannedBytes), size: 32)
                Text("\(store.scanProgress.scannedFiles.formatted()) 个文件")
                    .font(.callout)
                    .foregroundStyle(.secondary)
            }
            VStack(spacing: 5) {
                Text("正在分析“\(store.scanTargetName)”").font(.title3.weight(.semibold))
                Text(store.scanProgress.currentPath.abbreviatedPath)
                    .font(.callout)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.middle)
                    .frame(maxWidth: 420)
            }
            Button("取消") { store.cancelScan() }
                .keyboardShortcut(.cancelAction)
        }
        .monospacedDigit()
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    /// Disks first, because their free space is what brings people here. Folders follow.
    private var locationChooser: some View {
        let volumes = store.hardwareInfo.displayVolumes
        let mounts = Set(volumes.map(\.mount_point))
        let folders = store.scanLocations.filter { !mounts.contains($0.path) }
        return GeometryReader { proxy in
            ScrollView {
                VStack(alignment: .leading, spacing: 26) {
                    VStack(alignment: .leading, spacing: 6) {
                        Text("看看空间用在了哪里").font(.largeTitle.weight(.semibold))
                        Text("选择磁盘或文件夹开始分析，扫描过程中就可以双击进入任意目录。")
                            .foregroundStyle(.secondary)
                    }

                    VStack(alignment: .leading, spacing: 10) {
                        Text("磁盘").font(.headline)
                        LazyVGrid(columns: [GridItem(.adaptive(minimum: 260), spacing: 14)], spacing: 14) {
                            ForEach(volumes) { volume in
                                VolumeCard(volume: volume) { store.analyze(volume.mount_point) }
                            }
                        }
                    }

                    VStack(alignment: .leading, spacing: 10) {
                        Text("文件夹").font(.headline)
                        VStack(spacing: 0) {
                            ForEach(folders) { location in
                                LocationRow(name: location.name, detail: location.path.abbreviatedPath, icon: location.icon) {
                                    store.analyze(location.path)
                                }
                                Divider().padding(.leading, 46)
                            }
                            LocationRow(name: "选择其他文件夹…", detail: "也可以直接拖到这里", icon: "folder.badge.plus") {
                                store.chooseFolderAndScan()
                            }
                            .keyboardShortcut("o")
                        }
                        .padding(4)
                        .contentSurface()
                    }
                }
                .padding(DS.pagePadding)
                .frame(maxWidth: 720)
                .frame(maxWidth: .infinity, minHeight: proxy.size.height)
                .contentShape(Rectangle())
            }
            .fadesUnderToolbar()
        }
        .overlay {
            if isDropTarget {
                RoundedRectangle(cornerRadius: DS.heroRadius, style: .continuous)
                    .fill(.tint.opacity(0.06))
                    .strokeBorder(.tint, style: StrokeStyle(lineWidth: 2, dash: [8, 6]))
                    .padding(12)
                    .allowsHitTesting(false)
            }
        }
        .dropDestination(for: URL.self) { urls, _ in
            guard urls.count == 1, let url = urls.first, url.isFileURL,
                  (try? url.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) == true else {
                store.showBanner("请拖入一个文件夹或磁盘", isError: true)
                return false
            }
            store.analyze(url.path)
            return true
        } isTargeted: { isDropTarget = $0 }
    }
}

private struct VolumeCard: View {
    let volume: VolumeInfo
    let action: () -> Void
    @State private var isHovered = false

    var body: some View {
        let level = StatusLevel.disk(percent: volume.usage_percent)
        Button(action: action) {
            VStack(alignment: .leading, spacing: 10) {
                HStack(spacing: 8) {
                    Image(systemName: volume.is_internal ? "internaldrive.fill" : "externaldrive.fill")
                        .foregroundStyle(.secondary)
                    Text(volume.name).fontWeight(.medium)
                    Spacer(minLength: 4)
                    if level != .normal {
                        StatusChip(text: level == .critical ? "空间不足" : "空间偏低", color: level.color)
                    }
                }
                .frame(height: 20)
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Readout(ByteFormatter.string(from: volume.avail_bytes), size: 28)
                    Text("可用").foregroundStyle(.secondary)
                    Spacer(minLength: 4)
                    Text("共 \(ByteFormatter.string(from: volume.total_bytes))")
                        .font(.callout).foregroundStyle(.secondary).monospacedDigit()
                }
                UsageBar(fraction: Double(volume.usage_percent) / 100, level: level)
            }
            .lineLimit(1)
            .padding(16)
            .background(isHovered ? DS.hover : .clear, in: RoundedRectangle(cornerRadius: DS.radius, style: .continuous))
            .contentSurface()
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { isHovered = $0 }
        .help("分析 \(volume.name) 的空间占用")
    }
}

private struct LocationRow: View {
    let name: String
    let detail: String
    let icon: String
    let action: () -> Void
    @State private var isHovered = false

    var body: some View {
        Button(action: action) {
            HStack(spacing: 12) {
                Image(systemName: icon).foregroundStyle(.secondary).frame(width: 22)
                Text(name)
                Spacer()
                Text(detail).font(.callout).foregroundStyle(.secondary).truncationMode(.middle)
                Image(systemName: "chevron.forward")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.tertiary)
            }
            .lineLimit(1)
            .padding(.horizontal, 12)
            .frame(height: 38)
            .background(isHovered ? DS.hover : .clear, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { isHovered = $0 }
    }
}

// MARK: - Shared Item Menu

private struct TileMenu: View {
    let store: AppStore
    let tile: TreemapTile
    let onTrash: ([String: CleanupCandidate]) -> Void

    var body: some View {
        if tile.canOpen {
            Button(store.scanProgress.isScanning ? "优先扫描并打开" : "打开") {
                store.drillDown(to: tile)
            }
        }
        if !tile.is_aggregated_other && !tile.is_unscanned_space {
            Button("在访达中显示") { store.revealInFinder(tile.path) }
            Button("拷贝路径") {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(tile.path, forType: .string)
            }
        }
        if tile.isCheckable {
            let candidate = tile.candidate(threshold: store.aiConfidenceThreshold)
            let selectable = store.copyChecks.selectable(candidate)
            Divider()
            if tile.is_dir && tile.ai_verdict.canCompareCopy {
                Button("核对副本…") { store.chooseCopy(for: candidate) }
                    .disabled(store.copyChecks.status(for: candidate) == .checking || store.trashProgress != nil)
            }
            Button(store.checkedTreemapItems[tile.path] == nil ? "勾选" : "取消勾选") { store.toggleChecked(tile) }
                .disabled(!selectable)
            Button("移到废纸篓…", role: .destructive) { onTrash([tile.path: candidate]) }
                .disabled(!selectable || store.trashProgress != nil)
        }
    }
}

// MARK: - Canvas

private struct TreemapCanvas: View {
    @Environment(\.colorSchemeContrast) private var contrast
    @Environment(\.colorScheme) private var scheme
    let store: AppStore
    let response: TreemapQueryResponse
    let spotlight: TileGroup?
    let onTrash: ([String: CleanupCandidate]) -> Void

    var body: some View {
        GeometryReader { geo in
            Canvas { context, size in
                for tile in response.tiles {
                    var layer = context
                    if let spotlight, tile.group(mode: store.treemapColorMode) != spotlight { layer.opacity = 0.22 }
                    draw(tile, in: &layer, rect: rect(of: tile, in: size).insetBy(dx: 1.5, dy: 1.5))
                }
            }
            .contentShape(Rectangle())
            .onContinuousHover { phase in
                if case .active(let point) = phase {
                    let id = tile(at: point, in: geo.size)?.id
                    if store.hoveredTileId != id { store.hoveredTileId = id }
                } else {
                    store.hoveredTileId = nil
                }
            }
            .simultaneousGesture(
                SpatialTapGesture(count: 2).onEnded { event in
                    if let hit = tile(at: event.location, in: geo.size) { store.drillDown(to: hit) }
                }
            )
            .simultaneousGesture(
                SpatialTapGesture().onEnded { event in
                    store.selectedTile = tile(at: event.location, in: geo.size)
                }
            )
            .contextMenu {
                let hovered = response.tiles.first { $0.id == store.hoveredTileId }
                if let target = hovered ?? store.selectedTile, !target.is_unscanned_space {
                    TileMenu(store: store, tile: target, onTrash: onTrash)
                }
            }
            .onAppear { relayout(for: geo.size) }
            .onDisappear { store.hoveredTileId = nil }
            .onChange(of: geo.size) { _, size in relayout(for: size) }
            .accessibilityLabel("空间分布图，\(response.focus_name)")
        }
    }

    private func relayout(for size: CGSize) {
        let current = store.lastViewportSize
        let threshold: CGFloat = store.scanProgress.isScanning ? 8 : 2
        if abs(size.width - current.width) > threshold || abs(size.height - current.height) > threshold {
            store.reloadTreemapLayout(viewport: size)
        }
    }

    private func rect(of tile: TreemapTile, in size: CGSize) -> CGRect {
        let sx = size.width / max(store.treemapLayoutSize.width, 1)
        let sy = size.height / max(store.treemapLayoutSize.height, 1)
        return CGRect(
            x: tile.rect.x * sx, y: tile.rect.y * sy,
            width: tile.rect.width * sx, height: tile.rect.height * sy
        )
    }

    private func tile(at point: CGPoint, in size: CGSize) -> TreemapTile? {
        response.tiles.first { rect(of: $0, in: size).contains(point) }
    }

    private func draw(_ tile: TreemapTile, in context: inout GraphicsContext, rect: CGRect) {
        guard rect.width > 1, rect.height > 1 else { return }
        let group = tile.group(mode: store.treemapColorMode)
        let color = group.color
        let isHovered = store.hoveredTileId == tile.id
        let isSelected = store.selectedTile?.id == tile.id
        let isChecked = store.checkedTreemapItems[tile.path] != nil

        let large = (rect.width >= 143 && rect.height >= 98) || (rect.width >= 108 && rect.height >= 120)
        let narrow = rect.width < 184
        let radius = min(12, min(rect.width, rect.height) * 0.14)
        let shape = Path(roundedRect: rect, cornerRadius: radius, style: .continuous)

        if tile.is_unscanned_space {
            context.fill(shape, with: .color(.primary.opacity(0.035)))
            context.stroke(
                shape,
                with: .color(.primary.opacity(0.22)),
                style: StrokeStyle(lineWidth: 1.0, dash: [6, 5])
            )
        } else {
            // Lit from the top edge. Ticked and hovered tiles gain colour, not size.
            let base = (scheme == .dark ? 0.30 : 0.20) * (group == .other ? 0.6 : 1)
            let strength = base + (isChecked ? 0.18 : 0) + (isHovered ? 0.08 : 0)
            context.fill(shape, with: .linearGradient(
                Gradient(colors: [color.opacity(strength), color.opacity(strength * 0.66)]),
                startPoint: rect.origin, endPoint: CGPoint(x: rect.minX, y: rect.maxY)
            ))
            let border = contrast == .increased ? Color.primary.opacity(0.6) : color.opacity(isChecked ? 0.8 : 0.26)
            let outline = isSelected ? Color.primary.opacity(0.85) : (isHovered ? color.opacity(0.9) : border)
            let lineWidth: CGFloat = isSelected ? 2 : (isHovered || isChecked ? 1.5 : 0.75)
            context.stroke(Path(roundedRect: rect.insetBy(dx: lineWidth / 2, dy: lineWidth / 2),
                                cornerRadius: max(radius - lineWidth / 2, 0), style: .continuous),
                           with: .color(outline), lineWidth: lineWidth)
        }

        let inset: CGFloat = large ? (narrow ? 10 : 14) : 7
        let text = rect.insetBy(dx: inset, dy: large ? 13 : 6)
        let secondary = Color.primary.opacity(contrast == .increased ? 0.94 : 0.72)

        let isActivelyScanning = tile.is_scanning_subtree && !tile.is_unscanned_space
        let hasBadge = isChecked || isActivelyScanning || (large && !tile.isCheckable && !tile.is_aggregated_other && !tile.is_unscanned_space)
        let badgeWidth: CGFloat = hasBadge ? 19 : 0
        if hasBadge && text.width >= 14 && text.height >= 14 {
            let badgeIcon = isChecked
                ? "checkmark.circle.fill"
                : (isActivelyScanning ? "arrow.triangle.2.circlepath" : "lock.fill")
            context.draw(
                Text(Image(systemName: badgeIcon))
                    .font(.system(size: isChecked ? 15 : 12)).foregroundStyle(isChecked ? .primary : .secondary),
                at: CGPoint(x: text.maxX, y: text.minY + 9), anchor: .trailing
            )
        }
        guard text.width - badgeWidth > 34, text.height >= 15 else { return }
        let showIcon = large && rect.width >= 151
        if showIcon {
            context.draw(Text(Image(systemName: tile.symbol)).font(.system(size: 14)).foregroundStyle(color),
                         at: CGPoint(x: text.minX, y: text.minY + 9), anchor: .leading)
        }
        let iconWidth: CGFloat = showIcon ? 25 : 0
        let title = tile.is_unscanned_space ? "待扫描空间" : (tile.is_aggregated_other ? "其他" : tile.name)
        let titleSize: CGFloat = large ? (narrow ? 13 : 14) : 12
        context.draw(
            Text(title).font(.system(size: titleSize, weight: .semibold)).foregroundStyle(tile.is_unscanned_space ? secondary : .primary),
            in: CGRect(x: text.minX + iconWidth, y: text.minY, width: text.width - iconWidth - badgeWidth,
                       height: large ? 19 : 16)
        )
        let size = ByteFormatter.string(from: tile.size_bytes)
        if large {
            if text.height >= 120 && tile.is_dir {
                let count = "\(tile.file_count.formatted()) 个文件"
                context.draw(Text(count).font(.callout).foregroundStyle(secondary),
                             in: CGRect(x: text.minX + iconWidth, y: text.minY + 22,
                                        width: text.width - iconWidth, height: 17))
            }
            // Bigger tiles state their size more loudly, so the map reads at a glance.
            let amountSize: CGFloat = rect.width < 130 ? 18 : (narrow ? 21 : (rect.width >= 260 && rect.height >= 200 ? 30 : 24))
            let amount = context.resolve(Readout.styled(size, size: amountSize)
                .foregroundStyle(tile.is_unscanned_space ? secondary : .primary))
            let share = context.resolve(Text(String(format: "%.1f%%", tile.share_of_parent))
                .font(.system(size: 12, weight: .medium)).foregroundStyle(secondary))
            context.draw(amount, at: CGPoint(x: text.minX, y: text.maxY), anchor: .bottomLeading)
            let limit = CGSize(width: 180, height: 30)
            let fits = amount.measure(in: limit).width + share.measure(in: limit).width + 9 <= text.width
            context.draw(share, at: CGPoint(x: fits ? text.maxX : text.minX, y: text.maxY - (fits ? 2 : 25)),
                         anchor: fits ? .bottomTrailing : .bottomLeading)
        } else if text.height >= 33 {
            let amount = context.resolve(Text(size).font(.system(size: 11)).foregroundStyle(secondary))
            if amount.measure(in: CGSize(width: 160, height: 16)).width <= text.width {
                context.draw(amount, at: CGPoint(x: text.minX, y: text.minY + 17), anchor: .topLeading)
            }
        }
    }
}

// MARK: - Inspector

private struct TreemapInspector: View {
    @Bindable var store: AppStore
    let response: TreemapQueryResponse
    let onTrash: ([String: CleanupCandidate]) -> Void

    private var sortedTiles: [TreemapTile] {
        switch store.treemapSortMode {
        case .size:
            return response.tiles.sorted {
                if $0.is_unscanned_space != $1.is_unscanned_space {
                    return !$0.is_unscanned_space
                }
                return $0.size_bytes > $1.size_bytes
            }
        case .aiPriority:
            func priority(_ tile: TreemapTile) -> Double {
                if tile.is_unscanned_space { return -1 }
                return Double(tile.ai_verdict.reclaim_score) * log2(Double(max(tile.size_bytes, 1024)))
            }
            return response.tiles.sorted { priority($0) > priority($1) }
        }
    }

    private var selection: Binding<String?> {
        Binding(
            get: { store.selectedTile?.id },
            set: { id in store.selectedTile = response.tiles.first { $0.id == id } }
        )
    }

    var body: some View {
        VStack(spacing: 0) {
            Group {
                if let tile = store.selectedTile {
                    tileDetail(tile)
                } else {
                    folderSummary
                }
            }
            .frame(minWidth: 220, maxWidth: .infinity, alignment: .leading)
            .padding(18)

            Divider()

            HStack {
                Text("项目").font(.headline)
                Text(response.tiles.count.formatted()).foregroundStyle(.secondary).monospacedDigit()
                Spacer()
                Picker("排序", selection: $store.treemapSortMode) {
                    ForEach(TreemapSortMode.allCases) { Text($0.rawValue).tag($0) }
                }
                .pickerStyle(.menu)
                .labelsHidden()
                .fixedSize()
                .accessibilityLabel("排序")
                .help("按大小或可清理程度排序")
            }
            .padding(.horizontal, 16)
            .padding(.top, 12)
            .padding(.bottom, 4)

            ScrollViewReader { reader in
                List(sortedTiles, selection: selection) { tile in
                    row(tile)
                        .listRowSeparator(.hidden)
                        .id(tile.id)
                }
                .listStyle(.inset)
                .scrollContentBackground(.hidden)
                .onChange(of: store.selectedTile?.id) { _, id in
                    if let id { reader.scrollTo(id) }
                }
                .contextMenu(forSelectionType: String.self) { ids in
                    if let tile = response.tiles.first(where: { ids.contains($0.id) }), !tile.is_unscanned_space {
                        TileMenu(store: store, tile: tile, onTrash: onTrash)
                    }
                } primaryAction: { ids in
                    if let tile = response.tiles.first(where: { ids.contains($0.id) }) {
                        store.drillDown(to: tile)
                    }
                }
            }
        }
    }

    private var folderSummary: some View {
        let recommended = store.recommendedTiles
        let bytes = recommended.reduce(UInt64(0)) { $0 + $1.size_bytes }
        let allChecked = !recommended.isEmpty && recommended.allSatisfy { store.checkedTreemapItems[$0.path] != nil }

        return VStack(alignment: .leading, spacing: 10) {
            if recommended.isEmpty {
                Label(response.is_scanning ? "正在实时汇总目录…" : "暂无清理建议",
                      systemImage: response.is_scanning ? "arrow.triangle.2.circlepath" : "checkmark.circle")
                    .font(.headline)
                Text(response.is_scanning
                     ? "双击任意文件夹即可将扫描算力优先集中到该目录。"
                     : "选择项目查看详情，双击文件夹进入下一层。")
                    .foregroundStyle(.secondary)
            } else {
                Label("建议清理", systemImage: "sparkles").font(.headline)
                HStack(alignment: .firstTextBaseline) {
                    Readout(ByteFormatter.string(from: bytes), size: 32)
                    Spacer()
                    Button(allChecked ? "已勾选" : "勾选 \(recommended.count) 项") { store.checkRecommendedTiles() }
                        .disabled(allChecked)
                        .fixedSize()
                }
            }

            if response.breadcrumbs.count <= 1 && (response.volume_purgeable_bytes > 50_000_000 || response.volume_vm_bytes > 50_000_000) {
                VStack(alignment: .leading, spacing: 3) {
                    if response.volume_purgeable_bytes > 50_000_000 {
                        Text("APFS 系统可清除空间：\(ByteFormatter.string(from: response.volume_purgeable_bytes))")
                    }
                    if response.volume_vm_bytes > 50_000_000 {
                        Text("APFS 虚拟内存与休眠卷：\(ByteFormatter.string(from: response.volume_vm_bytes))")
                    }
                }
                .font(.caption)
                .foregroundStyle(.secondary)
            }
        }
        .monospacedDigit()
    }

    private func tileDetail(_ tile: TreemapTile) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            VStack(alignment: .leading, spacing: 5) {
                HStack {
                    Label(tile.name, systemImage: tile.symbol)
                        .font(.headline).lineLimit(1).truncationMode(.middle)
                        .help(tile.path.abbreviatedPath)
                    Spacer()
                    Button { store.selectedTile = nil } label: {
                        Label("关闭详情", systemImage: "xmark.circle.fill").labelStyle(.iconOnly)
                    }
                    .buttonStyle(.plain)
                    .foregroundStyle(.secondary)
                    .help("返回清理建议")
                }
                HStack(spacing: 4) {
                    Text(ByteFormatter.string(from: tile.size_bytes))
                    Text(String(format: "· %.1f%%", tile.share_of_parent))
                    if tile.latest_mtime > 0 {
                        Text("· \(ByteFormatter.relativeDays(unixTimestamp: tile.latest_mtime))修改")
                    }
                }
                .font(.callout)
                .foregroundStyle(.primary.opacity(0.74))
                .monospacedDigit()
                .lineLimit(1)

                if tile.shared_clone_bytes >= 10_000_000 {
                    Text("已自动去重 \(ByteFormatter.string(from: tile.shared_clone_bytes)) APFS 共享克隆块")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }

            VStack(alignment: .leading, spacing: 5) {
                HStack(spacing: 6) {
                    Circle().fill(tile.group(mode: .aiScore).color).frame(width: 8, height: 8)
                    Text(tile.is_unscanned_space ? "正在后台渐进扫描" : tile.verdict.label).fontWeight(.medium)
                }
                ForEach(tile.ai_verdict.reasons.prefix(2), id: \.self) { reason in
                    Text(reason)
                        .font(.callout)
                        .foregroundStyle(.primary.opacity(0.78))
                        .lineSpacing(2)
                        .lineLimit(3)
                        .help(reason)
                }
            }

            if tile.is_dir && tile.isCheckable && tile.ai_verdict.canCompareCopy {
                CopyCheckControls(store: store, item: tile.candidate(threshold: store.aiConfidenceThreshold))
            }
            if !tile.is_aggregated_other && !tile.is_unscanned_space {
                HStack {
                    if tile.canOpen {
                        Button(store.scanProgress.isScanning ? "优先扫描并打开" : "打开") {
                            store.drillDown(to: tile)
                        }
                    }
                    Button("在访达中显示") { store.revealInFinder(tile.path) }
                }
            }
        }
    }

    private func row(_ tile: TreemapTile) -> some View {
        let color = tile.group(mode: store.treemapColorMode).color
        let selected = store.selectedTile?.id == tile.id
        return HStack(spacing: 7) {
            if tile.isCheckable {
                Checkbox(
                    state: store.checkedTreemapItems[tile.path] != nil ? .on : .off,
                    label: tile.name,
                    action: { store.toggleChecked(tile) }
                )
                .disabled(!store.copyChecks.selectable(tile.candidate(threshold: store.aiConfidenceThreshold)))
            } else {
                Image(systemName: tile.is_unscanned_space ? "hourglass" : (tile.is_aggregated_other ? "ellipsis" : "lock.fill"))
                    .foregroundStyle(.primary.opacity(0.6))
                    .frame(width: 24, height: 24)
                    .accessibilityLabel(tile.verdict.label)
            }

            Image(systemName: tile.symbol)
                .font(.system(size: 15))
                .foregroundStyle(selected ? Color.primary : color)
                .frame(width: 18)
            VStack(alignment: .leading, spacing: 5) {
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Text(tile.name).fontWeight(.medium).lineLimit(1).truncationMode(.middle)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    if tile.is_scanning_subtree && !tile.is_unscanned_space {
                        Image(systemName: "arrow.triangle.2.circlepath")
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                    }
                    Text(ByteFormatter.string(from: tile.size_bytes))
                        .font(.callout).monospacedDigit().fixedSize()
                        .foregroundStyle(.primary.opacity(selected ? 1 : 0.85))
                }
                GeometryReader { geo in
                    Capsule().fill(.primary.opacity(selected ? 0.2 : 0.11))
                        .overlay(alignment: .leading) {
                            Capsule().fill(selected ? Color.primary : color)
                                .frame(width: geo.size.width * CGFloat(min(max(tile.share_of_parent, 0), 100)) / 100)
                        }
                }
                .frame(height: 3)
                .accessibilityHidden(true)
            }
            .padding(.vertical, 6)
        }
        .contentShape(Rectangle())
        .background {
            if !selected && store.hoveredTileId == tile.id {
                RoundedRectangle(cornerRadius: 7, style: .continuous)
                    .fill(color.opacity(0.13))
                    .padding(.horizontal, -5)
            }
        }
        .onHover { inside in
            if inside { store.hoveredTileId = tile.id }
            else if store.hoveredTileId == tile.id { store.hoveredTileId = nil }
        }
        .help("\(tile.path.abbreviatedPath) · \(String(format: "%.1f%%", tile.share_of_parent))")
    }
}
