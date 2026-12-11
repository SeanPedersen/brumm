// Conversation timeline, built like chat apps build it: a vertically flipped list whose start is
// the newest message next to the composer. Opening at the newest message, keeping it in view while
// the keyboard or composer resizes the list, short chats sitting by the composer and older pages
// loading without a jump all follow from that layout instead of from scroll corrections.

import SwiftUI

struct ChatScreen: View {
    let chat: Chat
    let store: ChatStore
    @State private var atLatest = true
    @State private var unseen = 0
    @State private var sent = 0
    @FocusState private var composing: Bool

    /// Any sliver of the newest-end marker on screen counts as reading the newest message.
    private static let visibleFraction = 0.01
    private static let groupSpacing: CGFloat = 8
    private static let joinedSpacing: CGFloat = 2
    private static let latest = "latest"

    private var messages: [Message]? { store.messages[chat.id] }
    private var draft: Binding<String> {
        Binding(get: { store.drafts[chat.id] ?? "" }, set: { store.drafts[chat.id] = $0 })
    }

    var body: some View {
        // A stack, not a safe-area inset: the keyboard then shrinks the list's frame from the composer
        // side, which in the flipped list is its start, so the newest message never moves.
        VStack(spacing: 0) {
            Group {
                if let messages {
                    timeline(messages)
                } else {
                    BrummTheme.background
                }
            }
            .frame(maxHeight: .infinity)
            Composer(draft: draft, focus: $composing, send: send)
        }
        .background(BrummTheme.background)
        .toolbar {
            ToolbarItem(placement: .principal) {
                HStack(spacing: 8) {
                    ChatAvatar(chat: chat, size: 30)
                    Text(chat.name).font(.headline).lineLimit(1)
                }
                .accessibilityAddTraits(.isHeader)
            }
        }
        .navigationBarTitleDisplayMode(.inline)
        .toolbarBackground(BrummTheme.sidebar, for: .navigationBar)
        .toolbarBackground(.visible, for: .navigationBar)
        .sensoryFeedback(.impact(weight: .light), trigger: sent)
        .onAppear { store.open(chat.id) }
        .onDisappear { store.close(chat.id) }
    }

    private func timeline(_ messages: [Message]) -> some View {
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(spacing: 0) {
                    Color.clear.frame(height: 1)
                        .id(Self.latest)
                        .onScrollVisibilityChange(threshold: Self.visibleFraction) { visible in
                            atLatest = visible
                            if visible { unseen = 0 }
                        }
                    ForEach(Timeline.rows(messages).reversed()) { row in
                        VStack(spacing: 0) {
                            if row.startsDay { DayPill(date: row.message.date) }
                            MessageBubble(row: row)
                        }
                        .padding(.bottom, row.endsGroup ? Self.groupSpacing : Self.joinedSpacing)
                        .flipped()
                        .onAppear {
                            if row.id == messages.first?.id { store.loadOlder(chat.id) }
                        }
                    }
                }
                .padding(.horizontal, 10)
                .padding(.vertical, 4)
            }
            .flipped()
            .scrollDismissesKeyboard(.interactively)
            .simultaneousGesture(TapGesture().onEnded { composing = false })
            .onChange(of: messages.last?.id) { _, _ in
                guard let last = messages.last else { return }
                if last.outgoing {
                    scrollToLatest(proxy)
                } else if last.incoming && !atLatest {
                    unseen += 1
                }
            }
            .overlay {
                if messages.isEmpty {
                    Text("No messages here yet")
                        .font(.subheadline)
                        .foregroundStyle(BrummTheme.muted)
                        .padding(.horizontal, 14)
                        .padding(.vertical, 8)
                        .background(BrummTheme.sidebar, in: Capsule())
                }
            }
            .overlay(alignment: .bottomTrailing) {
                if !atLatest {
                    JumpToLatest(unseen: unseen) { scrollToLatest(proxy) }
                        .padding(12)
                        .transition(.scale.combined(with: .opacity))
                }
            }
            .animation(.snappy(duration: 0.2), value: atLatest)
        }
    }

    private func scrollToLatest(_ proxy: ScrollViewProxy) {
        withAnimation(.snappy) { proxy.scrollTo(Self.latest, anchor: .top) }
    }

    /// Sending needs no scroll here: the new outgoing message arrives as the newest one and scrolls into view.
    private func send(_ text: String) {
        guard store.sendText(text, to: chat.id) else { return }
        draft.wrappedValue = ""
        sent += 1
    }
}

private extension View {
    /// Mirrors vertically; applied to the list and again to each row, so rows read upright.
    func flipped() -> some View { scaleEffect(x: 1, y: -1, anchor: .center) }
}

private struct DayPill: View {
    let date: Date

    var body: some View {
        Text(Timeline.dayLabel(date))
            .font(.footnote.weight(.medium))
            .foregroundStyle(BrummTheme.muted)
            .padding(.horizontal, 12)
            .padding(.vertical, 5)
            .background(BrummTheme.sidebar, in: Capsule())
            .padding(.vertical, 8)
    }
}

private struct JumpToLatest: View {
    let unseen: Int
    let action: () -> Void

    var body: some View {
        Button("Jump to latest", systemImage: "chevron.down", action: action)
            .labelStyle(.iconOnly)
            .font(.body.weight(.semibold))
            .frame(width: BrummTheme.touchTarget, height: BrummTheme.touchTarget)
            .background(BrummTheme.input, in: Circle())
            .overlay(alignment: .top) {
                if unseen > 0 { UnreadBadge(count: unseen).offset(y: -10) }
            }
    }
}
