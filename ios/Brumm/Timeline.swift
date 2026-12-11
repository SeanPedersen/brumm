// Pure presentation rules for a chat timeline: day separators, bubble grouping and time labels.

import Foundation

/// One message plus where it sits in its run of consecutive messages from the same sender.
struct TimelineRow: Identifiable {
    let message: Message
    let startsDay: Bool
    let startsGroup: Bool
    let endsGroup: Bool

    var id: [UInt8] { message.id }
}

enum Timeline {
    /// Messages further apart than this start a new bubble group even from the same sender.
    static let groupGap: TimeInterval = 5 * 60

    static func rows(_ messages: [Message], calendar: Calendar = .current) -> [TimelineRow] {
        messages.indices.map { index in
            let message = messages[index]
            let previous = index > messages.startIndex ? messages[index - 1] : nil
            let next = index + 1 < messages.endIndex ? messages[index + 1] : nil
            let startsDay = previous.map { !calendar.isDate($0.date, inSameDayAs: message.date) } ?? true
            let nextStartsDay = next.map { !calendar.isDate($0.date, inSameDayAs: message.date) } ?? true
            return TimelineRow(
                message: message,
                startsDay: startsDay,
                startsGroup: startsDay || !(previous.map { grouped($0, message) } ?? false),
                endsGroup: nextStartsDay || !(next.map { grouped(message, $0) } ?? false)
            )
        }
    }

    private static func grouped(_ earlier: Message, _ later: Message) -> Bool {
        !earlier.system && !later.system
            && earlier.direction == later.direction
            && earlier.sender?.display_name == later.sender?.display_name
            && later.date.timeIntervalSince(earlier.date) < groupGap
    }

    /// "Today", "Yesterday", "Monday, December 8", or with the year once it is not the current one.
    static func dayLabel(_ date: Date, now: Date = .now, calendar: Calendar = .current) -> String {
        if calendar.isDate(date, inSameDayAs: now) { return String(localized: "Today") }
        if let yesterday = calendar.date(byAdding: .day, value: -1, to: now),
           calendar.isDate(date, inSameDayAs: yesterday) { return String(localized: "Yesterday") }
        let sameYear = calendar.isDate(date, equalTo: now, toGranularity: .year)
        let style: Date.FormatStyle = sameYear
            ? .dateTime.weekday(.wide).month(.wide).day()
            : .dateTime.month(.wide).day().year()
        return date.formatted(style)
    }

    /// Chat list stamp: time today, weekday within the last week, else a short date.
    static func listStamp(_ date: Date, now: Date = .now, calendar: Calendar = .current) -> String {
        if calendar.isDate(date, inSameDayAs: now) { return date.formatted(.dateTime.hour().minute()) }
        let startOfToday = calendar.startOfDay(for: now)
        if let weekAgo = calendar.date(byAdding: .day, value: -6, to: startOfToday), date >= weekAgo {
            return date.formatted(.dateTime.weekday(.abbreviated))
        }
        if calendar.isDate(date, equalTo: now, toGranularity: .year) {
            return date.formatted(.dateTime.day().month(.abbreviated))
        }
        return date.formatted(.dateTime.day().month(.twoDigits).year(.twoDigits))
    }
}
