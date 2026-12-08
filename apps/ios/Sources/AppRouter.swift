import Foundation
import Observation

enum AppRoute: Hashable {
    enum ConversationStart: Hashable { case latest(reopenID: UUID? = nil), resume }

    case conversation(String, start: ConversationStart = .latest())
    case work(String), workDetail(String, WorkRoute), files(String), file(String, FilesRequest)
    case settings, connections, tools, diagnostics

    var agentID: String? {
        switch self {
        case .conversation(let id, _), .work(let id), .workDetail(let id, _), .files(let id), .file(let id, _): id
        default: nil
        }
    }
}

/// Selection owns the Agent's coordinators; a child route never changes that selection.
@MainActor @Observable
final class AppRouter {
    var path: [AppRoute] = [] {
        didSet {
            // Pushing or popping a child leaves the reader visit intact.
            if oldValue.first != path.first { conversationVisit &+= 1 }
        }
    }
    private(set) var conversationVisit: UInt64 = 0
    private(set) var partition: ReadingPartition?
    @ObservationIgnored private let preferences: UserDefaults?
    @ObservationIgnored private var restoringAgent: String?
    private struct Saved: Codable { let partition: ReadingPartition; let agentID: String }
    private let key = "navigation.confirmedAgent.v1"

    init(preferences: UserDefaults? = .standard) { self.preferences = preferences }
    var agentID: String? { path.compactMap(\.agentID).first }

    func isCurrentConversation(_ route: AppRoute, visit: UInt64) -> Bool {
        conversationVisit == visit && path.first == route
    }

    func openConversation(_ agentID: String) {
        // An explicit opening from a child route is not a pop back to the existing reader.
        path = [.conversation(agentID, start: .latest(reopenID: UUID()))]
    }

    func activate(_ partition: ReadingPartition?) {
        path = []
        restoringAgent = nil
        if partition == nil { preferences?.removeObject(forKey: key) }
        self.partition = partition
        guard let partition, let data = preferences?.data(forKey: key), data.count <= 4096,
              let saved = try? JSONDecoder().decode(Saved.self, from: data),
              saved.partition == partition, !saved.agentID.isEmpty,
              saved.agentID.utf8.count <= 512 else { return }
        restoringAgent = saved.agentID
    }

    /// Cached membership permits restoration; only a successful current roster can reject it.
    func restore(agents: [ReadingAgent], authoritative: Bool) {
        guard path.isEmpty, let id = restoringAgent else { return }
        if agents.contains(where: { $0.id == id }) {
            restoringAgent = nil
            path = [.conversation(id, start: .resume)]
        } else if authoritative {
            restoringAgent = nil
            preferences?.removeObject(forKey: key)
        }
    }

    func remember() {
        guard let partition, let agentID else {
            if restoringAgent == nil { preferences?.removeObject(forKey: key) }
            return
        }
        let saved = Saved(partition: partition, agentID: agentID)
        if let data = try? JSONEncoder().encode(saved), data.count <= 4096 { preferences?.set(data, forKey: key) }
    }

    func withdrawAgent() {
        path.removeAll { $0.agentID != nil }
        restoringAgent = nil
        preferences?.removeObject(forKey: key)
    }
}
