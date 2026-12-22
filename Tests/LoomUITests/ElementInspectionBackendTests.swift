import AppKit
import LoomCompiler
import LoomCore
@_spi(LoomTools) import LoomUI
import XCTest

final class ElementInspectionBackendTests: XCTestCase {
    @MainActor func testNativeProbeShapesTextAndKeepsSecureDetailsOutOfTheResult() throws {
        let document = try LoomCompiler.compile("""
        VStack {
            Text("A long caption that cannot fit").frame(width: 20, height: 18).lineLimit(1).id("caption")
            TextField("Code").secure().accessibility(label: "private label").id("field")
        }
        """)
        let view = LoomView(document: document, context: LoomUIContext(theme: .light, localize: { $0 }),
                            frame: CGRect(x: 0, y: 0, width: 200, height: 80), trust: .app)
        view.updateNow()
        func probe(_ id: String, _ question: String) throws -> LoomRecord {
            let first = try XCTUnwrap(view.agentProbe(element: id, question: question, tokens: 2000).first)
            if case let .record(row) = first { return row }
            XCTFail("Expected a probe record, got \(first)")
            return LoomRecord([:])
        }
        let caption = try probe("caption", "truncated?")
        XCTAssertEqual(caption["why"], .string("Text exceeds the available width at the configured line limit."))
        XCTAssertEqual(caption["width"], .int(20))
        let field = try probe("field", "size?")
        XCTAssertEqual(field["secure"], .bool(true))
        XCTAssertNil(field["label"])
    }
}
