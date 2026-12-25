struct LoomSearch {
    private static let predicate: [Instr] = [
        .local(1), .push(.string("")), .binary(.eq), .shortCircuit(.or, 8),
        .local(0), .call(.lower, 1), .local(1), .call(.contains, 2)
    ]
    private static let filterLimit = 4
    private var filters: [Int: Filter] = [:]

    mutating func eval(_ index: Int, slots: [Value], locals: ValueBuffer, program: [Expr], work: inout Int) -> Value? {
        let code = program[index].code
        guard code.count == 2, case let .slot(slot) = code[0], case let .each(.filter, body, base) = code[1],
              slots.indices.contains(Int(slot)), case let .list(items) = slots[Int(slot)] else { return nil }
        let filter: Filter
        if let cached = filters[index] {
            filter = cached
        } else {
            guard program.indices.contains(Int(body)),
                  let compiled = Filter(program[Int(body)].code, item: Int32(base), program: program) else { return nil }
            if filters.count >= Self.filterLimit { filters.removeAll(keepingCapacity: true) }
            filters[index] = compiled
            filter = compiled
        }
        var steps = code.count
        guard case let .string(query) = filter.query.value(slots, locals, &steps),
              let hits = filter.run(items, query, &steps) else { return nil }
        work += steps
        return hits
    }

    private final class Filter {
        enum Kind {
            case helper
            case inline(lowercased: Bool)
        }

        let kind: Kind
        let query: Operand
        let fields: [LoomFieldSite]

        init?(_ code: [Instr], item: Int32, program: [Expr]) {
            if let helper = Self.parseHelper(code, item: item, program: program) {
                self.kind = .helper
                self.query = helper.query
                self.fields = helper.fields
                return
            }
            if let inline = Self.parseInline(code, item: item) {
                self.kind = .inline(lowercased: inline.lowercased)
                self.query = inline.query
                self.fields = inline.fields
                return
            }
            return nil
        }

        private static func parseHelper(_ code: [Instr], item: Int32, program: [Expr]) -> (query: Operand, fields: [LoomFieldSite])? {
            guard code.count == 4 || code.count == 9,
                  case .local(item) = code[0], case let .field(first) = code[1],
                  let query = Operand(code[2]), query.isLoopInvariant(before: Int(item)),
                  case let .apply(fn, 2) = code[3], program.indices.contains(Int(fn)),
                  program[Int(fn)].code == LoomSearch.predicate else { return nil }
            if case .constant = query { return nil }
            if code.count == 4 {
                return (query, [first])
            }
            guard case .shortCircuit(.or, 9) = code[4], case .local(item) = code[5],
                  case let .field(second) = code[6], code[7] == code[2], code[8] == code[3] else { return nil }
            return (query, [first, second])
        }

        private static func parseInline(_ code: [Instr], item: Int32) -> (query: Operand, fields: [LoomFieldSite], lowercased: Bool)? {
            guard code.count == 8 || code.count == 9 else { return nil }
            let queryInstr: Instr
            if case .push(.string("")) = code[1], case .binary(.eq) = code[2] {
                queryInstr = code[0]
            } else if case .push(.string("")) = code[0], case .binary(.eq) = code[2] {
                queryInstr = code[1]
            } else {
                return nil
            }
            guard let query = Operand(queryInstr), query.isLoopInvariant(before: Int(item)) else { return nil }
            if case .constant = query { return nil }
            guard case let .shortCircuit(.or, target) = code[3], Int(target) == code.count,
                  case .local(item) = code[4], case let .field(field) = code[5] else { return nil }
            if code.count == 8 {
                guard code[6] == queryInstr, case .call(.contains, 2) = code[7] else { return nil }
                return (query, [field], false)
            }
            guard case .call(.lower, 1) = code[6], code[7] == queryInstr, case .call(.contains, 2) = code[8] else { return nil }
            return (query, [field], true)
        }

        private struct QueryCache {
            let query: String
            let unique: Bool
            let hits: [Value]
            let totalSteps: Int
            let candidates: [Int]?
            let missedRows: Int
            let missedCostSum: Int
        }

        private static let cellLimit = 8192
        private static let byteLimit = 1 << 20
        private static let historyLimit = 16
        private static let fieldCallSteps = 4 + 1
        private static let emptyQuerySteps = 4
        private var valid: [Bool] = []
        private var sources: [String] = []
        private var lowers: [String] = []
        private var costs: [Int] = []
        private var masks: [UInt64] = []
        private var cellGenerations: [UInt64] = []
        private var bytes = 0
        private var lastItems: [Value] = []
        private var generation: UInt64 = 0
        private var allRecordsVerified = false
        private var history: [QueryCache] = []

        private static func charMask(_ text: String) -> UInt64 {
            var mask: UInt64 = 0
            if #available(macOS 26, *) {
                let bytes = text.utf8.span
                let n = bytes.count
                var i = 0
                while i < n {
                    let b = bytes[i]
                    if b < 0x80 {
                        if b &- 97 < 26 { mask |= UInt64(1) &<< UInt64(b &- 97) }
                        i += 1
                    } else if b == 0xD0, i + 1 < n {
                        let next = bytes[i + 1]
                        if next >= 0xB0, next <= 0xBF { mask |= UInt64(1) &<< UInt64(26 + Int(next &- 0xB0)) }
                        i += 2
                    } else if b == 0xD1, i + 1 < n {
                        let next = bytes[i + 1]
                        if next >= 0x80, next <= 0x8F { mask |= UInt64(1) &<< UInt64(42 + Int(next &- 0x80)) }
                        i += 2
                    } else {
                        i += 1
                    }
                }
                return mask
            }
            var prev: UInt8 = 0
            for b in text.utf8 {
                if b < 0x80 {
                    if b &- 97 < 26 { mask |= UInt64(1) &<< UInt64(b &- 97) }
                    prev = 0
                } else if prev == 0xD0 {
                    if b >= 0xB0, b <= 0xBF { mask |= UInt64(1) &<< UInt64(26 + Int(b &- 0xB0)) }
                    prev = 0
                } else if prev == 0xD1 {
                    if b >= 0x80, b <= 0x8F { mask |= UInt64(1) &<< UInt64(42 + Int(b &- 0x80)) }
                    prev = 0
                } else {
                    prev = b
                }
            }
            return mask
        }

        private static func isPlainASCIIQuery(_ query: String) -> Bool {
            if #available(macOS 26, *) {
                #if compiler(>=6.3)
                let q = query.utf8Span
                guard q.isKnownASCII else { return false }
                let span = q.span
                return span.count > 0 && span[0] != 10 && span[span.count - 1] != 13
                #else
                return false
                #endif
            }
            return false
        }

        private func resetStorage(count: Int) {
            if valid.count != count {
                valid = Array(repeating: false, count: count)
                sources = Array(repeating: "", count: count)
                lowers = Array(repeating: "", count: count)
                costs = Array(repeating: 0, count: count)
                masks = Array(repeating: 0, count: count)
                cellGenerations = Array(repeating: 0, count: count)
                bytes = 0
            }
            generation &+= 1
            if generation == 0 {
                generation = 1
                for i in cellGenerations.indices { cellGenerations[i] = 0 }
            }
            allRecordsVerified = false
            history.removeAll(keepingCapacity: true)
        }

        private func recordHistory(_ entry: QueryCache) {
            if history.count >= Self.historyLimit { history.removeFirst() }
            history.append(entry)
        }

        private func findPrefixCache(for query: String) -> QueryCache? {
            var best: QueryCache?
            let qLen = query.utf8.count
            for entry in history {
                guard entry.unique, let cand = entry.candidates,
                      entry.query.utf8.count < qLen,
                      query.utf8.starts(with: entry.query.utf8) else { continue }
                if let current = best, let currentCand = current.candidates, cand.count >= currentCand.count { continue }
                best = entry
            }
            return best
        }

        private static func matchUnique(_ text: String, _ query: String, cellMask: UInt64, queryMask: UInt64, asciiQuery: Bool) -> (matched: Bool, rawHit: Bool) {
            if (cellMask & queryMask) != queryMask { return (false, false) }
            if #available(macOS 26, *) {
                #if compiler(>=6.3)
                if asciiQuery {
                    let input = text.utf8Span
                    if input.isKnownASCII {
                        let found = LoomText.search(input.span, query.utf8Span.span)
                        return (found, found)
                    }
                }
                #endif
                let bytes = text.utf8.span
                let needle = query.utf8.span
                guard let at = LoomText.find(bytes, needle) else { return (false, false) }
                if LoomText.isBoundary(bytes, before: at),
                   LoomText.isBoundary(bytes, after: at + needle.count) { return (true, true) }
            } else {
                guard let at = LoomText.find(text.utf8, query.utf8) else { return (false, false) }
                if LoomText.wholeMatch(in: text, at: at, length: query.utf8.count) { return (true, true) }
            }
            return (LoomText.contains(text, query), true)
        }

        private func cellValue(_ text: String, at index: Int, lowercased: Bool) -> (text: String, cost: Int, mask: UInt64)? {
            if valid[index], LoomText.identical(sources[index], text) {
                cellGenerations[index] = generation
                return (lowers[index], costs[index], masks[index])
            }
            let folded: String
            let cost: Int
            if lowercased {
                guard case let .string(lower) = LoomText.lower(.string(text)) else { return nil }
                folded = lower
                cost = (text.utf8.count >> 5) + (lower.utf8.count >> 5)
            } else {
                folded = text
                cost = text.utf8.count >> 5
            }
            let mask = Self.charMask(folded)
            if valid[index] { bytes -= sources[index].utf8.count + lowers[index].utf8.count }
            let size = text.utf8.count + folded.utf8.count
            if bytes + size <= Self.byteLimit {
                valid[index] = true
                sources[index] = text
                lowers[index] = folded
                costs[index] = cost
                masks[index] = mask
                cellGenerations[index] = generation
                bytes += size
            } else {
                valid[index] = false
                sources[index] = ""
                lowers[index] = ""
                costs[index] = 0
                masks[index] = 0
                cellGenerations[index] = 0
            }
            return (folded, cost, mask)
        }

        func run(_ items: [Value], _ query: String, _ steps: inout Int) -> Value? {
            guard items.count <= Self.cellLimit / fields.count else { return nil }
            switch kind {
            case .helper:
                return runHelper(items, query, &steps)
            case let .inline(lowercased):
                return runInline(items, query, lowercased: lowercased, &steps)
            }
        }

        private func runHelper(_ items: [Value], _ query: String, _ steps: inout Int) -> Value? {
            let rowSteps = 1 + (fields.count - 1)
            let count = items.count * fields.count
            let sameSource = valid.count == count && generation != 0 && LazyEdit.sameListStorage(items, lastItems)
            if query.isEmpty {
                if !sameSource || !allRecordsVerified {
                    for item in items {
                        guard case .record = item else { return nil }
                    }
                    if sameSource { allRecordsVerified = true }
                }
                steps += items.count * (rowSteps + Self.fieldCallSteps + Self.emptyQuerySteps)
                guard steps <= LoomRuntimeLimits.appExpressionSteps else { return nil }
                return .list(items)
            }
            if !sameSource {
                resetStorage(count: count)
                lastItems = items
            } else {
                for entry in history where LoomText.identical(entry.query, query) {
                    steps += entry.totalSteps
                    guard steps <= LoomRuntimeLimits.appExpressionSteps else { return nil }
                    return .list(entry.hits)
                }
            }
            let unique = LoomText.hasOneSpelling(query.utf8)
            let queryMask = unique ? Self.charMask(query) : 0
            let asciiQuery = unique && Self.isPlainASCIIQuery(query)
            let queryCost = query.utf8.count >> 5
            let callCost = Self.fieldCallSteps + LoomSearch.predicate.count + 2 * queryCost
            let startSteps = steps
            var hits: [Value] = []
            var candidates: [Int] = []
            var missedRows = 0
            var missedCostSum = 0
            var prefixCandidates: [Int]? = nil
            if sameSource, unique, let prev = findPrefixCache(for: query), let prevCandidates = prev.candidates {
                let baseMissedSteps = prev.missedRows * (rowSteps + fields.count * callCost) + prev.missedCostSum
                if steps + baseMissedSteps <= LoomRuntimeLimits.appExpressionSteps {
                    steps += baseMissedSteps
                    missedRows = prev.missedRows
                    missedCostSum = prev.missedCostSum
                    prefixCandidates = prevCandidates
                }
            }
            for offset in 0..<(prefixCandidates?.count ?? items.count) {
                let row = prefixCandidates?[offset] ?? offset
                let item = items[row]
                steps += rowSteps
                let base = row * fields.count
                var rowRawHit = false
                var rowCostSum = 0
                for column in 0..<fields.count {
                    let idx = base + column
                    let folded: String
                    let cost: Int
                    let cellMask: UInt64
                    if sameSource, cellGenerations[idx] == generation {
                        cost = costs[idx]
                        cellMask = masks[idx]
                        steps += callCost + cost
                        guard steps <= LoomRuntimeLimits.appExpressionSteps else { return nil }
                        rowCostSum += cost
                        if unique, (cellMask & queryMask) != queryMask { continue }
                        folded = lowers[idx]
                    } else {
                        guard case let .record(record) = item,
                              case let .string(text) = fields[column].read(record),
                              let resolved = cellValue(text, at: idx, lowercased: true) else {
                            lastItems = []
                            return nil
                        }
                        folded = resolved.text
                        cost = resolved.cost
                        cellMask = resolved.mask
                        steps += callCost + cost
                        guard steps <= LoomRuntimeLimits.appExpressionSteps else { return nil }
                        rowCostSum += cost
                        if unique, (cellMask & queryMask) != queryMask { continue }
                    }
                    if unique {
                        let res = Self.matchUnique(folded, query, cellMask: cellMask, queryMask: queryMask, asciiQuery: asciiQuery)
                        if res.rawHit { rowRawHit = true }
                        if res.matched {
                            hits.append(item)
                            break
                        }
                    } else if LoomText.contains(folded, query) {
                        hits.append(item)
                        break
                    }
                }
                if unique {
                    if rowRawHit {
                        candidates.append(row)
                    } else {
                        missedRows += 1
                        missedCostSum += rowCostSum
                    }
                }
            }
            if prefixCandidates == nil { allRecordsVerified = true }
            recordHistory(QueryCache(query: query, unique: unique, hits: hits, totalSteps: steps - startSteps, candidates: unique ? candidates : nil, missedRows: missedRows, missedCostSum: missedCostSum))
            return .list(hits)
        }

        private func runInline(_ items: [Value], _ query: String, lowercased: Bool, _ steps: inout Int) -> Value? {
            if query.isEmpty {
                steps += items.count * (1 + Self.emptyQuerySteps)
                guard steps <= LoomRuntimeLimits.appExpressionSteps else { return nil }
                return .list(items)
            }
            let count = items.count
            let sameSource = valid.count == count && generation != 0 && LazyEdit.sameListStorage(items, lastItems)
            if !sameSource {
                resetStorage(count: count)
                lastItems = items
            } else {
                for entry in history where LoomText.identical(entry.query, query) {
                    steps += entry.totalSteps
                    guard steps <= LoomRuntimeLimits.appExpressionSteps else { return nil }
                    return .list(entry.hits)
                }
            }
            let unique = LoomText.hasOneSpelling(query.utf8)
            let queryMask = unique ? Self.charMask(query) : 0
            let asciiQuery = unique && Self.isPlainASCIIQuery(query)
            let queryCost = query.utf8.count >> 5
            let bodySteps = lowercased ? 9 : 8
            let rowBaseSteps = 1 + bodySteps + 2 * queryCost
            let field = fields[0]
            let startSteps = steps
            var hits: [Value] = []
            var candidates: [Int] = []
            var missedRows = 0
            var missedCostSum = 0
            var prefixCandidates: [Int]? = nil
            if sameSource, unique, let prev = findPrefixCache(for: query), let prevCandidates = prev.candidates {
                let baseMissedSteps = prev.missedRows * rowBaseSteps + prev.missedCostSum
                if steps + baseMissedSteps <= LoomRuntimeLimits.appExpressionSteps {
                    steps += baseMissedSteps
                    missedRows = prev.missedRows
                    missedCostSum = prev.missedCostSum
                    prefixCandidates = prevCandidates
                }
            }
            for offset in 0..<(prefixCandidates?.count ?? items.count) {
                let row = prefixCandidates?[offset] ?? offset
                let item = items[row]
                let text: String
                let cost: Int
                let cellMask: UInt64
                if sameSource, cellGenerations[row] == generation {
                    cost = costs[row]
                    cellMask = masks[row]
                    steps += rowBaseSteps + cost
                    guard steps <= LoomRuntimeLimits.appExpressionSteps else { return nil }
                    if unique, (cellMask & queryMask) != queryMask {
                        missedRows += 1
                        missedCostSum += cost
                        continue
                    }
                    text = lowers[row]
                } else {
                    guard case let .record(record) = item,
                          case let .string(raw) = field.read(record),
                          let resolved = cellValue(raw, at: row, lowercased: lowercased) else {
                        lastItems = []
                        return nil
                    }
                    text = resolved.text
                    cost = resolved.cost
                    cellMask = resolved.mask
                    steps += rowBaseSteps + cost
                    guard steps <= LoomRuntimeLimits.appExpressionSteps else { return nil }
                    if unique, (cellMask & queryMask) != queryMask {
                        missedRows += 1
                        missedCostSum += cost
                        continue
                    }
                }
                if unique {
                    let res = Self.matchUnique(text, query, cellMask: cellMask, queryMask: queryMask, asciiQuery: asciiQuery)
                    if res.rawHit {
                        candidates.append(row)
                    } else {
                        missedRows += 1
                        missedCostSum += cost
                    }
                    if res.matched { hits.append(item) }
                } else if LoomText.contains(text, query) {
                    hits.append(item)
                }
            }
            recordHistory(QueryCache(query: query, unique: unique, hits: hits, totalSteps: steps - startSteps, candidates: unique ? candidates : nil, missedRows: missedRows, missedCostSum: missedCostSum))
            return .list(hits)
        }
    }
}
