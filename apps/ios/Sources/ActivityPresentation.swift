import Foundation
import HolonClient

struct ReadingActivity: Identifiable, Equatable, Sendable {
    let id: String
    let kind: String
    let sequence: Int64
    let revision: Int64
    let summary: String
    let raw: JSONValue

    init(_ raw: JSONValue) throws {
        guard let id = raw["id"]?.readingString, !id.isEmpty, id.utf8.count <= 512,
              let kind = raw["kind"]?.readingString, kind.utf8.count <= 64,
              let sequence = raw["key"]?["event_seq"]?.readingInteger, sequence >= 0,
              raw["key"]?["activity_id"] == .string(id),
              let revision = raw["revision"]?.readingInteger, revision >= 0,
              let summary = raw["summary"]?.readingString else { throw HolonConversationError.malformedProtocol }
        self.id = id; self.kind = kind; self.sequence = sequence; self.revision = revision
        self.summary = summary; self.raw = raw
    }

    var detailID: String? {
        guard kind == "tool" || kind == "assistant", id.hasPrefix(kind + ":") else { return nil }
        let value = String(id.dropFirst(kind.count + 1))
        return value.isEmpty ? nil : value
    }
}

enum ModelActivityPresentation: Equatable {
    enum RequestStatus: String, Equatable {
        case inFlight = "in_flight"
        case succeeded, failed, aborted, unfinished, unknown
    }

    case request(route: String?, status: RequestStatus, durationMS: Int64?, reasonKey: String?)
    case routeSwitch(from: String?, to: String?, reasonKey: String?)

    init?(_ activity: ReadingActivity, turnIsTerminal: Bool) {
        let raw = activity.raw
        switch activity.kind {
        case "model_request":
            let reported = raw["status"]?.readingString.flatMap(RequestStatus.init(rawValue:)) ?? .unknown
            let status: RequestStatus = reported == .inFlight && turnIsTerminal ? .unfinished : reported
            let duration: Int64? = switch status {
            case .succeeded, .failed, .aborted: raw["duration_ms"]?.readingInteger.flatMap { $0 >= 0 ? $0 : nil }
            default: nil
            }
            self = .request(
                route: Self.route(raw, provider: "provider", model: "model_ref"),
                status: status,
                durationMS: duration,
                reasonKey: status == .failed ? Self.failureReason(raw["failure_kind"]?.readingString) : nil
            )
        case "model_switch":
            self = .routeSwitch(
                from: Self.route(raw, provider: "from_provider", model: "from_model_ref"),
                to: Self.route(raw, provider: "to_provider", model: "to_model_ref"),
                reasonKey: Self.switchReason(raw["reason_category"]?.readingString)
            )
        default:
            return nil
        }
    }

    private static func route(_ raw: JSONValue, provider: String, model: String) -> String? {
        let provider = routePart(raw[provider]?.readingString)
        let model = routePart(raw[model]?.readingString)
        guard let model else { return provider }
        guard let provider, !model.hasPrefix(provider + "@"), !model.hasPrefix(provider + "/") else { return model }
        return "\(provider) / \(model)"
    }

    private static func routePart(_ value: String?) -> String? {
        guard let value = value?.trimmingCharacters(in: .whitespacesAndNewlines), !value.isEmpty,
              value.utf8.count <= 512,
              value.rangeOfCharacter(from: .controlCharacters.union(.newlines)) == nil else { return nil }
        return value
    }

    private static func failureReason(_ kind: String?) -> String? {
        switch kind {
        case "timeout": "reading.modelReason.timeout"
        case "rate_limited": "reading.modelReason.rateLimited"
        case "payment_required": "reading.modelReason.quota"
        case "auth_error": "reading.modelReason.auth"
        case "connection", "credential_refresh_busy", "server_error", "unsupported_transport":
            "reading.modelReason.unavailable"
        case "empty_response", "invalid_response", "contract_error": "reading.modelReason.invalidResponse"
        default: nil
        }
    }

    private static func switchReason(_ kind: String?) -> String? {
        switch kind {
        case "timeout": "reading.modelReason.timeout"
        case "rate_limited": "reading.modelReason.rateLimited"
        case "quota": "reading.modelReason.quota"
        case "auth": "reading.modelReason.auth"
        case "unavailable": "reading.modelReason.unavailable"
        default: nil
        }
    }
}

enum ActivityPresentation {
    static func items(_ page: JSONValue?) -> [ReadingActivity] {
        guard case .array(let values) = page?["activities"] else { return [] }
        return values.compactMap { try? ReadingActivity($0) }
    }

    /// Update a complete visible active page at a stream checkpoint. Partial,
    /// paged, and terminal detail still use the existing invalidation path.
    static func applyingLiveUpserts(
        _ upserts: [JSONValue], to page: JSONValue, turn: JSONValue, detailRevision: Int64
    ) -> JSONValue? {
        guard turn["execution"]?["kind"] == .string("active"),
              turn["detail_coverage"]?["kind"] == .string("complete"),
              page["has_more"] == .bool(false), page["client_window_trimmed"] != .bool(true),
              page["coverage"]?["kind"] == .string("complete"),
              let cachedRevision = page["detail_revision"]?.readingInteger, detailRevision > cachedRevision,
              case .object(var fields) = page, !upserts.isEmpty, upserts.count <= 60,
              let changed = try? upserts.map(ReadingActivity.init) else { return nil }
        // A missing cached row could mean retention or a partial projection.
        // Don't advance the page revision without the authoritative detail read.
        let cached = items(page)
        let incomingIDs = Set(changed.map(\.id))
        guard cached.allSatisfy({ incomingIDs.contains($0.id) }) else { return nil }
        var records: [String: ReadingActivity] = [:]
        for item in cached + changed {
            if let old = records[item.id] {
                guard item.kind == old.kind, item.sequence == old.sequence,
                      item.revision != old.revision || item == old else { return nil }
                if item.revision <= old.revision { continue }
            }
            records[item.id] = item
        }
        guard records.count <= 60 else { return nil }
        let sorted = records.values.sorted { $0.sequence == $1.sequence ? $0.id < $1.id : $0.sequence < $1.sequence }
        fields["activities"] = .array(sorted.map(\.raw))
        fields["turn"] = turn
        fields["detail_revision"] = .integer(detailRevision)
        let updated = JSONValue.object(fields)
        guard let size = try? JSONEncoder().encode(updated).count, size <= 4_194_304 else { return nil }
        return updated
    }

    static func validate(_ page: JSONValue, snapshot: HolonConversationSnapshot, turnID: String) throws {
        guard page["runtime_id"] == .string(snapshot.runtimeID),
              page["event_log_epoch"] == .string(snapshot.eventLogEpoch),
              page["visibility_scope_id"] == .string(snapshot.visibilityScopeID),
              let schema = page["schema_version"]?.readingInteger, (1...2).contains(schema),
              let query = page["query_version"]?.readingInteger, (1...2).contains(query),
              page["schema_version"] == snapshot.raw["schema_version"],
              page["query_version"] == snapshot.raw["query_version"],
              page["turn"]?["turn_id"] == .string(turnID),
              let revision = page["detail_revision"]?.readingInteger, revision >= 0,
              case .array(let values) = page["activities"], values.count <= 60,
              case .bool(let more) = page["has_more"],
              !more || page["next_before_cursor"]?.readingString?.isEmpty == false else {
            throw HolonConversationError.bootstrapRequired
        }
        let items = try values.map { try ReadingActivity($0) }
        guard Set(items.map(\.id)).count == items.count,
              (try JSONEncoder().encode(page)).count <= 4_194_304 else {
            throw HolonConversationError.malformedProtocol
        }
    }

    /// Older pages form a moving 180-record window, so every retained activity stays reachable.
    static func merging(_ older: JSONValue, into current: JSONValue, requestedCursor: String) throws -> JSONValue {
        guard current["detail_revision"] == older["detail_revision"],
              current["next_before_cursor"] == .string(requestedCursor),
              older["next_before_cursor"] != .string(requestedCursor),
              case .object(var fields) = older else { throw HolonConversationError.bootstrapRequired }
        var records: [String: ReadingActivity] = [:]
        for item in items(current) + items(older) {
            if let existing = records[item.id] {
                guard existing.sequence == item.sequence, existing.kind == item.kind,
                      existing.revision != item.revision || existing == item else {
                    throw HolonConversationError.malformedProtocol
                }
            }
            if records[item.id].map({ $0.revision > item.revision }) == true { continue }
            records[item.id] = item
        }
        let sorted = records.values.sorted { $0.sequence == $1.sequence ? $0.id < $1.id : $0.sequence < $1.sequence }
        fields["activities"] = .array(sorted.prefix(180).map(\.raw))
        fields["client_window_trimmed"] = .bool(sorted.count > 180 || current["client_window_trimmed"] == .bool(true))
        let merged = JSONValue.object(fields)
        guard (try JSONEncoder().encode(merged)).count <= 4_194_304 else {
            throw HolonConversationError.malformedProtocol
        }
        return merged
    }

    static func assistantText(_ value: JSONValue) -> String {
        let value = decoded(value)
        if let text = value["text"]?.readingString { return text }
        if case .array(let blocks) = value["blocks"] {
            return blocks.filter { $0["type"] == .string("text") }
                .compactMap { $0["text"]?.readingString }.joined(separator: "\n\n")
        }
        return value.readingString ?? ""
    }

    static func decoded(_ value: JSONValue) -> JSONValue {
        guard let text = value.readingString,
              let decoded = try? JSONDecoder().decode(JSONValue.self, from: Data(text.utf8)) else { return value }
        return decoded
    }

    static func toolBlocks(_ detail: JSONValue) -> [(key: String, text: String)] {
        var blocks: [(String, String)] = []
        if let raw = detail["input"], raw != .null {
            let input = decoded(raw)
            let command = ["exec_command_display", "cmd_display", "cmd", "command", "command_line"]
                .compactMap { input[$0]?.readingString }.first
            blocks.append((command == nil ? "reading.toolInput" : "reading.command", command ?? display(input)))
        }
        if let raw = detail["output"], raw != .null {
            let outputStart = blocks.count
            var output = decoded(raw)
            for _ in 0..<8 {
                guard let nested = output["envelope"]?["result"] ?? output["result"] else { break }
                output = decoded(nested)
            }
            for (key, candidates) in [("reading.stdout", ["stdout_preview", "stdout", "output_preview"]),
                                      ("reading.stderr", ["stderr_preview", "stderr"]),
                                      ("reading.summary", ["summary_text", "summary"])] {
                if let text = candidates.compactMap({ output[$0]?.readingString }).first { blocks.append((key, text)) }
            }
            if blocks.count == outputStart { blocks.append(("reading.toolOutput", display(output))) }
        }
        if let error = detail["error"], error != .null { blocks.append(("reading.error", display(error))) }
        return blocks
    }

    static func display(_ value: JSONValue) -> String {
        if let text = value.readingString { return text }
        let encoder = JSONEncoder(); encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        return (try? String(decoding: encoder.encode(value), as: UTF8.self)) ?? ""
    }
}
