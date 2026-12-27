import Foundation

/// Carries a receiver's keyboard and mouse to the injector on the connection's
/// own queue. The sender's queue also captures and encodes, so with a large
/// picture every message would wait there for about a frame.
///
/// Only the live connection may type, and only once its hello has said that it
/// speaks a version with these messages. After `close` returns nothing more is
/// injected, so what was held can be released for good.
final class DirectInput {
    /// Where the input goes: `HardwareInputInjector`, or a recorder in tests.
    struct Sink {
        var key: (HardwareInput.Key) -> Void
        var pointer: (HardwareInput.Pointer) -> Void
        var relativePointer: (HardwareInput.RelativePointer) -> Void
        var scroll: (HardwareInput.Scroll) -> Void
        var preciseScroll: (HardwareInput.PreciseScroll) -> Void
        var releaseAll: () -> Void
    }

    private let sink: Sink
    private let lock = NSLock()
    private var source: ObjectIdentifier?
    private var version = 0

    init(sink: Sink) { self.sink = sink }

    convenience init(_ injector: HardwareInputInjector) {
        self.init(sink: Sink(key: injector.key, pointer: injector.pointer,
                             relativePointer: injector.relativePointer, scroll: injector.scroll,
                             preciseScroll: injector.preciseScroll, releaseAll: injector.releaseAll))
    }

    func open(for connection: AnyObject, version: Int) {
        lock.lock(); defer { lock.unlock() }
        source = ObjectIdentifier(connection)
        self.version = version
    }

    /// Takes no more input and lets go of every key and button.
    func close() {
        lock.lock(); defer { lock.unlock() }
        source = nil
        sink.releaseAll()
    }

    private struct Head: Decodable { let type: String }

    /// Handles `message` if it is keyboard or mouse input; false if it is
    /// anything else, which is the sender's to handle.
    func take(_ message: Data, from connection: AnyObject) -> Bool {
        guard let type = try? JSONDecoder().decode(Head.self, from: message).type,
              let needed = Self.version(for: type) else { return false }
        lock.lock(); defer { lock.unlock() }
        guard source == ObjectIdentifier(connection), version >= needed else { return true }
        switch type {
        case WireMessage.hardwareKey:
            HardwareInput.decode(HardwareInput.Key.self, from: message).map(sink.key)
        case WireMessage.hardwarePointer:
            HardwareInput.decode(HardwareInput.Pointer.self, from: message).map(sink.pointer)
        case WireMessage.relativePointer:
            HardwareInput.decode(HardwareInput.RelativePointer.self, from: message).map(sink.relativePointer)
        case WireMessage.hardwareScroll:
            HardwareInput.decode(HardwareInput.Scroll.self, from: message).map(sink.scroll)
        case WireMessage.preciseScroll:
            HardwareInput.decode(HardwareInput.PreciseScroll.self, from: message).map(sink.preciseScroll)
        default:
            sink.releaseAll()
        }
        return true
    }

    /// The protocol version that brought an input message; nil for all others.
    private static func version(for type: String) -> Int? {
        switch type {
        case WireMessage.hardwareKey, WireMessage.hardwarePointer, WireMessage.hardwareScroll,
             WireMessage.hardwareReset:
            return WireProtocol.hardwareInputWireVersion
        case WireMessage.relativePointer: return WireProtocol.relativePointerWireVersion
        case WireMessage.preciseScroll: return WireProtocol.preciseScrollWireVersion
        default: return nil
        }
    }
}
