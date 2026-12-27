import AppKit
import SwiftUI

// MARK: - Tokens

// Keep glass on controls that float above content. Charts and grouped rows
// use solid, appearance-aware surfaces so values stay legible as they update.
enum DS {
    static let heroRadius: CGFloat = 24
    static let radius: CGFloat = 16
    static let innerRadius: CGFloat = 9
    static let pagePadding: CGFloat = 24
    static let hover = Color.primary.opacity(0.05)
    static let track = Color.primary.opacity(0.09)
    /// Second line of a two-line chart (upload, write), behind the coloured one.
    static let secondaryLine = Color.primary.opacity(0.34)
}

/// Every data colour in the app. Light and dark steps are chosen separately.
/// Sets that share one chart (verdicts, cleaning tiers, storage, memory, metric tiles)
/// were checked for colour-blind separation, so re-validate before changing a hue.
enum Palette {
    static let canvas = dynamic(0xF5F6F8, 0x0E0F12)
    static let card = dynamic(0xFFFFFF, 0x17181C)

    static let azure = dynamic(0x1F78F0, 0x3F8FF5)
    static let aqua = dynamic(0x00A88A, 0x12B397)
    static let ember = dynamic(0xEE7420, 0xE8762A)
    static let violet = dynamic(0x7A52E6, 0x9580F2)
    static let rose = dynamic(0xD9488C, 0xE0508E)
    static let cyan = dynamic(0x0B95C9, 0x1A9FD0)
    static let gold = dynamic(0xF2A600, 0xD28E05)
    static let leaf = dynamic(0x008A17, 0x0AAC23)
    static let slate = dynamic(0x7C8594, 0x8A919E)
    /// Reserved for "act now" states. Always paired with an icon and text.
    static let critical = dynamic(0xDC3C3D, 0xEB6263)

    private static func dynamic(_ light: UInt32, _ dark: UInt32) -> Color {
        Color(nsColor: NSColor(name: nil) { appearance in
            let hex = appearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua ? dark : light
            return NSColor(
                srgbRed: CGFloat((hex >> 16) & 0xFF) / 255,
                green: CGFloat((hex >> 8) & 0xFF) / 255,
                blue: CGFloat(hex & 0xFF) / 255,
                alpha: 1
            )
        })
    }
}

// MARK: - Surfaces

private struct ContentSurface: ViewModifier {
    @Environment(\.colorSchemeContrast) private var contrast
    let radius: CGFloat

    func body(content: Content) -> some View {
        let shape = RoundedRectangle(cornerRadius: radius, style: .continuous)
        content
            .background(Palette.card, in: shape)
            .overlay {
                shape.strokeBorder(.primary.opacity(contrast == .increased ? 0.35 : 0.075), lineWidth: 1)
                    .allowsHitTesting(false)
            }
    }
}

extension View {
    func contentSurface(radius: CGFloat = DS.radius) -> some View {
        modifier(ContentSurface(radius: radius))
    }

    /// The plane every page sits on. It continues under the toolbar; see `applyMainWindowStyle`.
    func pageCanvas() -> some View {
        background(Palette.canvas.ignoresSafeArea())
    }

    /// Scrolled content fades out before it reaches the toolbar, so titles stay readable
    /// without a visible bar.
    func fadesUnderToolbar() -> some View {
        overlay(alignment: .top) {
            GeometryReader { geo in
                let height = geo.safeAreaInsets.top + 8
                LinearGradient(stops: [
                    .init(color: Palette.canvas, location: 0),
                    .init(color: Palette.canvas, location: max(0, 1 - 20 / height)),
                    .init(color: Palette.canvas.opacity(0), location: 1)
                ], startPoint: .top, endPoint: .bottom)
                .frame(height: height)
                .offset(y: -geo.safeAreaInsets.top)
            }
            .allowsHitTesting(false)
            .accessibilityHidden(true)
        }
    }

    // Let the system sidebar refract the adjacent content without expanding
    // the interactive canvas or changing its coordinate space.
    @ViewBuilder func extendBehindSidebar() -> some View {
        if #available(macOS 26, *) {
            backgroundExtensionEffect()
        } else {
            self
        }
    }

    @ViewBuilder func floatingControls() -> some View {
        if #available(macOS 26, *) {
            glassEffect(.regular, in: Capsule())
        } else {
            background(.regularMaterial, in: Capsule())
                .shadow(color: .black.opacity(0.12), radius: 10, y: 3)
        }
    }
}

// MARK: - Metric Identity

enum ActivityKind {
    case cpu, memory, gpu, temperature, fan, network, disk

    var symbol: String {
        switch self {
        case .cpu: return "cpu"
        case .memory: return "memorychip"
        case .gpu: return "square.3.layers.3d"
        case .temperature: return "thermometer.medium"
        case .fan: return "fan"
        case .network: return "arrow.up.arrow.down"
        case .disk: return "internaldrive"
        }
    }

    var color: Color {
        switch self {
        case .cpu: return Palette.azure
        case .memory: return Palette.rose
        case .gpu: return Palette.cyan
        case .temperature: return Palette.ember
        case .fan: return Palette.slate
        case .network: return Palette.violet
        case .disk: return Palette.aqua
        }
    }
}

// MARK: - Status Level

enum StatusLevel {
    case normal, warning, critical

    var color: Color {
        switch self {
        case .normal: return Palette.azure
        case .warning: return Palette.ember
        case .critical: return Palette.critical
        }
    }

    static func disk(percent: Float) -> StatusLevel {
        percent >= 90 ? .critical : (percent >= 80 ? .warning : .normal)
    }

    static func temperature(celsius: Float) -> StatusLevel {
        celsius >= 100 ? .critical : (celsius >= 90 ? .warning : .normal)
    }

    static func memory(pressure: UInt32) -> StatusLevel {
        pressure >= 4 ? .critical : (pressure >= 2 ? .warning : .normal)
    }
}

// MARK: - Space Groups

/// How the space view buckets items: by cleaning advice, or by file type.
/// The treemap, its legend and the inspector all read colour and name from here.
enum TileGroup: String, CaseIterable, Identifiable {
    case clean, review, keep
    case cache, archive, code, data, document, media, build
    case other

    var id: String { rawValue }

    static func all(for mode: TreemapColorMode) -> [TileGroup] {
        switch mode {
        case .aiScore: return [.clean, .review, .keep, .other]
        case .category: return [.cache, .archive, .code, .data, .document, .media, .build, .other]
        }
    }

    var name: String {
        switch self {
        case .clean: return "可以清理"
        case .review: return "请先确认"
        case .keep: return "建议保留"
        case .cache: return "缓存"
        case .archive: return "归档"
        case .code: return "代码"
        case .data: return "数据"
        case .document: return "文稿"
        case .media: return "媒体"
        case .build: return "构建"
        case .other: return "其他"
        }
    }

    var color: Color {
        switch self {
        case .clean, .cache: return Palette.aqua
        case .review, .archive: return Palette.ember
        case .keep, .document: return Palette.violet
        case .code: return Palette.azure
        case .data: return Palette.gold
        case .media: return Palette.rose
        case .build: return Palette.leaf
        case .other: return Palette.slate
        }
    }
}

extension TreemapTile {
    func group(mode: TreemapColorMode) -> TileGroup {
        if is_unscanned_space || is_aggregated_other { return .other }
        switch mode {
        case .category:
            let group = TileGroup(rawValue: category) ?? .other
            return TileGroup.all(for: .category).contains(group) ? group : .other
        case .aiScore:
            switch verdict {
            case .clean, .rebuildable: return .clean
            case .review: return .review
            default: return .keep
            }
        }
    }

    var symbol: String {
        if is_unscanned_space { return "rectangle.dashed" }
        return is_aggregated_other ? "square.stack.3d.up.fill" : (is_dir ? "folder.fill" : "doc.fill")
    }
}
