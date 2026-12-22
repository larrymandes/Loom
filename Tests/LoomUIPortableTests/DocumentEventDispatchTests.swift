import LoomCompiler
import LoomCore
@testable import LoomUI
import XCTest

final class DocumentEventDispatchTests: XCTestCase {
    private final class Host: DocumentEventHost {
        let runtime: LoomRuntime
        weak var documentLiveScroll: Element?
        var documentLiveScrollOffset: CGFloat = 0
        var documentEventTime = 10.0
        var updates = 0

        init(_ source: String) throws {
            runtime = LoomRuntime(document: try LoomCompiler.compile(source), trust: .app)
        }

        func updateNow() { updates += 1 }

        var events: [Value] { runtime.value(of: "events")?.asList ?? [] }
    }

    @MainActor func testScrollReportsCurrentOwnerAndDistinctOffsets() async throws {
        let host = try Host("""
        state events = []
        on liveScroll(phase, y, id, t) { events = events + [[phase, y, id, t]] }
        ScrollView { Text("row") }.id("feed")
        """)
        let scroll = try XCTUnwrap(host.runtime.root)
        let other = try Host("ScrollView { Text(\"second\") }")
        let otherScroll = try XCTUnwrap(other.runtime.root)
        host.reportLiveScroll(scroll, started: true)
        XCTAssertEqual(host.updates, 1)
        XCTAssertTrue(host.documentLiveScroll === scroll)
        host.reportLiveScrollStep(scroll)
        host.reportLiveScroll(otherScroll, started: false)
        XCTAssertTrue(host.documentLiveScroll === scroll)
        host.documentEventTime = 11
        scroll.scrollOffset.y = -7.5
        let updates = host.updates
        host.reportLiveScrollStep(scroll, now: false)
        XCTAssertEqual(host.updates, updates)
        host.reportLiveScrollStep(scroll)
        host.documentEventTime = 12
        host.reportLiveScroll(scroll, started: false)
        XCTAssertNil(host.documentLiveScroll)
        XCTAssertEqual(host.events, [
            .list([.string("began"), .double(0), .string("feed"), .double(10)]),
            .list([.string("changed"), .double(-7.5), .string("feed"), .double(11)]),
            .list([.string("ended"), .double(-7.5), .string("feed"), .double(12)])
        ])
        host.reportLiveScroll(otherScroll, started: true)
        XCTAssertEqual(host.events.last, .list([.string("began"), .double(0), .null, .double(12)]))
    }

    @MainActor func testScrollIgnoresMissingHandlersAndNonScrollElements() async throws {
        let noHandler = try Host("ScrollView { Text(\"row\") }")
        noHandler.reportLiveScroll(try XCTUnwrap(noHandler.runtime.root), started: true)
        XCTAssertNil(noHandler.documentLiveScroll)
        let host = try Host("state events = []\non liveScroll(phase) { events = events + [phase] }\nText(\"row\")")
        host.reportLiveScroll(try XCTUnwrap(host.runtime.root), started: true)
        XCTAssertNil(host.documentLiveScroll)
        XCTAssertTrue(host.events.isEmpty)
    }

    @MainActor func testWindowInputReportsAllSevenDocumentArguments() async throws {
        let host = try Host("""
        state events = []
        on windowInput(kind, dx, dy, phase, precise, over, momentum) {
            events = events + [[kind, dx, dy, phase, precise, over, momentum]]
        }
        Text("row")
        """)
        host.reportWindowInput(.primary(control: false), over: true)
        host.reportWindowInput(.primary(control: true), over: false)
        host.reportWindowInput(.context, over: true)
        XCTAssertEqual(host.events, [
            .list([.string("press"), .double(0), .double(0), .string(""), .bool(false), .bool(true), .bool(false)]),
            .list([.string("menu"), .double(0), .double(0), .string(""), .bool(false), .bool(false), .bool(false)]),
            .list([.string("menu"), .double(0), .double(0), .string(""), .bool(false), .bool(true), .bool(false)])
        ])
        for (phase, expected) in [(DocumentWindowInput.Phase.none, ""), (.began, "began"), (.changed, "changed"), (.ended, "ended"), (.cancelled, "cancelled")] {
            host.reportWindowInput(.scroll(dx: -1.5, dy: 2, phase: phase, precise: true, momentum: false), over: true)
            XCTAssertEqual(host.events.last, .list([.string("scroll"), .double(-1.5), .double(2), .string(expected), .bool(true), .bool(true), .bool(false)]))
        }
        host.reportWindowInput(.scroll(dx: 0, dy: -3, phase: .none, precise: false, momentum: true), over: false)
        XCTAssertEqual(host.events.last, .list([.string("scroll"), .double(0), .double(-3), .string(""), .bool(false), .bool(false), .bool(true)]))
    }
}
