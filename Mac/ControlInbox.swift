import Foundation

/// Takes the receiver's control messages out of the byte stream: a 4-byte
/// big-endian length, then that many bytes of JSON.
///
/// The connection shares its queue with capture and encoding, so every read
/// waits for a turn there, up to a whole frame's encoding. One message per read
/// cannot keep up with a mouse; this takes everything that has arrived at once.
struct ControlInbox {
    /// A length of zero or from here on means the stream is out of step.
    static let limit = 1 << 20
    private var buffer = Data()

    /// The messages complete with `data`, in order, or nil when the stream is
    /// out of step and cannot be read any further.
    mutating func take(_ data: Data) -> [Data]? {
        buffer.append(data)
        var messages: [Data] = []
        var at = buffer.startIndex
        while buffer.endIndex - at >= 4 {
            let length = buffer[at..<(at + 4)].reduce(0) { $0 << 8 | Int($1) }
            guard length > 0, length < Self.limit else { return nil }
            guard buffer.endIndex - at - 4 >= length else { break }
            messages.append(Data(buffer[(at + 4)..<(at + 4 + length)]))
            at += 4 + length
        }
        buffer = Data(buffer[at...])
        return messages
    }

    /// `messages` without the pointer moves that another move directly
    /// follows: only the last place counts. Everything else stays, in order.
    static func withoutPassedMoves(_ messages: [Data]) -> [Data] {
        guard messages.count > 1 else { return messages }
        let moves = messages.map(isPointerMove)
        return messages.indices
            .filter { !(moves[$0] && $0 + 1 < messages.count && moves[$0 + 1]) }
            .map { messages[$0] }
    }

    private struct Head: Decodable { let type: String; let phase: String? }

    private static func isPointerMove(_ message: Data) -> Bool {
        guard let head = try? JSONDecoder().decode(Head.self, from: message) else { return false }
        return head.type == WireMessage.hardwarePointer && head.phase == "moved"
    }
}
