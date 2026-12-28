import SwiftUI

/// Separate from the checkbox so opening the chooser never selects a path.
struct CopyCheckControls: View {
    let store: AppStore
    let item: CleanupCandidate

    var body: some View {
        let status = store.copyChecks.status(for: item)
        VStack(alignment: .leading, spacing: 3) {
            if let status {
                switch status {
                case .checking:
                    HStack(spacing: 5) {
                        ProgressView().controlSize(.mini)
                        Text("正在本机逐字节核对…")
                    }
                case .matched:
                    Label {
                        Text("普通文件内容一致，移动前将再次核对")
                    } icon: {
                        Image(systemName: "checkmark.circle").foregroundStyle(Palette.aqua)
                    }
                case .blocked(let reason):
                    Label {
                        Text(verbatim: reason)
                            .lineLimit(3)
                            .truncationMode(.middle)
                    } icon: {
                        Image(systemName: "exclamationmark.triangle").foregroundStyle(Palette.ember)
                    }
                    .help(Text(verbatim: reason))
                }
                if let reference = store.copyChecks.reference(for: item.path) {
                    Text(verbatim: "副本  \(reference.abbreviatedPath)")
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                        .help(Text(verbatim: reference))
                }
            }
            if status != .checking {
                HStack(spacing: 12) {
                    Button(status == nil ? "核对副本…" : "重新核对…") { store.chooseCopy(for: item) }
                        .help("选择已保存的独立副本或干净重建的目录。仅比较本机普通文件的路径和内容，不判断备份来源。")
                    if status != nil {
                        Button("清除核对结果") { store.clearCopyCheck(item.path) }
                            .help("同时取消勾选。再次勾选或扫描时，将不再核对该副本。")
                    }
                }
                .buttonStyle(.link)
                .disabled(store.trashProgress != nil)
            }
        }
        .font(.caption)
        .fixedSize(horizontal: false, vertical: true)
    }
}
