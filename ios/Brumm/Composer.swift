// The growing message field with a round send button, pinned above the keyboard.

import SwiftUI

struct Composer: View {
    @Binding var draft: String
    var focus: FocusState<Bool>.Binding
    let send: (String) -> Void

    private static let maxLines = 6
    private static let fieldRadius: CGFloat = 20

    private var message: String { draft.trimmingCharacters(in: .whitespacesAndNewlines) }

    var body: some View {
        HStack(alignment: .bottom, spacing: 8) {
            TextField("Message", text: $draft, axis: .vertical)
                .focused(focus)
                .lineLimit(1...Self.maxLines)
                .padding(.horizontal, 14)
                .padding(.vertical, 10)
                .frame(minHeight: BrummTheme.touchTarget)
                .background(BrummTheme.input, in: RoundedRectangle(cornerRadius: Self.fieldRadius))
            if !message.isEmpty {
                Button("Send", systemImage: "arrow.up") { send(message) }
                    .labelStyle(.iconOnly)
                    .font(.body.weight(.semibold))
                    .foregroundStyle(BrummTheme.background)
                    .frame(width: BrummTheme.touchTarget, height: BrummTheme.touchTarget)
                    .background(BrummTheme.accent, in: Circle())
                    .transition(.scale.combined(with: .opacity))
            }
        }
        .animation(.snappy(duration: 0.2), value: message.isEmpty)
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(BrummTheme.sidebar)
    }
}
