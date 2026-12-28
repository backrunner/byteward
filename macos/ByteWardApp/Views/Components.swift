import SwiftUI

// MARK: - Numbers

/// A measurement with a quieter unit, so the digits carry the weight: 268 GB, 41%, 5.5 MB/s.
struct Readout: View {
    let text: String
    let size: CGFloat

    init(_ text: String, size: CGFloat) {
        self.text = text
        self.size = size
    }

    var body: some View {
        Self.styled(text, size: size)
            .lineLimit(1)
            .minimumScaleFactor(0.7)
            .accessibilityLabel(text)
    }

    /// Also used by the treemap, which draws text into a canvas.
    static func styled(_ text: String, size: CGFloat) -> Text {
        let parts = split(text)
        let value = Text(parts.value).font(.system(size: size, weight: .semibold, design: .rounded))
        guard !parts.unit.isEmpty else { return value }
        let unit = Text(parts.unit)
            .font(.system(size: max(10, size * 0.54), weight: .semibold, design: .rounded))
            .foregroundStyle(.secondary)
        return Text("\(value)\u{2009}\(unit)")
    }

    static func split(_ text: String) -> (value: String, unit: String) {
        let value = text.prefix { $0.isNumber || $0 == "." || $0 == "," }
        guard !value.isEmpty else { return (text, "") }
        return (String(value), text.dropFirst(value.count).trimmingCharacters(in: .whitespaces))
    }
}

/// A colour key beside a label and its value.
struct LegendStat: View {
    let title: String
    let value: String
    let color: Color

    var body: some View {
        HStack(spacing: 9) {
            Capsule().fill(color).frame(width: 3, height: 28)
            VStack(alignment: .leading, spacing: 1) {
                Text(title).font(.caption).foregroundStyle(.secondary)
                Text(value).font(.system(.body, design: .rounded, weight: .semibold)).monospacedDigit()
            }
        }
        .lineLimit(1)
        .fixedSize()
        .accessibilityElement(children: .combine)
    }
}

/// Short state label. The icon carries the colour; the words stay readable.
struct StatusChip: View {
    let text: String
    var symbol = "exclamationmark.triangle.fill"
    let color: Color

    var body: some View {
        HStack(spacing: 4) {
            Image(systemName: symbol).foregroundStyle(color)
            Text(text)
        }
        .font(.caption.weight(.semibold))
        .lineLimit(1)
        .fixedSize()
        .padding(.horizontal, 8)
        .padding(.vertical, 3)
        .background(color.opacity(0.14), in: Capsule())
        .accessibilityElement(children: .combine)
    }
}

/// Label on the left, value on the right. `key` ties the row to its line in the chart above.
struct DetailRow: View {
    let label: String
    let value: String
    let key: Color?

    init(_ label: String, _ value: String, key: Color? = nil) {
        self.label = label
        self.value = value
        self.key = key
    }

    var body: some View {
        HStack {
            if let key {
                Capsule().fill(key).frame(width: 12, height: 3)
            }
            Text(label).foregroundStyle(.secondary)
            Spacer(minLength: 24)
            Text(value).monospacedDigit()
        }
        .accessibilityElement(children: .combine)
    }
}

// MARK: - Meters

/// Fraction of a volume in use. The fill carries urgency, which is also stated in text.
struct UsageBar: View {
    let fraction: Double
    var level: StatusLevel = .normal
    var height: CGFloat = 6

    var body: some View {
        GeometryReader { geo in
            Capsule().fill(level.color.opacity(0.16))
                .overlay(alignment: .leading) {
                    Capsule().fill(level.color.gradient)
                        .frame(width: geo.size.width * min(max(fraction, 0), 1))
                }
        }
        .frame(height: height)
        .accessibilityHidden(true)
    }
}

/// One whole split into parts. Anything not covered by a part shows as track.
struct SegmentedMeter: View {
    struct Part: Identifiable {
        let id: String
        let value: Double
        let color: Color
    }

    let parts: [Part]
    let total: Double
    var height: CGFloat = 8
    /// When set, every other part fades back.
    var emphasized: String? = nil

    var body: some View {
        GeometryReader { geo in
            let visible = parts.filter { $0.value > 0 }
            let gap: CGFloat = 2
            let hasTrack = visible.reduce(0) { $0 + $1.value } < total * 0.999
            let room = max(geo.size.width - gap * CGFloat(visible.count - (hasTrack ? 0 : 1)), 0)
            HStack(spacing: gap) {
                ForEach(visible) { part in
                    Rectangle()
                        .fill(part.color)
                        .opacity(emphasized == nil || emphasized == part.id ? 1 : 0.25)
                        .frame(width: max(2, room * CGFloat(min(part.value / max(total, 1), 1))))
                }
                if hasTrack || visible.isEmpty { Rectangle().fill(DS.track) }
            }
            .frame(width: geo.size.width, alignment: .leading)
            .clipShape(Capsule())
        }
        .frame(height: height)
        .accessibilityHidden(true)
    }
}

// MARK: - Dials

/// Fine graduations around a dial, with a longer mark at each quarter.
private struct DialTicks: View {
    var count = 72

    var body: some View {
        Canvas { context, size in
            let center = CGPoint(x: size.width / 2, y: size.height / 2)
            let outer = min(size.width, size.height) / 2
            for index in 0..<count {
                let major = index % (count / 4) == 0
                let angle = 2 * Double.pi * Double(index) / Double(count) - .pi / 2
                let inner = outer - (major ? 6 : 3.5)
                var tick = Path()
                tick.move(to: CGPoint(x: center.x + cos(angle) * inner, y: center.y + sin(angle) * inner))
                tick.addLine(to: CGPoint(x: center.x + cos(angle) * outer, y: center.y + sin(angle) * outer))
                context.stroke(tick, with: .color(.primary.opacity(major ? 0.42 : 0.16)), lineWidth: 1)
            }
        }
        .accessibilityHidden(true)
    }
}

/// Used space, with the part that can be cleaned shown as its own arc.
struct CapacityDial: View {
    let percent: Float
    /// Share of the whole disk, 0...1.
    var reclaimable: Double = 0
    let diameter: CGFloat
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        let usage = percent.isFinite ? min(max(percent, 0), 100) : 0
        let used = CGFloat(usage) / 100
        let split = used - CGFloat(min(max(reclaimable, 0), Double(used)))
        let lineWidth = diameter * 0.07
        let radius = diameter / 2 - 11 - lineWidth / 2

        ZStack {
            DialTicks()
            Circle().stroke(DS.track, lineWidth: lineWidth).frame(width: radius * 2, height: radius * 2)
            Group {
                DialArc(start: 0, end: split, radius: radius, lineWidth: lineWidth,
                        color: StatusLevel.disk(percent: usage).color)
                DialArc(start: split, end: used, radius: radius, lineWidth: lineWidth, color: Palette.aqua)
            }
            VStack(spacing: 0) {
                Readout("\(Int(usage.rounded()))%", size: diameter * 0.225)
                Text("已用").font(.callout.weight(.medium)).foregroundStyle(.secondary)
            }
        }
        .frame(width: diameter, height: diameter)
        .animation(reduceMotion ? nil : .smooth(duration: 0.4), value: used)
        .animation(reduceMotion ? nil : .smooth(duration: 0.4), value: split)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("磁盘已用空间")
        .accessibilityValue("\(Int(usage.rounded()))%")
    }
}

/// An arc with round ends that stays inside its own range, leaving a gap to its neighbours.
private struct DialArc: View {
    let start: CGFloat
    let end: CGFloat
    let radius: CGFloat
    let lineWidth: CGFloat
    let color: Color

    var body: some View {
        // Subtract both cap angles so a nearly full disk still has a visible gap.
        let inset = asin(lineWidth / (2 * radius)) / (2 * .pi) + 1 / (2 * .pi * radius)
        let length = end - start
        ZStack {
            if length >= 1 {
                Circle().stroke(color, lineWidth: lineWidth)
            } else if length > 2 * inset {
                Circle()
                    .trim(from: start + inset, to: end - inset)
                    .stroke(color.gradient, style: StrokeStyle(lineWidth: lineWidth, lineCap: .round))
                    .rotationEffect(.degrees(-90))
            } else if length > 0 {
                // The whole segment is shorter than its own round ends.
                let dot = max(2, min(lineWidth, 2 * radius * sin(.pi * length)))
                Circle().fill(color)
                    .frame(width: dot, height: dot)
                    .offset(y: -radius)
                    .rotationEffect(.degrees(360 * Double(start + length / 2)))
            }
        }
        .frame(width: radius * 2, height: radius * 2)
    }
}

/// Indeterminate progress in the same shape as the capacity dial.
struct ScanDial<Content: View>: View {
    var diameter: CGFloat = 208
    @ViewBuilder let content: () -> Content
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        let lineWidth: CGFloat = 5
        let ring = diameter - 26
        ZStack {
            DialTicks()
            Circle().stroke(DS.track, lineWidth: lineWidth).frame(width: ring, height: ring)
            // Driven by the clock: a repeating animation would also capture the first layout pass.
            TimelineView(.animation(minimumInterval: 1 / 30, paused: reduceMotion)) { timeline in
                let turn = reduceMotion ? 0 : timeline.date.timeIntervalSinceReferenceDate.truncatingRemainder(dividingBy: 1.6) / 1.6
                Circle()
                    .trim(from: 0, to: 0.3)
                    .stroke(
                        AngularGradient(colors: [Palette.azure.opacity(0), Palette.azure, Palette.aqua], center: .center,
                                        startAngle: .zero, endAngle: .degrees(108)),
                        style: StrokeStyle(lineWidth: lineWidth, lineCap: .round)
                    )
                    .rotationEffect(.degrees(360 * turn - 90))
            }
            .frame(width: ring, height: ring)
            .accessibilityHidden(true)
            VStack(spacing: 3) { content() }
                .frame(width: ring - 40)
        }
        .frame(width: diameter, height: diameter)
    }
}

// MARK: - Trends

/// Recent history, newest sample at the right edge. Starts empty and fills from the right.
/// Both series share one scale.
struct SparklineView: View {
    let values: [Double]
    var secondary: [Double] = []
    var maxValue: Double? = nil
    var tint: Color = Palette.azure
    var compact = false
    /// Sample to mark instead of the newest one.
    var cursor: Int? = nil

    private var inset: CGFloat { compact ? 2 : 4 }

    /// Index of the sample nearest to `x`, for hover readouts.
    static func index(at x: CGFloat, width: CGFloat, count: Int) -> Int? {
        guard count > 0, width > 8 else { return nil }
        let step = (width - 8) / CGFloat(AppStore.historyCapacity - 1)
        let fromEnd = Int(((width - 4 - x) / step).rounded())
        return min(max(count - 1 - fromEnd, 0), count - 1)
    }

    var body: some View {
        Canvas { context, size in
            guard !values.isEmpty, size.width > 2 * inset, size.height > 2 * inset else { return }
            let peak = maxValue ?? max(max(values.max() ?? 1, secondary.max() ?? 0) * 1.15, 1)
            let step = (size.width - 2 * inset) / CGFloat(AppStore.historyCapacity - 1)
            let endX = size.width - inset

            func points(_ series: [Double]) -> [CGPoint] {
                series.enumerated().map { index, value in
                    CGPoint(x: endX - step * CGFloat(series.count - 1 - index),
                            y: size.height - inset - CGFloat(min(max(value / peak, 0), 1)) * (size.height - 2 * inset))
                }
            }
            func line(_ points: [CGPoint]) -> Path {
                var path = Path()
                for (index, point) in points.enumerated() {
                    if index == 0 {
                        path.move(to: point)
                    } else if compact {
                        path.addLine(to: point)
                    } else {
                        // Ease short segments without overshooting either measured value.
                        let last = points[index - 1]
                        path.addCurve(to: point, control1: CGPoint(x: last.x + step * 0.35, y: last.y),
                                      control2: CGPoint(x: point.x - step * 0.35, y: point.y))
                    }
                }
                return path
            }

            if !compact {
                var base = Path()
                base.move(to: CGPoint(x: inset, y: size.height - 0.5))
                base.addLine(to: CGPoint(x: endX, y: size.height - 0.5))
                context.stroke(base, with: .color(.primary.opacity(0.12)), lineWidth: 1)
            }
            if !secondary.isEmpty {
                context.stroke(line(points(secondary)), with: .color(DS.secondaryLine),
                               style: StrokeStyle(lineWidth: 1.3, lineCap: .round, lineJoin: .round))
            }

            let main = points(values)
            let trace = line(main)
            var area = trace
            area.addLine(to: CGPoint(x: endX, y: size.height))
            area.addLine(to: CGPoint(x: main[0].x, y: size.height))
            area.closeSubpath()
            context.fill(area, with: .linearGradient(Gradient(colors: [tint.opacity(0.18), tint.opacity(0)]),
                                                     startPoint: .zero, endPoint: CGPoint(x: 0, y: size.height)))
            context.stroke(trace, with: .color(tint),
                           style: StrokeStyle(lineWidth: compact ? 1.4 : 1.8, lineCap: .round, lineJoin: .round))

            let marked = main[min(max(cursor ?? main.count - 1, 0), main.count - 1)]
            if cursor != nil {
                var rule = Path()
                rule.move(to: CGPoint(x: marked.x, y: 0))
                rule.addLine(to: CGPoint(x: marked.x, y: size.height))
                context.stroke(rule, with: .color(.primary.opacity(0.28)), lineWidth: 1)
            }
            let r: CGFloat = compact ? 1.8 : 3
            let dot = CGRect(x: marked.x - r, y: marked.y - r, width: 2 * r, height: 2 * r)
            if !compact {
                context.fill(Path(ellipseIn: dot.insetBy(dx: -2, dy: -2)), with: .color(Palette.card))
            }
            context.fill(Path(ellipseIn: dot), with: .color(tint))
        }
        .accessibilityHidden(true)
    }
}

/// Larger trend for a metric's detail panel. Hover to read any sample.
struct HistoryChart: View {
    let values: [Double]
    var secondary: [Double] = []
    var maxValue: Double? = nil
    let tint: Color
    let label: (Int) -> String
    @State private var cursor: Int?

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            GeometryReader { geo in
                SparklineView(values: values, secondary: secondary, maxValue: maxValue, tint: tint, cursor: cursor)
                    .contentShape(Rectangle())
                    .onContinuousHover { phase in
                        if case .active(let point) = phase {
                            cursor = SparklineView.index(at: point.x, width: geo.size.width, count: values.count)
                        } else {
                            cursor = nil
                        }
                    }
            }
            .frame(height: 72)
            Text(cursor.flatMap { $0 < values.count ? label($0) : nil } ?? "移到图表上查看历史数值")
                .font(.caption)
                .foregroundStyle(.secondary)
                .monospacedDigit()
        }
    }
}

/// What clicking a metric opens: its history, then the numbers behind it.
struct MetricDetail<Rows: View>: View {
    let kind: ActivityKind
    let title: String
    let history: [Double]
    var secondary: [Double] = []
    var maxValue: Double? = nil
    var tint: Color? = nil
    let label: (Int) -> String
    @ViewBuilder let rows: () -> Rows

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Label(title, systemImage: kind.symbol).font(.headline)
            HistoryChart(values: history, secondary: secondary, maxValue: maxValue, tint: tint ?? kind.color, label: label)
            Divider()
            rows()
        }
        .padding(16)
        .frame(width: 300)
    }
}

// MARK: - Controls

enum CheckState {
    case off, mixed, on
}

/// Checkbox with a mixed state and a comfortable click target.
struct Checkbox: View {
    @Environment(\.controlActiveState) private var activeState
    let state: CheckState
    let label: String
    let action: () -> Void

    var body: some View {
        // A mixed group has a single, rule-aware action (recent files are
        // skipped). A multi-binding Toggle would independently edit every item.
        if state == .mixed {
            Button(action: action) {
                // Drawn to match the system checkbox beside it, including its grey look in inactive windows.
                RoundedRectangle(cornerRadius: 4.5, style: .continuous)
                    .fill(activeState == .inactive ? AnyShapeStyle(DS.track) : AnyShapeStyle(.tint))
                    .frame(width: 16, height: 16)
                    .overlay {
                        Capsule()
                            .fill(activeState == .inactive ? Color.primary : .white)
                            .frame(width: 8, height: 2)
                    }
                    .frame(width: 24, height: 24)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel(label)
            .accessibilityValue("部分勾选")
        } else {
            Toggle(label, isOn: Binding(get: { state == .on }, set: { _ in action() }))
                .toggleStyle(.checkbox)
                .labelsHidden()
                .frame(width: 24, height: 24)
        }
    }
}

/// A filter that is either on or off. Used in one row above the content it scopes.
struct FilterChip: View {
    let title: String
    let isOn: Bool
    let action: () -> Void
    @State private var isHovered = false

    var body: some View {
        Button(action: action) {
            Text(title)
                .font(.callout.weight(isOn ? .semibold : .regular))
                .foregroundStyle(isOn ? AnyShapeStyle(Palette.canvas) : AnyShapeStyle(.primary))
                .lineLimit(1)
                .padding(.horizontal, 12)
                .frame(height: 28)
                .background(isOn ? Color.primary.opacity(0.88) : (isHovered ? DS.track : DS.hover), in: Capsule())
                .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .onHover { isHovered = $0 }
        .accessibilityAddTraits(isOn ? .isSelected : [])
    }
}

// MARK: - Selection & Feedback

/// The one place anything gets deleted from: what is ticked, how big it is, and a single action.
struct SelectionBar: View {
    let count: Int
    let bytes: UInt64
    let progress: (done: Int, total: Int)?
    var hiddenCount = 0
    var verticalInset: CGFloat = 12
    let onClear: () -> Void
    let onTrash: () -> Void

    var body: some View {
        HStack(spacing: 10) {
            if let progress {
                ProgressView(value: Double(progress.done), total: Double(max(progress.total, 1)))
                    .frame(maxWidth: 160)
                Text("正在移到废纸篓 \(progress.done)/\(progress.total)")
                    .foregroundStyle(.secondary)
            } else {
                ViewThatFits(in: .horizontal) {
                    HStack(spacing: 10) {
                        Readout(ByteFormatter.string(from: bytes), size: 20).fixedSize()
                        Text("已选 \(count) 项").foregroundStyle(.secondary)
                        if hiddenCount > 0 {
                            Text("含 \(hiddenCount) 项未显示").foregroundStyle(.secondary).font(.callout)
                        }
                    }
                    VStack(alignment: .leading, spacing: 2) {
                        Text(ByteFormatter.string(from: bytes)).font(.headline)
                        Text("已选 \(count) 项").foregroundStyle(.secondary).font(.caption)
                    }
                }
                Spacer(minLength: 0)
                Button(action: onClear) {
                    ViewThatFits(in: .horizontal) {
                        Text("取消选择")
                        Image(systemName: "xmark.circle")
                    }
                }
                .buttonStyle(.borderless)
                .accessibilityLabel("取消选择")
                .disabled(count == 0)
                Button("移到废纸篓…", action: onTrash)
                    .buttonStyle(.borderedProminent)
                    .disabled(count == 0)
                    .fixedSize()
            }
        }
        .monospacedDigit()
        .controlSize(.large)
        .padding(.leading, 18)
        .padding(.trailing, 10)
        .frame(maxWidth: 580, minHeight: 54)
        .floatingControls()
        .padding(.horizontal, 16)
        .padding(.vertical, verticalInset)
        .frame(maxWidth: .infinity)
    }
}

extension View {
    /// Shared confirmation for every "move to Trash" action.
    func trashConfirmation(
        isPresented: Binding<Bool>,
        count: Int,
        bytes: UInt64,
        hiddenCount: Int = 0,
        copyCount: Int = 0,
        unverifiedBuildCount: Int = 0,
        action: @escaping () -> Void
    ) -> some View {
        var message = hiddenCount > 0 ? "其中 \(hiddenCount) 项不在当前筛选结果中，也会移到废纸篓。" : ""
        if unverifiedBuildCount > 0 {
            message += "其中 \(unverifiedBuildCount) 项构建产物有匹配源码，未核对副本。手动改动可能无法通过重建恢复。"
        }
        if copyCount > 0 {
            message += "将再次逐字节核对 \(copyCount) 项的本机副本。内容不同或无法核对的项目会跳过。"
        }
        message += "清倒废纸篓之前，可以在访达中放回原处。"
        return confirmationDialog(
            "将 \(count) 项（\(ByteFormatter.string(from: bytes))）移到废纸篓？",
            isPresented: isPresented,
            titleVisibility: .visible
        ) {
            Button("移到废纸篓", role: .destructive, action: action)
            Button("取消", role: .cancel) {}
        } message: {
            Text(message)
        }
    }
}

struct ToastView: View {
    let toast: ToastMessage
    let onOpenTrash: () -> Void
    let onDismiss: () -> Void

    var body: some View {
        HStack(spacing: 10) {
            Image(systemName: toast.isError ? "exclamationmark.triangle.fill" : "checkmark.circle.fill")
                .foregroundStyle(toast.isError ? Palette.ember : Palette.aqua)
            Text(toast.text)
            if toast.offersTrash {
                Button("打开废纸篓", action: onOpenTrash)
                    .buttonStyle(.link)
            }
            Button(action: onDismiss) {
                Image(systemName: "xmark")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.secondary)
                    .frame(width: 20, height: 20)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel("关闭")
        }
        .padding(.leading, 14)
        .padding(.trailing, 8)
        .padding(.vertical, 8)
        .floatingControls()
        .padding(.horizontal, 16)
    }
}
