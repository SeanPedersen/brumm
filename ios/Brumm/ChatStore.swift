// Adapts the Rust command stream to observable SwiftUI state.

import Foundation
import Observation

struct Conversation: Hashable, Codable {
    let Direct: [UInt8]?
    let Group: [UInt8]?

    static func direct(_ key: [UInt8]) -> Self { .init(Direct: key, Group: nil) }
    static func group(_ key: [UInt8]) -> Self { .init(Direct: nil, Group: key) }
}

struct Chat: Identifiable {
    let id: Conversation
    let name: String
    var isNotes = false
}

struct Attachment: Decodable { let name: String }

struct Message: Decodable, Identifiable {
    let id: [UInt8]
    let conversation: Conversation
    var text: String
    let attachment: Attachment?
    let direction: String
    let sent_at_ms: UInt64
    var status: Delivery
    var edited: Bool
    let system: Bool
    let sender: Sender?

    var date: Date { Date(timeIntervalSince1970: Double(sent_at_ms) / 1_000) }
    var outgoing: Bool { direction == "Outgoing" }
    var incoming: Bool { direction == "Incoming" && !system }
    var summary: String { attachment?.name ?? text }
}

enum Delivery: String, Decodable {
    case pending = "Pending", sent = "Sent", delivered = "Delivered", failed = "Failed"
}

struct Sender: Decodable { let display_name: String }

private struct Preview: Decodable {
    let conversation: Conversation
    let last: Message?
}

private struct Profile: Decodable { let user_key: [UInt8] }
private struct Contact: Decodable { let user_key: [UInt8]; let display_name: String }
private struct Group: Decodable { let id: [UInt8]; let name: String }
private struct Ready: Decodable {
    let profile: Profile?
    let contacts: [Contact]
    let groups: [Group]
    let previews: [Preview]
}
private struct IdentityCreated: Decodable { let profile: Profile }
private struct Link: Decodable { let link: String }
private struct History: Decodable { let conversation: Conversation; let messages: [Message]; let has_older: Bool }
private struct Change: Decodable { let conversation: Conversation; let id: [UInt8]; let text: String }
private struct StatusChange: Decodable { let conversation: Conversation; let id: [UInt8]; let status: Delivery }
private struct Deletion: Decodable { let conversation: Conversation; let ids: [[UInt8]] }

private final class Listener: EventListener, Sendable {
    private let events: AsyncStream<String>.Continuation

    init(_ events: AsyncStream<String>.Continuation) { self.events = events }
    deinit { events.finish() }

    func receive(eventJson: String) { events.yield(eventJson) }
}

@MainActor @Observable
final class ChatStore {
    private(set) var ready = false
    private(set) var pushConfigured = false
    private(set) var linked = false
    private(set) var chats: [Conversation: Chat] = [:]
    private(set) var previews: [Conversation: Message] = [:]
    var drafts: [Conversation: String] = [:]
    private(set) var messages: [Conversation: [Message]] = [:]
    /// Incoming messages that arrived while their chat was not open (this session only, like desktop).
    private(set) var unread: [Conversation: Int] = [:]
    private(set) var hasOlder: Set<Conversation> = []
    private var loadingOlder: Set<Conversation> = []
    private var openChat: Conversation?
    private(set) var link: String?
    private(set) var requestingLink = false
    /// A create or restore is with the core; cleared by its answer or an error.
    private(set) var submittingIdentity = false
    var error: String?
    private var node: BrummNode?

    func run() async {
        guard node == nil else { return }
        do {
            let directory = try FileManager.default.url(
                for: .applicationSupportDirectory, in: .userDomainMask,
                appropriateFor: nil, create: true
            )
            var profile = directory.appending(path: "Brumm", directoryHint: .isDirectory)
            try FileManager.default.createDirectory(at: profile, withIntermediateDirectories: true,
                attributes: [.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication])
            var values = URLResourceValues()
            values.isExcludedFromBackup = true
            try profile.setResourceValues(values)
            let (events, continuation) = AsyncStream<String>.makeStream()
            node = try BrummNode.start(dataDir: profile.path, listener: Listener(continuation))
            pushConfigured = node?.pushConfigured() ?? false
            defer { node = nil }
            for await event in events {
                do { try receive(event) } catch { self.error = error.localizedDescription }
            }
        } catch {
            self.error = error.localizedDescription
        }
    }

    func startLinking() {
        requestingLink = send("StartLinking")
    }
    func createIdentity(name: String) {
        submittingIdentity = send(["CreateIdentity": CreateCommand(display_name: name)])
    }

    func restoreIdentity(phrase: String, name: String) {
        submittingIdentity = send(["RestoreIdentity": RestoreCommand(phrase: phrase, display_name: name)])
    }

    func resume() { if node != nil { send("Resume") } }

    func registerPush(_ token: String?) {
        guard linked, pushConfigured else { return }
        send(["RegisterPush": RegisterPushCommand(token: token)])
    }

    /// Marks `chat` as on screen: clears its unread count, keeps only its timeline cached and refreshes it.
    func open(_ chat: Conversation) {
        openChat = chat
        unread[chat] = nil
        messages = messages.filter { $0.key == chat }
        load(chat)
    }

    func close(_ chat: Conversation) {
        if openChat == chat { openChat = nil }
    }

    /// Asks for the page before the oldest loaded message; repeated calls while one is in flight are ignored.
    func loadOlder(_ chat: Conversation) {
        guard hasOlder.contains(chat), !loadingOlder.contains(chat),
              let oldest = messages[chat]?.first else { return }
        if send(["LoadOlder": OlderCommand(conversation: chat, before: oldest.id, limit: Self.pageSize)]) {
            loadingOlder.insert(chat)
        }
    }

    /// A reload asks for as many messages as are loaded, so scrolled-in history does not vanish.
    private func load(_ chat: Conversation) {
        let limit = max(Self.pageSize, messages[chat]?.count ?? 0)
        send(["LoadConversation": LoadCommand(conversation: chat, limit: limit)])
    }

    @discardableResult
    func sendText(_ text: String, to chat: Conversation) -> Bool {
        guard let node else { return false }
        let limit = node.maxTextBytes()
        guard text.utf8.count <= limit else {
            error = "Messages can contain up to \(limit) bytes."
            return false
        }
        return send(["SendText": SendCommand(conversation: chat, text: text)])
    }

    private struct RegisterPushCommand: Encodable { let token: String? }
    private static let pageSize = 50
    private struct CreateCommand: Encodable { let display_name: String }
    private struct RestoreCommand: Encodable { let phrase: String; let display_name: String }
    private struct LoadCommand: Encodable { let conversation: Conversation; let limit: Int }
    private struct OlderCommand: Encodable { let conversation: Conversation; let before: [UInt8]; let limit: Int }
    private struct SendCommand: Encodable { let conversation: Conversation; let text: String }

    @discardableResult
    private func send(_ command: some Encodable) -> Bool {
        do {
            guard let node else { return false }
            let json = String(decoding: try JSONEncoder().encode(command), as: UTF8.self)
            try node.send(commandJson: json)
            return true
        } catch {
            self.error = error.localizedDescription
            return false
        }
    }

    private func receive(_ json: String) throws {
        let envelope = try JSONSerialization.jsonObject(with: Data(json.utf8), options: .fragmentsAllowed)
        if let signal = envelope as? String, signal == "LoggedOut" || signal == "DeviceRevoked" {
            linked = false
            chats = [:]
            messages = [:]
            previews = [:]
            drafts = [:]
            unread = [:]
            hasOlder = []
            loadingOlder = []
            openChat = nil
            link = nil
            return
        }
        guard let event = (envelope as? [String: Any])?.first else { return }
        func decode<T: Decodable>(_ type: T.Type) throws -> T {
            let data = try JSONSerialization.data(withJSONObject: event.value, options: .fragmentsAllowed)
            return try JSONDecoder().decode(type, from: data)
        }
        switch event.key {
        case "Ready":
            let snapshot = try decode(Ready.self)
            chats = [:]
            if let profile = snapshot.profile { install(profile) } else { linked = false }
            snapshot.contacts.forEach(add)
            snapshot.groups.forEach(add)
            previews = [:]
            snapshot.previews.forEach(setPreview)
            ready = true
        case "IdentityCreated":
            install(try decode(IdentityCreated.self).profile)
        case "LinkTicket":
            requestingLink = false
            link = try decode(Link.self).link
        case "ContactAdded":
            add(try decode(Contact.self))
        case "GroupChanged":
            add(try decode(Group.self))
        case "PreviewChanged":
            setPreview(try decode(Preview.self))
        case "Conversation":
            let history = try decode(History.self)
            messages[history.conversation] = history.messages
            setHasOlder(history.conversation, history.has_older)
        case "OlderMessages":
            let page = try decode(History.self)
            loadingOlder.remove(page.conversation)
            setHasOlder(page.conversation, page.has_older)
            guard let loaded = messages[page.conversation] else { return }
            let known = Set(loaded.map(\.id))
            messages[page.conversation] = page.messages.filter { !known.contains($0.id) } + loaded
        case "ConversationsChanged":
            for chat in try decode([Conversation].self) where messages[chat] != nil { load(chat) }
        case "MessageAdded":
            let message = try decode(Message.self)
            if message.incoming && message.conversation != openChat {
                unread[message.conversation, default: 0] += 1
            }
            if previews[message.conversation].map({ $0.sent_at_ms <= message.sent_at_ms }) ?? true {
                previews[message.conversation] = message
            }
            guard var conversation = messages[message.conversation] else { return }
            conversation.removeAll { $0.id == message.id }
            let index = conversation.firstIndex { $0.sent_at_ms > message.sent_at_ms } ?? conversation.endIndex
            conversation.insert(message, at: index)
            messages[message.conversation] = conversation
        case "MessageEdited":
            let change = try decode(Change.self)
            updateMessage(change.conversation, id: change.id) {
                $0.text = change.text
                $0.edited = true
            }
        case "MessageStatusChanged":
            let change = try decode(StatusChange.self)
            updateMessage(change.conversation, id: change.id) { $0.status = change.status }
        case "MessagesDeleted":
            let deletion = try decode(Deletion.self)
            let ids = Set(deletion.ids)
            messages[deletion.conversation]?.removeAll { ids.contains($0.id) }
        case "Error":
            requestingLink = false
            submittingIdentity = false
            error = try decode(String.self)
        default:
            break
        }
    }

    private func setHasOlder(_ chat: Conversation, _ older: Bool) {
        if older { hasOlder.insert(chat) } else { hasOlder.remove(chat) }
    }

    private func setPreview(_ preview: Preview) {
        previews[preview.conversation] = preview.last
    }

    private func updateMessage(_ chat: Conversation, id: [UInt8], change: (inout Message) -> Void) {
        if var timeline = messages[chat], let index = timeline.firstIndex(where: { $0.id == id }) {
            change(&timeline[index])
            messages[chat] = timeline
        }
        if var preview = previews[chat], preview.id == id {
            change(&preview)
            previews[chat] = preview
        }
    }

    private func install(_ profile: Profile) {
        linked = true
        submittingIdentity = false
        link = nil
        add(Chat(id: .direct(profile.user_key), name: "Notes", isNotes: true))
    }

    private func add(_ contact: Contact) { add(Chat(id: .direct(contact.user_key), name: contact.display_name)) }
    private func add(_ group: Group) { add(Chat(id: .group(group.id), name: group.name)) }
    private func add(_ chat: Chat) { chats[chat.id] = chat }
}
