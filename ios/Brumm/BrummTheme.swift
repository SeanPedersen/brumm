// Brumm's desktop palette and reusable iPhone chat chrome.

import SwiftUI

extension UIApplication {
    /// Hides the keyboard of whichever field has focus, e.g. the chat search when a chat opens.
    func dismissKeyboard() {
        sendAction(#selector(UIResponder.resignFirstResponder), to: nil, from: nil, for: nil)
    }
}

struct UnreadBadge: View {
    let count: Int
    private static let height: CGFloat = 20

    var body: some View {
        Text(count, format: .number)
            .font(.caption.weight(.semibold).monospacedDigit())
            .foregroundStyle(.white)
            .padding(.horizontal, 6)
            .frame(minWidth: Self.height, minHeight: Self.height)
            .background(BrummTheme.accent, in: Capsule())
            .accessibilityLabel("\(count) unread")
    }
}

enum BrummTheme {
    static let sidebar = Color(red: 23 / 255, green: 33 / 255, blue: 43 / 255)
    static let background = Color(red: 14 / 255, green: 22 / 255, blue: 33 / 255)
    static let input = Color(red: 36 / 255, green: 47 / 255, blue: 61 / 255)
    static let incoming = Color(red: 24 / 255, green: 37 / 255, blue: 51 / 255)
    static let outgoing = Color(red: 43 / 255, green: 82 / 255, blue: 120 / 255)
    /// Fill of the one primary button of a screen (desktop `theme::ACCENT`).
    static let primary = Color(red: 82 / 255, green: 136 / 255, blue: 193 / 255)
    static let accent = Color(red: 106 / 255, green: 178 / 255, blue: 242 / 255)
    static let muted = Color(red: 163 / 255, green: 181 / 255, blue: 198 / 255)
    static let outgoingMuted = Color(red: 125 / 255, green: 170 / 255, blue: 213 / 255)
    static let touchTarget: CGFloat = 44
}

struct ChatAvatar: View {
    let chat: Chat
    let size: CGFloat

    private var color: Color {
        let colors: [Color] = [.blue, .purple, .pink, .teal, .indigo, .orange, .green]
        let key = chat.id.Direct ?? chat.id.Group ?? []
        let index = Int(key.first ?? 0) % colors.count
        return colors[index]
    }

    private var initials: String {
        chat.name.split(whereSeparator: \.isWhitespace).prefix(2)
            .compactMap(\.first).map(String.init).joined().uppercased()
    }

    var body: some View {
        Circle()
            .fill(chat.isNotes ? BrummTheme.outgoing : color.opacity(0.7))
            .frame(width: size, height: size)
            .overlay {
                if chat.isNotes {
                    Image(systemName: "bookmark.fill")
                } else {
                    Text(initials)
                }
            }
            .font(.system(size: size * 0.35, weight: .semibold))
            .foregroundStyle(.white)
            .accessibilityHidden(true)
    }
}
