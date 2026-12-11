// A Brumm chat bubble with sender, time and delivery state, shaped by its place in a group.

import SwiftUI

struct MessageBubble: View {
    let row: TimelineRow
    /// The preview is laid out on its own, so it gets the bubble's width or it would wrap as one line.
    @State private var width: CGFloat?

    private var message: Message { row.message }
    private static let sideMargin: CGFloat = 48
    private static let largeRadius: CGFloat = 16
    private static let joinedRadius: CGFloat = 6
    private static let tailRadius: CGFloat = 4
    private static let metaGap = "\u{2002}"
    private static let tickOverlap: CGFloat = -5

    /// Edited label, time and delivery ticks; `visible: false` gives the same width in clear ink.
    private func meta(visible: Bool) -> Text {
        let ink = message.outgoing ? BrummTheme.outgoingMuted : BrummTheme.muted
        func styled(_ text: Text, _ color: Color = ink) -> Text { text.foregroundStyle(visible ? color : .clear) }
        let edited = message.edited ? styled(Text("edited ")) : Text(verbatim: "")
        let time = styled(Text(message.date, format: .dateTime.hour().minute()))
        let ticks = message.outgoing ? deliveryTicks(styled) : Text(verbatim: "")
        return Text("\(edited)\(time)\(ticks)").font(.caption2)
    }

    private func deliveryTicks(_ styled: (Text, Color) -> Text) -> Text {
        let ink = BrummTheme.outgoingMuted
        let check = Text(Image(systemName: "checkmark"))
        switch message.status {
        case .pending: return styled(Text(" \(Image(systemName: "clock"))"), ink)
        case .sent: return styled(Text(" \(check)"), ink)
        case .delivered: return styled(Text(" \(check.kerning(Self.tickOverlap))\(check)"), ink)
        case .failed: return styled(Text(" \(Image(systemName: "exclamationmark.circle"))"), .red)
        }
    }

    var body: some View {
        if message.system {
            Text(message.text)
                .font(.footnote)
                .foregroundStyle(BrummTheme.muted)
                .multilineTextAlignment(.center)
                .padding(.horizontal, 12)
                .padding(.vertical, 5)
                .background(BrummTheme.incoming, in: Capsule())
                .frame(maxWidth: .infinity)
        } else {
            HStack(spacing: 0) {
                if message.outgoing { Spacer(minLength: Self.sideMargin) }
                // Without priority the HStack splits the width with the spacer and the text wraps at half the screen.
                bubble.layoutPriority(1)
                if !message.outgoing { Spacer(minLength: Self.sideMargin) }
            }
        }
    }

    /// The preview is given explicitly: the timeline is a flipped list, and a snapshot of it would show upside down.
    private var bubble: some View {
        content
            .contextMenu {
                if !message.text.isEmpty {
                    Button("Copy", systemImage: "document.on.document") {
                        UIPasteboard.general.string = message.text
                    }
                }
            } preview: {
                content.frame(width: width)
            }
            .onGeometryChange(for: CGFloat.self, of: \.size.width) { width = $0 }
    }

    private var content: some View {
        VStack(alignment: .leading, spacing: 3) {
            if let sender = message.sender, !message.outgoing, row.startsGroup {
                Text(sender.display_name)
                    .font(.footnote.weight(.semibold))
                    .foregroundStyle(BrummTheme.accent)
            }
            if let attachment = message.attachment {
                Label(attachment.name, systemImage: "doc")
                meta(visible: true)
            } else {
                // Telegram-style inline time: an invisible copy reserves room at the end of the last line.
                Text("\(Text(MessageText.attributed(message.text)))\(Text(verbatim: Self.metaGap))\(meta(visible: false))")
                    .tint(message.outgoing ? .white : BrummTheme.accent)
                    .overlay(alignment: .bottomTrailing) { meta(visible: true) }
            }
        }
        .fixedSize(horizontal: false, vertical: true)
        .padding(.horizontal, 12)
        .padding(.vertical, 7)
        .background(message.outgoing ? BrummTheme.outgoing : BrummTheme.incoming, in: shape)
    }

    /// The sender's side has tight corners inside a group and a tail on its last bubble, like Telegram.
    private var shape: UnevenRoundedRectangle {
        let senderTop = row.startsGroup ? Self.largeRadius : Self.joinedRadius
        let senderBottom = row.endsGroup ? Self.tailRadius : Self.joinedRadius
        return UnevenRoundedRectangle(
            topLeadingRadius: message.outgoing ? Self.largeRadius : senderTop,
            bottomLeadingRadius: message.outgoing ? Self.largeRadius : senderBottom,
            bottomTrailingRadius: message.outgoing ? senderBottom : Self.largeRadius,
            topTrailingRadius: message.outgoing ? senderTop : Self.largeRadius
        )
    }
}
