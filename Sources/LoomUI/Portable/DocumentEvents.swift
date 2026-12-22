import Foundation
import LoomCore

enum DocumentWindowInput {
    enum Phase: String {
        case none = "", began, changed, ended, cancelled
    }

    case scroll(dx: Double, dy: Double, phase: Phase, precise: Bool, momentum: Bool)
    case primary(control: Bool)
    case context
}

@MainActor
protocol DocumentEventHost: AnyObject {
    var runtime: LoomRuntime { get }
    var documentLiveScroll: Element? { get set }
    var documentLiveScrollOffset: CGFloat { get set }
    var documentEventTime: Double { get }
    func updateNow()
}

extension DocumentEventHost {
    static var liveScrollHandler: String { "liveScroll" }
    static var windowInputHandler: String { "windowInput" }

    func reportLiveScroll(_ e: Element, started: Bool) {
        guard e.kind == .scroll, runtime.hasHandler(Self.liveScrollHandler) else { return }
        let offset = e.scrollOffset.y
        if started {
            documentLiveScroll = e
            documentLiveScrollOffset = offset
        } else {
            guard documentLiveScroll === e else { return }
            documentLiveScroll = nil
        }
        reportDocumentEvent(Self.liveScrollHandler, [.string(started ? "began" : "ended"), .double(Double(offset)), scrollIdentifier(e), .double(documentEventTime)], now: true)
    }

    func reportLiveScrollStep(_ e: Element, now: Bool = true) {
        let offset = e.scrollOffset.y
        guard offset != documentLiveScrollOffset else { return }
        documentLiveScrollOffset = offset
        reportDocumentEvent(Self.liveScrollHandler, [.string("changed"), .double(Double(offset)), scrollIdentifier(e), .double(documentEventTime)], now: now)
    }

    private func reportDocumentEvent(_ name: String, _ arguments: [Value], now: Bool) {
        guard runtime.handle(name, arguments), now, runtime.hasPendingChanges else { return }
        updateNow()
    }

    private func scrollIdentifier(_ e: Element) -> Value {
        e.style.id.isEmpty ? .null : .string(e.style.id)
    }

    func reportWindowInput(_ input: DocumentWindowInput, over: Bool) {
        let arguments: [Value]
        switch input {
        case let .scroll(dx, dy, phase, precise, momentum):
            arguments = [.string("scroll"), .double(dx), .double(dy), .string(phase.rawValue), .bool(precise), .bool(over), .bool(momentum)]
        case .primary, .context:
            let kind = if case .primary(control: false) = input { "press" } else { "menu" }
            arguments = [.string(kind), .double(0), .double(0), .string(""), .bool(false), .bool(over), .bool(false)]
        }
        reportDocumentEvent(Self.windowInputHandler, arguments, now: true)
    }
}
