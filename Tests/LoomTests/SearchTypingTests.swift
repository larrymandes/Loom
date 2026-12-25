import Foundation
import XCTest
@testable import LoomCompiler
@testable import LoomCore

final class SearchTypingTests: XCTestCase {
    static let source = """
    state query = ""
    state chats = []
    state messages = []
    func matches(text, q) = q == "" || contains(lower(text), q)
    func at(text, q) = q == "" ? -1 : indexOf(lower(text), q)
    func marked(text, q) = at(text, q) < 0 ? [["text": text]] : [
        ["text": substring(text, 0, at(text, q))],
        ["text": substring(text, at(text, q), at(text, q) + count(q)), "color": "accent"],
        ["text": substring(text, at(text, q) + count(q))]
    ]
    state foundChats = []
    state foundMessages = []
    state marks = []
    on run() {
        let q = lower(trim(query))
        foundChats = filter(chats, c => matches(c.title, q) || matches(c.text, q))
        foundMessages = filter(messages, m => matches(m.text, q))
        marks = map(foundMessages, m => marked(m.text, q))
    }
    Text("x")
    """

    func runtime(_ chats: [Value], _ messages: [Value], query: String = "") throws -> LoomRuntime {
        let doc = try LoomCompiler.compile(Self.source)
        let runtime = LoomRuntime(document: doc, initialState: [
            "chats": .list(chats),
            "messages": .list(messages),
            "query": .string(query),
        ], trust: .app)
        XCTAssertTrue(runtime.handle("run"))
        return runtime
    }

    func chat(_ id: Int, _ title: String, _ text: String) -> Value {
        .record(["id": .int(id), "title": .string(title), "text": .string(text)])
    }

    func message(_ id: Int, _ text: String) -> Value {
        .record(["id": .int(id), "text": .string(text)])
    }

    func ids(_ runtime: LoomRuntime, _ name: String) -> [Int] {
        (runtime.value(of: name)?.asList ?? []).compactMap { item in
            guard case let .record(record) = item else { return nil }
            return record["id"]?.asInt
        }
    }

    func apply(_ runtime: LoomRuntime, _ query: String) {
        runtime.set("query", .string(query))
        XCTAssertTrue(runtime.handle("run"))
    }

    func lowered(_ text: String) -> String {
        VM.call(.lower, [.string(text)], nil).text
    }

    func expectedIndex(_ text: String, _ query: String) -> Int {
        let q = lowered(query)
        if q.isEmpty { return -1 }
        return VM.characterIndex(of: q, in: lowered(text), from: 0)
    }

    func expectedMarks(_ text: String, _ query: String) -> Value {
        let q = lowered(query.trimmingCharacters(in: .whitespacesAndNewlines))
        let at = q.isEmpty ? -1 : VM.characterIndex(of: q, in: lowered(text), from: 0)
        if at < 0 { return .list([.record(["text": .string(text)])]) }
        let start = VM.call(.substring, [.string(text), .int(0), .int(at)], nil)
        let mid = VM.call(.substring, [.string(text), .int(at), .int(at + q.count)], nil)
        let end = VM.call(.substring, [.string(text), .int(at + q.count)], nil)
        return .list([
            .record(["text": start]),
            .record(["text": mid, "color": .string("accent")]),
            .record(["text": end]),
        ])
    }

    func testEmptyQueryKeepsEveryRecord() throws {
        let runtime = try runtime(
            [chat(1, "Alpha", "station coffee"), chat(2, "Beta", "hello")],
            [message(1, "meet later"), message(2, "noop")]
        )
        XCTAssertEqual(ids(runtime, "foundChats"), [1, 2])
        XCTAssertEqual(ids(runtime, "foundMessages"), [1, 2])
        XCTAssertEqual(runtime.value(of: "marks"), .list([
            .list([.record(["text": .string("meet later")])]),
            .list([.record(["text": .string("noop")])]),
        ]))
    }

    func testASCIIIncrementalTypingAndBackspace() throws {
        let runtime = try runtime(
            [chat(1, "Station Hall", "near the bridge"), chat(2, "Cafe", "weekly sync")],
            [message(1, "the meeting moved"), message(2, "station coffee"), message(3, "plain text")]
        )
        apply(runtime, "s")
        XCTAssertEqual(ids(runtime, "foundChats"), [1, 2])
        XCTAssertEqual(ids(runtime, "foundMessages"), [2])
        apply(runtime, "st")
        XCTAssertEqual(ids(runtime, "foundChats"), [1])
        XCTAssertEqual(ids(runtime, "foundMessages"), [2])
        apply(runtime, "sta")
        XCTAssertEqual(ids(runtime, "foundMessages"), [2])
        apply(runtime, "station")
        XCTAssertEqual(ids(runtime, "foundChats"), [1])
        XCTAssertEqual(ids(runtime, "foundMessages"), [2])
        apply(runtime, "st")
        XCTAssertEqual(ids(runtime, "foundChats"), [1])
        XCTAssertEqual(ids(runtime, "foundMessages"), [2])
        apply(runtime, "")
        XCTAssertEqual(ids(runtime, "foundChats"), [1, 2])
        XCTAssertEqual(ids(runtime, "foundMessages"), [1, 2, 3])
        apply(runtime, "MEET")
        XCTAssertEqual(ids(runtime, "foundMessages"), [1])
    }

    func testCyrillicArabicAndCombiningPreserveFilterAndHighlights() throws {
        let records = [
            message(1, "ПРИВЕТ мир"),
            message(2, "привет завтра"),
            message(3, "عندما نلتقي"),
            message(4, "cafe\u{301} station"),
            message(5, "café Station"),
            message(6, "İstanbul"),
            message(7, "plain"),
        ]
        let runtime = try runtime([chat(1, "Olga", "нет совпадения")], records)
        apply(runtime, "при")
        XCTAssertEqual(ids(runtime, "foundMessages"), [1, 2])
        XCTAssertEqual(runtime.value(of: "marks")?.asList?[0], expectedMarks("ПРИВЕТ мир", "при"))
        XCTAssertEqual(runtime.value(of: "marks")?.asList?[1], expectedMarks("привет завтра", "при"))
        apply(runtime, "نلتقي")
        XCTAssertEqual(ids(runtime, "foundMessages"), [3])
        XCTAssertEqual(runtime.value(of: "marks")?.asList?[0], expectedMarks("عندما نلتقي", "نلتقي"))
        apply(runtime, "cafe")
        let cafeHits = records.compactMap { item -> Int? in
            guard case let .record(record) = item, let text = record["text"]?.text, let id = record["id"]?.asInt else { return nil }
            return lowered(text).contains(lowered("cafe")) ? id : nil
        }
        XCTAssertEqual(ids(runtime, "foundMessages"), cafeHits)
        apply(runtime, "station")
        XCTAssertEqual(ids(runtime, "foundMessages"), [4, 5])
        XCTAssertEqual(runtime.value(of: "marks")?.asList?[0], expectedMarks("cafe\u{301} station", "station"))
        XCTAssertEqual(runtime.value(of: "marks")?.asList?[1], expectedMarks("café Station", "station"))
        apply(runtime, "i")
        let istanbul = ids(runtime, "foundMessages")
        XCTAssertEqual(istanbul.contains(6), lowered("İstanbul").contains(lowered("i")))
        if istanbul.contains(6) {
            let marks = runtime.value(of: "marks")?.asList ?? []
            let index = istanbul.firstIndex(of: 6)!
            XCTAssertEqual(marks[index], expectedMarks("İstanbul", "i"))
        }
    }

    func testHighlightSpanIndicesMatchLowercasedSearch() throws {
        let samples: [(String, String)] = [
            ("Hello Station", "sta"),
            ("ПРИВЕТ мир", "ПРИ"),
            ("  مرحبا بالعالم", "بالعالم"),
            ("e\u{301}clair", "clair"),
            ("A\u{301}\u{316} xyz", "xyz"),
            ("Kelvin \u{212A}", "k"),
            ("station station", "station"),
        ]
        for (text, query) in samples {
            let runtime = try runtime([], [message(1, text)])
            apply(runtime, query)
            XCTAssertEqual(runtime.value(of: "marks")?.asList?.first, expectedMarks(text, query), "\(text) / \(query)")
            XCTAssertEqual(expectedIndex(text, query), VM.characterIndex(of: lowered(query), in: lowered(text), from: 0))
        }
    }

    func testUniqueSpellingClassificationOnSpanAndUTF8View() throws {
        guard #available(macOS 26, *) else { throw XCTSkip("requires Span") }
        let queries = ["", "station", "п", "при", "привет", "аЙ", "й", "и\u{306}",
                       "K", "K", ";", ";", "`", "\r", "\n", "é", "e\u{301}", "🇵🇱"]
        for q in queries {
            XCTAssertEqual(LoomText.hasOneSpelling(q.utf8.span), LoomText.hasOneSpelling(q.utf8), q)
        }
        for q in ["station", "при", "привет"] {
            XCTAssertTrue(LoomText.contains("👍🏽 " + q + " tomorrow", q))
            XCTAssertFalse(LoomText.contains(String(repeating: "ab", count: 100), q))
        }
        XCTAssertFalse(LoomText.contains("s\u{301}tation", "s"))
    }

    func testSearchFindsEverySpellingOfALetter() {
        let pieces = ["a", "й", "и\u{306}", "и", "\u{306}", "é", "e\u{301}", "e", "\u{301}", "K", "\u{212A}", "한", "\u{1112}\u{1161}\u{11AB}", "하", "\u{11AB}",
                      "が", "か\u{3099}", "\u{F900}", "豈", "س", "\u{64E}", "🎉", "👨", "\u{200D}", "🏽", "🇧", "🇷", "\r", "\n", " ", "কো", "ক", "\u{9C7}", "\u{9BE}", "\u{344}"]
        var state: UInt64 = 7
        func pick(_ limit: Int) -> Int {
            state = state &* 6_364_136_223_846_793_005 &+ 1_442_695_040_888_963_407
            return Int(state >> 33) % limit
        }
        func text(_ longest: Int) -> String { (0 ... pick(longest)).map { _ in pieces[pick(pieces.count)] }.joined() }
        for _ in 0 ..< 20_000 {
            let input = text(10), query = text(2)
            let index = VM.patternIndex(of: Array(query), in: input, from: 0)
            XCTAssertEqual(VM.characterIndex(of: query, in: input, from: 0), index, "\(input.debugDescription) / \(query.debugDescription)")
            XCTAssertEqual(LoomText.contains(input, query), LoomText.firstMatch(of: query, in: input) != nil, "\(input.debugDescription) / \(query.debugDescription)")
        }
        XCTAssertEqual(VM.characterIndex(of: "йй", in: "a йи\u{306} йй", from: 0), 2)
    }

    func testLowerCacheKeepsByteDistinctSpellings() {
        let composed = LoomText.lower(.string("Café"))
        let decomposed = LoomText.lower(.string("Cafe\u{301}"))
        XCTAssertEqual(Array(composed.text.utf8), Array("café".utf8))
        XCTAssertEqual(Array(decomposed.text.utf8), Array("cafe\u{301}".utf8))
        XCTAssertEqual(Array(LoomText.lower(.string("Café")).text.utf8), Array("café".utf8))
        XCTAssertEqual(Array(LoomText.lower(.string("Cafe\u{301}")).text.utf8), Array("cafe\u{301}".utf8))
        XCTAssertEqual(Array(LoomText.lower(.string("İ")).text.utf8), [0x69, 0xCC, 0x87])
        XCTAssertEqual(Array(LoomText.lower(.string("\u{212A}")).text.utf8), [0x6B])
        XCTAssertEqual(Array(LoomText.lower(.string("ПРИВЕТ")).text.utf8), Array("привет".utf8))
        XCTAssertEqual(Array(LoomText.lower(.string("CHLOÉ")).text.utf8), Array("chloé".utf8))
    }

    func testIndexCacheRepeatsTheSameHighlightSearch() {
        let text = "the meeting near station"
        let query = "station"
        let first = VM.characterIndex(of: query, in: text, from: 0)
        let second = VM.characterIndex(of: query, in: text, from: 0)
        XCTAssertEqual(first, 17)
        XCTAssertEqual(second, first)
        XCTAssertEqual(VM.characterIndex(of: "meet", in: text, from: 0), 4)
        XCTAssertEqual(VM.characterIndex(of: query, in: "cafe\u{301} station", from: 0), 5)
    }

    func testBindFilterAndHighlightsFollowTheSearchDocument() throws {
        let doc = try LoomCompiler.compile("""
        state query = ""
        state chats = []
        state messages = []
        func matches(text, q) = q == "" || contains(lower(text), q)
        func at(text, q) = q == "" ? -1 : indexOf(lower(text), q)
        func marked(text, q) = at(text, q) < 0 ? [["text": text]] : [
            ["text": substring(text, 0, at(text, q))],
            ["text": substring(text, at(text, q), at(text, q) + count(q)), "color": "accent", "background": "accent@0.15", "backgroundPadding": 0],
            ["text": substring(text, at(text, q) + count(q))]
        ]
        VStack {
            let q = lower(trim(query))
            let foundChats = filter(chats, c => matches(c.title, q) || matches(c.text, q))
            let foundMessages = filter(messages, m => matches(m.text, q))
            Text("\\(count(foundChats) + count(foundMessages))")
            for c in foundChats key c.id {
                Text(spans: marked(c.title, q))
                Text(spans: marked(c.text, q))
            }
            for m in foundMessages key m.id {
                Text(spans: marked(m.text, q))
            }
        }
        """)
        let runtime = LoomRuntime(document: doc, initialState: [
            "chats": .list([chat(1, "Station Hall", "near the bridge"), chat(2, "Cafe", "weekly sync")]),
            "messages": .list([message(1, "the meeting moved"), message(2, "ПРИВЕТ station"), message(3, "عندما نلتقي")]),
            "query": .string(""),
        ], trust: .app)
        _ = runtime.flush()
        runtime.set("query", .string("s"))
        _ = runtime.flush()
        runtime.set("query", .string("st"))
        _ = runtime.flush()
        runtime.set("query", .string("station"))
        _ = runtime.flush()
        runtime.set("query", .string("st"))
        _ = runtime.flush()
        runtime.set("query", .string(""))
        _ = runtime.flush()
        runtime.set("query", .string("при"))
        _ = runtime.flush()
        runtime.set("query", .string("نلتقي"))
        _ = runtime.flush()
        XCTAssertEqual(runtime.value(of: "query"), .string("نلتقي"))
        var texts: [String] = []
        runtime.root.forEachDescendant { if $0.kind == .text { texts.append($0.style.text) } }
        XCTAssertTrue(texts.contains { $0.contains("نلتقي") })
        XCTAssertFalse(texts.contains { $0.contains("weekly sync") })
    }

    func testLatin1LoweringUsesTheScriptPath() {
        XCTAssertEqual(LoomText.lowerScripts("Chloé Dubois"), "chloé dubois")
        XCTAssertEqual(LoomText.lowerScripts("Zoë"), "zoë")
        XCTAssertEqual(Array(LoomText.lower(.string("ÀÉÎ")).text.utf8), Array("àéî".utf8))
        XCTAssertNil(LoomText.lowerScripts("İstanbul"))
    }

    func testFusedLowerContainsAndIndexOfMatchLowercasedReference() {
        let texts = [
            "",
            "a",
            "Station Hall",
            "the meeting near STATION",
            "already lowercase text",
            "ПРИВЕТ мир",
            "Привет, Станислав! Ёлка и йод",
            "Chloé Dubois — Café",
            "Cafe\u{301} Station",
            "s\u{301}tation",
            "İstanbul bridge",
            "Kelvin \u{212A} scale",
            "Привет \u{212A}",
            "👍🏽 Station Привет",
            "line1\r\nStation",
            "abracadabra",
        ]
        let needles = [
            "",
            "s",
            "st",
            "station",
            "STATION",
            "a",
            "meet",
            "п",
            "при",
            "привет",
            "привет k",
            "ёлка",
            "йод",
            "i",
            "k",
            "café",
            "bra",
            "xyz",
        ]
        for text in texts {
            let lowered = LoomText.lower(.string(text)).text
            XCTAssertEqual(lowered, text.lowercased(), text)
            for needle in needles {
                let refContains = LoomText.contains(lowered, needle)
                let refIndex = VM.characterIndex(of: needle, in: lowered, from: 0)
                XCTAssertEqual(LoomText.containsLower(text, needle), refContains, "containsLower(\(text), \(needle))")
                XCTAssertEqual(LoomText.indexOfLower(text, needle), refIndex, "indexOfLower(\(text), \(needle))")
            }
        }
    }

    func testPaintOnlyHighlightChangeAcceptsSafeAndRejectsUnsafeSpans() {
        func plain(_ text: String) -> Value {
            .list([.record(["text": .string(text)])])
        }
        func highlighted(_ a: String, _ b: String, _ c: String, padding: Value? = .int(0)) -> Value {
            var mid: [String: Value] = [
                "text": .string(b),
                "color": .string("accent"),
                "background": .string("accent@0.15"),
            ]
            if let padding { mid["backgroundPadding"] = padding }
            return .list([
                .record(["text": .string(a)]),
                .record(mid),
                .record(["text": .string(c)]),
            ])
        }

        XCTAssertTrue(LoomSpans.isPaintOnlyHighlightChange(from: plain("Station Hall"), to: highlighted("", "Sta", "tion Hall")))
        XCTAssertTrue(LoomSpans.isPaintOnlyHighlightChange(from: highlighted("", "Sta", "tion Hall"), to: highlighted("", "Stat", "ion Hall")))
        XCTAssertTrue(LoomSpans.isPaintOnlyHighlightChange(from: highlighted("", "Stat", "ion Hall"), to: plain("Station Hall")))
        XCTAssertTrue(LoomSpans.isPaintOnlyHighlightChange(from: plain("Привет мир"), to: highlighted("При", "вет", " мир")))
        XCTAssertTrue(LoomSpans.isPaintOnlyHighlightChange(from: plain("Chloé Dubois"), to: highlighted("Chl", "oé", " Dubois")))
        XCTAssertTrue(LoomSpans.isPaintOnlyHighlightChange(from: plain("日本語 station"), to: highlighted("日本語 ", "sta", "tion")))
        XCTAssertTrue(LoomSpans.isPaintOnlyHighlightChange(from: plain("👍🏽 station"), to: highlighted("👍🏽 ", "sta", "tion")))
        XCTAssertTrue(LoomSpans.isPaintOnlyHighlightChange(from: plain(""), to: plain("")))

        XCTAssertFalse(LoomSpans.isPaintOnlyHighlightChange(from: plain("👍🏽station"), to: highlighted("👍🏽", "sta", "tion")))
        XCTAssertFalse(LoomSpans.isPaintOnlyHighlightChange(from: plain("station👍🏽"), to: highlighted("", "station", "👍🏽")))
        XCTAssertFalse(LoomSpans.isPaintOnlyHighlightChange(from: plain("عندما نلتقي"), to: highlighted("عندما ", "نلتقي", "")))
        XCTAssertFalse(LoomSpans.isPaintOnlyHighlightChange(from: plain("cafe\u{301} station"), to: highlighted("cafe\u{301} ", "sta", "tion")))
        XCTAssertFalse(LoomSpans.isPaintOnlyHighlightChange(from: plain("line1\nline2"), to: highlighted("line", "1\nli", "ne2")))
        XCTAssertFalse(LoomSpans.isPaintOnlyHighlightChange(from: plain("Station Hall"), to: highlighted("", "Sta", "tion Hall", padding: nil)))
        XCTAssertFalse(LoomSpans.isPaintOnlyHighlightChange(from: plain("Station Hall"), to: highlighted("", "Sta", "tion Hall", padding: .int(2))))
        XCTAssertFalse(LoomSpans.isPaintOnlyHighlightChange(from: plain("Station Hall"), to: highlighted("", "Sta", "tion Hall!")))
        XCTAssertFalse(LoomSpans.isPaintOnlyHighlightChange(
            from: plain("Station Hall"),
            to: .list([.record(["text": .string("Station"), "weight": .string("bold")]), .record(["text": .string(" Hall")])])
        ))
        XCTAssertFalse(LoomSpans.isPaintOnlyHighlightChange(
            from: plain("Station Hall"),
            to: .list([.record(["text": .string("Station"), "italic": .bool(true)]), .record(["text": .string(" Hall")])])
        ))
        XCTAssertFalse(LoomSpans.isPaintOnlyHighlightChange(
            from: plain("Station Hall"),
            to: .list([.record(["text": .string("Station"), "link": .string("mailto:a@example.com")]), .record(["text": .string(" Hall")])])
        ))
        XCTAssertFalse(LoomSpans.isPaintOnlyHighlightChange(
            from: plain("Station Hall"),
            to: .list([.record(["text": .string("Station"), "spoiler": .bool(true)]), .record(["text": .string(" Hall")])])
        ))
        let longText = String(repeating: "a", count: 1025)
        XCTAssertFalse(LoomSpans.isPaintOnlyHighlightChange(
            from: plain(longText),
            to: highlighted("", "a", String(repeating: "a", count: 1024))
        ))
        XCTAssertFalse(LoomSpans.isPaintOnlyHighlightChange(
            from: .spans(LoomParsedSpans(plain: "Station")),
            to: highlighted("", "Sta", "tion")
        ))
    }

    func testGlyphCaretRulesKeepsGlyphsEdgeCases() {
        XCTAssertTrue(LoomGlyphCaretRules.keepsGlyphs(recoloredAt: [3, 6], in: "Station Hall"))
        XCTAssertTrue(LoomGlyphCaretRules.keepsGlyphs(recoloredAt: [], in: "Station Hall"))
        XCTAssertFalse(LoomGlyphCaretRules.keepsGlyphs(recoloredAt: [0], in: "Station Hall"))
        XCTAssertFalse(LoomGlyphCaretRules.keepsGlyphs(recoloredAt: [12], in: "Station Hall"))
        XCTAssertFalse(LoomGlyphCaretRules.keepsGlyphs(recoloredAt: [-1], in: "Station Hall"))
        XCTAssertTrue(LoomGlyphCaretRules.keepsGlyphs(recoloredAt: [3, 6], in: "Привет мир"))
        XCTAssertFalse(LoomGlyphCaretRules.keepsGlyphs(recoloredAt: [2], in: "cafe\u{301} test"))
        XCTAssertFalse(LoomGlyphCaretRules.keepsGlyphs(recoloredAt: [2], in: "عندما نلتقي"))
        XCTAssertTrue(LoomGlyphCaretRules.keepsGlyphs(recoloredAt: [2, 4], in: "hello عندما"))
        XCTAssertTrue(LoomGlyphCaretRules.keepsGlyphs(recoloredAt: [6, 9], in: "👨\u{200D}👩 hi there"))
        XCTAssertFalse(LoomGlyphCaretRules.keepsGlyphs(recoloredAt: [2], in: "a\nb"))
        XCTAssertFalse(LoomGlyphCaretRules.keepsGlyphs(recoloredAt: [100], in: "Привет"))
    }

    func testSearchFilterPrefixHistoryInvalidationAndInlineFallback() throws {
        let initialChats = [
            chat(1, "Station Alpha", "bridge meeting"),
            chat(2, "Alpha Cafe", "station coffee"),
            chat(3, "Привет чат", "йогой и и\u{306} утро"),
            chat(4, "Kelvin \u{212A}", "temperature"),
            chat(5, "Café", "cafe\u{301} sync"),
        ]
        let initialMessages = [
            message(1, "station coffee near bridge"),
            message(2, "weekly sync notes"),
            message(3, "ПРИВЕТ и йога"),
            message(4, "hello \u{212A} kelvin"),
        ]
        let rt = try runtime(initialChats, initialMessages)
        let queries = [
            "a", "al", "alp", "alph", "alpha", "al", "a",
            "s", "st", "sta", "stat", "stati", "statio", "station",
            "b", "br", "bri", "brid", "bridg", "bridge",
            "s", "station", "при", "прив", "й", "k", "café", "",
        ]
        for q in queries {
            apply(rt, q)
            let expectedChats = initialChats.compactMap { item -> Int? in
                guard case let .record(r) = item,
                      let title = r["title"]?.text,
                      let text = r["text"]?.text,
                      let id = r["id"]?.asInt else { return nil }
                if q.isEmpty { return id }
                return (lowered(title).contains(q) || lowered(text).contains(q)) ? id : nil
            }
            let expectedMessages = initialMessages.compactMap { item -> Int? in
                guard case let .record(r) = item,
                      let text = r["text"]?.text,
                      let id = r["id"]?.asInt else { return nil }
                if q.isEmpty { return id }
                return lowered(text).contains(q) ? id : nil
            }
            XCTAssertEqual(ids(rt, "foundChats"), expectedChats, "chats for \(q)")
            XCTAssertEqual(ids(rt, "foundMessages"), expectedMessages, "messages for \(q)")
        }

        let replacedChats = [
            chat(10, "Harbor", "ferry pier"),
            .record(["id": .int(11), "title": .string("Harbor North"), "text": .int(99)]),
        ]
        rt.set("chats", .list(replacedChats))
        apply(rt, "harbor")
        XCTAssertEqual(ids(rt, "foundChats"), [10, 11])
        apply(rt, "harbors")
        XCTAssertEqual(ids(rt, "foundChats"), [])
        apply(rt, "harbor")
        XCTAssertEqual(ids(rt, "foundChats"), [10, 11])
        apply(rt, "ferry")
        XCTAssertEqual(ids(rt, "foundChats"), [10])
        apply(rt, "")
        XCTAssertEqual(ids(rt, "foundChats"), [10, 11])

        let inlineDoc = try LoomCompiler.compile("""
        state q = ""
        state rows = []
        state outLower = []
        state outRaw = []
        on run() {
            outLower = filter(rows, r => q == "" || contains(lower(r.text), q))
            outRaw = filter(rows, r => q == "" || contains(r.text, q))
        }
        Text("x")
        """)
        let inlineRT = LoomRuntime(document: inlineDoc, initialState: [
            "rows": .list([message(1, "Station Hall"), message(2, "station hall"), message(3, "Привет")]),
            "q": .string(""),
        ], trust: .app)
        for q in ["s", "st", "station", "st", "S", "St", "при", ""] {
            inlineRT.set("q", .string(q))
            XCTAssertTrue(inlineRT.handle("run"))
            let expectLower = q.isEmpty ? [1, 2, 3] : ([1, 2, 3].filter { idx in
                let text = ["Station Hall", "station hall", "Привет"][idx - 1]
                return lowered(text).contains(q)
            })
            let expectRaw = q.isEmpty ? [1, 2, 3] : ([1, 2, 3].filter { idx in
                let text = ["Station Hall", "station hall", "Привет"][idx - 1]
                return text.contains(q)
            })
            XCTAssertEqual(ids(inlineRT, "outLower"), expectLower, "inline lower \(q)")
            XCTAssertEqual(ids(inlineRT, "outRaw"), expectRaw, "inline raw \(q)")
        }
    }

    func testSubstringIncrementalHintMatchesDirectSubstring() {
        let samples = [
            "the meeting near station",
            "Привет мир станция",
            "عندما نلتقي في المحطة",
            "cafe\u{301} station e\u{301}clair",
            "👍🏽 👨\u{200D}👩 station",
            "line1\r\nstation\r\nend",
        ]
        var hint: (text: String, pos: Int, byte: Int)? = nil
        for sample in samples {
            let total = sample.count
            let steps: [(Int, Int?)] = [
                (0, 0),
                (0, 3),
                (3, 6),
                (6, nil),
                (2, 5),
                (5, total),
                (total, nil),
                (total + 4, total + 8),
                (4, 2),
            ]
            for (from, to) in steps {
                let expected = LoomText.substring(sample, from: from, to: to)
                let actual = LoomText.substring(sample, from: from, to: to, hint: &hint)
                XCTAssertEqual(actual, expected, "\(sample.debugDescription) [\(from), \(String(describing: to))]")
            }
        }
    }

    func testRuntimePaintOnlySpanDirtyAndLazyPrefixKeyReconcile() throws {
        let spanDoc = try LoomCompiler.compile("""
        state spans = [["text": "Station Hall"]]
        Text(spans: spans).id("t")
        """)
        let spanRT = LoomRuntime(document: spanDoc, trust: .app)
        _ = spanRT.flush()
        var foundText: Element? = spanRT.root.kind == .text ? spanRT.root : nil
        if foundText == nil { spanRT.root.forEachDescendant { if $0.kind == .text { foundText = $0 } } }
        let textEl = try XCTUnwrap(foundText)
        textEl.setBit(Element.measuredBit, true)
        textEl.dirty = []

        spanRT.set("spans", .list([
            .record(["text": .string("Sta"), "color": .string("accent"), "background": .string("accent@0.15"), "backgroundPadding": .int(0)]),
            .record(["text": .string("tion Hall")]),
        ]))
        _ = spanRT.flush()
        XCTAssertTrue(textEl.dirty.contains(.paint))
        XCTAssertFalse(textEl.dirty.contains(.layout))

        textEl.dirty = []
        spanRT.set("spans", .list([
            .record(["text": .string("Sta"), "color": .string("accent"), "background": .string("accent@0.15"), "backgroundPadding": .int(2)]),
            .record(["text": .string("tion Hall")]),
        ]))
        _ = spanRT.flush()
        XCTAssertTrue(textEl.dirty.contains(.layout))

        textEl.dirty = []
        spanRT.set("spans", .list([.record(["text": .string("عندما نلتقي")])]))
        _ = spanRT.flush()
        textEl.setBit(Element.measuredBit, true)
        textEl.dirty = []
        spanRT.set("spans", .list([
            .record(["text": .string("عندما ")]),
            .record(["text": .string("نلتقي"), "color": .string("accent")]),
        ]))
        _ = spanRT.flush()
        XCTAssertTrue(textEl.dirty.contains(.layout))

        let lazyDoc = try LoomCompiler.compile("""
        state items = []
        ScrollView {
            LazyVStack {
                for item in items key "c\\(item.id)" {
                    Text(item.title)
                }
            }
        }
        """)
        let lazyRT = LoomRuntime(document: lazyDoc, initialState: [
            "items": .list([
                .record(["id": .int(1), "title": .string("One")]),
                .record(["id": .string("042"), "title": .string("LeadingZero")]),
                .record(["id": .int(42), "title": .string("FortyTwo")]),
            ])
        ], trust: .app)
        _ = lazyRT.flush()
        let fe = try XCTUnwrap(lazyRT.lazyForEaches.first)
        let row0 = try XCTUnwrap(lazyRT.realize(fe, row: 0))
        let row1 = try XCTUnwrap(lazyRT.realize(fe, row: 1))
        let row2 = try XCTUnwrap(lazyRT.realize(fe, row: 2))
        _ = lazyRT.flush()

        lazyRT.set("items", .list([
            .record(["id": .int(99), "title": .string("Inserted")]),
            .record(["id": .int(42), "title": .string("FortyTwoUpdated")]),
            .record(["id": .string("042"), "title": .string("LeadingZeroUpdated")]),
        ]))
        _ = lazyRT.flush()
        XCTAssertEqual(fe.rowCount, 3)
        XCTAssertNil(fe.lazyRows?[0])
        XCTAssertTrue(fe.lazyRows?[1] === row2)
        XCTAssertTrue(fe.lazyRows?[2] === row1)
        XCTAssertFalse(fe.children.contains { $0 === row0 })
    }
}
