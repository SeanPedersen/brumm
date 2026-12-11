// Recent conversations with Brumm's search, avatar, preview and unread layout.

import SwiftUI

struct ChatListScreen: View {
    let store: ChatStore
    @Binding var path: [Conversation]
    @State private var query = ""

    private static let avatarSize: CGFloat = 54
    private static let separatorInset: CGFloat = 66
    private static let rowHeight: CGFloat = 64

    private var search: String { query.trimmingCharacters(in: .whitespacesAndNewlines) }

    private var chats: [Chat] {
        store.chats.values.filter { search.isEmpty || $0.name.localizedCaseInsensitiveContains(search) }
            .sorted {
                let left = store.previews[$0.id]?.sent_at_ms ?? 0
                let right = store.previews[$1.id]?.sent_at_ms ?? 0
                if left != right { return left > right }
                return $0.name.localizedStandardCompare($1.name) == .orderedAscending
            }
    }

    var body: some View {
        List(chats) { chat in
            Button {
                UIApplication.shared.dismissKeyboard()
                path.append(chat.id)
            } label: {
                row(chat)
            }
            .buttonStyle(.plain)
            .listRowBackground(BrummTheme.sidebar)
            .listRowSeparatorTint(BrummTheme.input)
            .alignmentGuide(.listRowSeparatorLeading) { _ in Self.separatorInset }
        }
        .listStyle(.plain)
        .scrollContentBackground(.hidden)
        .scrollDismissesKeyboard(.immediately)
        .background(BrummTheme.sidebar)
        .overlay {
            if chats.isEmpty && !search.isEmpty {
                ContentUnavailableView.search(text: search)
            }
        }
        .refreshable { store.resume() }
        .navigationTitle("Brumm")
        .navigationBarTitleDisplayMode(.inline)
        .toolbarBackground(BrummTheme.sidebar, for: .navigationBar)
        .toolbarBackground(.visible, for: .navigationBar)
        .searchable(text: $query, placement: .navigationBarDrawer(displayMode: .always), prompt: "Search chats")
        .navigationDestination(for: Conversation.self) { id in
            if let chat = store.chats[id] { ChatScreen(chat: chat, store: store) }
        }
    }

    private func row(_ chat: Chat) -> some View {
        let message = store.previews[chat.id]
        let unread = store.unread[chat.id] ?? 0
        return HStack(spacing: 12) {
            ChatAvatar(chat: chat, size: Self.avatarSize)
            VStack(alignment: .leading, spacing: 4) {
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Text(chat.name).font(.body.weight(.semibold)).lineLimit(1)
                    Spacer(minLength: 0)
                    if let message {
                        Text(Timeline.listStamp(message.date))
                            .font(.caption)
                            .foregroundStyle(unread > 0 ? BrummTheme.accent : BrummTheme.muted)
                            .lineLimit(1)
                    }
                }
                HStack(spacing: 8) {
                    Text(previewText(chat, message))
                        .font(.subheadline)
                        .foregroundStyle(BrummTheme.muted)
                        .lineLimit(1)
                    Spacer(minLength: 0)
                    if unread > 0 { UnreadBadge(count: unread) }
                }
            }
        }
        .padding(.vertical, 4)
        .frame(minHeight: Self.rowHeight)
        .contentShape(.rect)
    }

    private func previewText(_ chat: Chat, _ message: Message?) -> String {
        guard let message else { return chat.isNotes ? String(localized: "Your notes across devices") : "" }
        let line = message.summary.split(whereSeparator: \.isNewline).first.map(String.init) ?? ""
        return message.outgoing && !chat.isNotes ? String(localized: "You: \(line)") : line
    }
}
