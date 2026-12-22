import LoomCompiler
import LoomCore
@testable import LoomUI
import XCTest

final class ElementInspectionTests: XCTestCase {
    private final class Measurer: TextMeasurer {
        func measureText(_ element: Element, maxWidth: CGFloat) -> CGSize { CGSize(width: 20, height: 12) }
        func imageSize(_ element: Element) -> CGSize { .zero }
    }

    private final class Host: ElementInspectionHost {
        let runtime: LoomRuntime
        let bounds = CGRect(x: 0, y: 0, width: 100, height: 80)
        var activeElement: Element?, pressed: Element?, hovered: Element?
        var frames: [String: CGRect] = [:]
        var fullWidth: CGFloat? = 80
        var lines = 1
        var measured: [CGFloat?] = []

        init(_ source: String) throws {
            let session = LoomLayoutSession(document: try LoomCompiler.compile(source, sourceID: "scene.loom"), measurer: Measurer(), trust: .app)
            runtime = session.runtime
            _ = session.layout(in: bounds.size)
        }

        func drawnFrameInRoot(_ element: Element) -> CGRect { frames[element.style.id] ?? element.frame }
        func inspectionColor(_ ref: ColorRef) -> [CGFloat]? { ref == .token("text") ? [0, 0.5, 1, 1] : nil }
        func inspectionText(_ style: Style, fitting width: CGFloat?) -> (font: String, fullWidth: CGFloat?, lines: Int) {
            measured.append(width)
            return ("Test 12.0", fullWidth, lines)
        }

        func element(_ id: String) throws -> Element {
            var match = runtime.root.style.id == id ? runtime.root : nil
            runtime.root.forEachDescendant { if $0.style.id == id { match = $0 } }
            return try XCTUnwrap(match)
        }

        func row(_ element: Element, question: String? = nil, frame: CGRect? = nil, fields: [String: Any] = [:]) -> [String: Any] {
            var item = fields
            inspect(element, frame: frame ?? drawnFrameInRoot(element), path: "@0.1", question: question, item: &item)
            return item
        }
    }

    @MainActor func testViewportAncestorClipsAndHiddenState() async throws {
        let host = try Host("""
        ScrollView { VStack { Text("row").id("row") }.clip().id("box") }.id("feed")
        """)
        let row = try host.element("row")
        host.frames = ["feed": host.bounds, "box": CGRect(x: 0, y: 0, width: 40, height: 25)]
        let partial = CGRect(x: 30, y: 5, width: 20, height: 10)
        let clipped = host.row(row, question: "clip?", frame: partial)
        XCTAssertEqual(clipped["clippedBy"] as? [String], ["box"])
        XCTAssertEqual(clipped["visible"] as? Bool, true)
        XCTAssertNil(clipped["offscreen"])
        XCTAssertEqual(clipped["why"] as? String, "Clipped by box")
        let outsideBox = host.row(row, frame: partial.offsetBy(dx: 20, dy: 0))
        XCTAssertEqual(outsideBox["visible"] as? Bool, false)
        XCTAssertNil(outsideBox["offscreen"])
        let outsideViewport = host.row(row, frame: partial.offsetBy(dx: 100, dy: 0))
        XCTAssertEqual(outsideViewport["clippedBy"] as? [String], ["viewport", "box", "feed"])
        XCTAssertEqual(outsideViewport["offscreen"] as? Bool, true)
        let hidden = try Host(#"VStack { Text("row").id("row") }.opacity(0)"#)
        XCTAssertEqual(hidden.row(try hidden.element("row"), frame: partial)["visible"] as? Bool, false)
    }

    @MainActor func testQuestionsChooseContainersColorAndFocusWithoutMeasuringColor() async throws {
        let host = try Host(#"VStack { VStack { Text("row").frame(width: 50, height: 12).id("row") }.id("inside") }.id("outer")"#)
        let row = try host.element("row")
        host.activeElement = row
        let color = host.row(row, question: "Which COLOUR?")
        XCTAssertEqual((color["style"] as? [String: Any])?["foreground"] as? String, "#0080FFFF")
        XCTAssertEqual(color["why"] as? String, "foreground from " + String(describing: ColorRef.token("text")))
        XCTAssertNil(color["layout"])
        XCTAssertNil(color["focused"])
        XCTAssertTrue(host.measured.isEmpty)
        let position = host.row(row, question: "What size?")
        let containers = (position["layout"] as? [String: Any])?["containers"] as? [[String: Any]]
        XCTAssertEqual(containers?.compactMap { $0["parent"] as? String }, ["inside", "outer"])
        XCTAssertEqual(position["why"] as? String, "fixed 50.0 × fixed 12.0 in inside")
        XCTAssertNotNil(position["source"])
        let all = host.row(row)
        XCTAssertEqual(all["focused"] as? Bool, true)
        XCTAssertEqual(((all["layout"] as? [String: Any])?["containers"] as? [[String: Any]])?.count, 1)
    }

    @MainActor func testMeasurementsRespectPaddingLineLimitAndWidthTolerance() async throws {
        let host = try Host(#"Text("row").padding(4).frame(width: 50, height: 20).lineLimit(1).id("row")"#)
        let row = try host.element("row")
        let available = row.frame.width - 8
        func measurement() -> [String: Any]? { host.row(row, question: "truncated?")["measurement"] as? [String: Any] }
        host.fullWidth = available + 0.5
        XCTAssertEqual(measurement()?["truncated"] as? Bool, false)
        XCTAssertEqual(host.measured.compactMap { $0 }, [available])
        host.fullWidth = available + 0.6
        XCTAssertEqual(host.row(row, question: "truncated?")["why"] as? String, "Text exceeds the available width at the configured line limit.")
        host.fullWidth = 2
        host.lines = 2
        XCTAssertEqual(measurement()?["truncated"] as? Bool, true)
        host.fullWidth = nil
        XCTAssertNil(measurement())
    }

    @MainActor func testSecureRowsDoNotExposeLabelsAndKnownSecretsAreRedactedElsewhere() async throws {
        let host = try Host("""
        state pin = "sample-code"
        VStack {
            TextField("Code", text: $pin).secure().accessibility(label: "private label").id("field")
            Text("Sample").accessibility(label: pin).id("caption")
        }
        """)
        let field = try host.element("field")
        XCTAssertTrue(field.style.secure)
        XCTAssertNil(host.row(field, fields: ["secure": true])["label"])
        let caption = try host.element("caption")
        let secure = host.row(caption, fields: ["secure": true])
        XCTAssertNil(secure["label"])
        XCTAssertNil(secure["measurement"])
        XCTAssertTrue(host.measured.isEmpty)
        XCTAssertEqual(host.row(caption)["label"] as? String, LoomRuntime.redacted)
    }

    func testProbeFlattensGeometryAndDropsOnlyRowsOutsideDecodeLimits() {
        let frame = [2, 3, 5, 7]
        let rows: [[String: Any]] = [["frame": frame], ["large": String(repeating: "a", count: 192001)], ["id": "last"]]
        XCTAssertEqual(inspectionValues(rows), [
            .record(["frame": .list(frame.map(Value.int)), "x": .int(2), "y": .int(3), "width": .int(5), "height": .int(7)]),
            .record(["id": .string("last")])
        ])
    }
}
