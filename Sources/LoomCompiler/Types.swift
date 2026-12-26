import LoomCore

indirect enum LoomType: Hashable, CustomStringConvertible {
    case named(String)
    case list(LoomType)
    case dictionary(LoomType, LoomType)
    case optional(LoomType)
    case null
    case unknown

    static let builtins: Set<String> = ["string", "int", "double", "number", "bool", "value", "any", "record", "date", "fn"]

    var description: String {
        switch self {
        case let .named(name): return Codegen.displayName(name)
        case let .list(element): return "[\(element)]"
        case let .dictionary(key, value): return "[\(key): \(value)]"
        case let .optional(wrapped): return "\(wrapped)?"
        case .unknown: return "unknown"
        case .null: return "nil"
        }
    }

    func description(beside other: LoomType) -> String {
        description == other.description ? "a different \(self)" : description
    }

    var unwrapped: LoomType {
        if case let .optional(wrapped) = self { return wrapped }
        return self
    }

    var element: LoomType? {
        switch unwrapped {
        case let .list(type), let .dictionary(_, type): return type
        default: return nil
        }
    }

    var iterated: LoomType? {
        if case let .list(type) = unwrapped { return type }
        return nil
    }
}

struct FunctionTypes {
    let parameters: [String: LoomType]
    let result: LoomType?
    let generics: Set<String>

    var isHigherOrder: Bool { parameters.values.contains(.named("fn")) }
}

struct TypeDeclaration {
    enum Shape {
        case record([String: LoomType])
        case enumeration(Set<String>)
    }

    let shape: Shape
    let loc: Location
    let payloads: [String: LoomType]
    let orderedCases: [String]

    init(shape: Shape, loc: Location, payloads: [String: LoomType], orderedCases: [String] = []) {
        self.shape = shape
        self.loc = loc
        self.payloads = payloads
        self.orderedCases = orderedCases
    }

    var bareCases: [String] {
        orderedCases.filter { payloads[$0] == nil }
    }
}

extension Parser {
    mutating func typeName() throws -> LoomType {
        try enter()
        defer { depth -= 1 }
        let type: LoomType
        if isSymbol("[") {
            next()
            let element = try typeName()
            if isSymbol(":") {
                next()
                type = .dictionary(element, try typeName())
            } else {
                type = .list(element)
            }
            try expect("]")
        } else {
            var name = try ident()
            if moduleAliases.contains(name), isSymbol("."), case .ident = tokens[min(p + 1, tokens.count - 1)].kind {
                next()
                name += "." + (try ident())
            }
            type = .named(name)
        }
        if isSymbol("?") { next(); return .optional(type) }
        return type
    }

    mutating func typeDeclaration(isEnum: Bool, loc: Location) throws -> TypeDeclaration {
        try expect("{")
        var fields: [String: LoomType] = [:]
        var cases = Set<String>()
        var ordered: [String] = []
        var payloads: [String: LoomType] = [:]
        while !isSymbol("}") {
            let nameLocation = self.loc
            let name = try ident()
            guard cases.insert(name).inserted else { throw CompileError(message: "duplicate \(isEnum ? "case" : "field") \(name)", line: nameLocation.line, column: nameLocation.column) }
            ordered.append(name)
            if !isEnum {
                try expect(":")
                fields[name] = try typeName()
            } else if isSymbol("(") {
                next()
                payloads[name] = try typeName()
                try expect(")")
            }
            if isSymbol(",") { next() } else if !isSymbol("}") { throw error("expected ',' or '}'") }
        }
        next()
        guard !cases.isEmpty else { throw error("a type must declare at least one \(isEnum ? "case" : "field")") }
        return TypeDeclaration(shape: isEnum ? .enumeration(cases) : .record(fields), loc: loc, payloads: payloads, orderedCases: isEnum ? ordered : [])
    }
}

struct TypeCompletion: Error {
    static let marker = "@loomCompleteMember"
    let fields: [(String, String)]
    let isEnum: Bool
}

extension Codegen {
    var checksTypes: Bool {
        (!file.types.isEmpty && !preludeTypesOnly) || !file.stateTypes.isEmpty || !file.functionTypes.isEmpty
    }

    func declaration(_ type: LoomType) -> TypeDeclaration.Shape? {
        guard case let .named(name) = type.unwrapped else { return nil }
        return file.types[name]?.shape ?? (name == "date" ? .record(["seconds": .named("number")]) : nil)
    }

    private func recordMemberType(_ field: String, of type: LoomType) -> LoomType? {
        guard case let .record(fields)? = declaration(type), let member = fields[field] else { return nil }
        if case .optional = type, member == member.unwrapped { return .optional(member) }
        return member
    }

    func validateType(_ type: LoomType, _ loc: Location?, generics: Set<String> = []) throws {
        work.add(1)
        switch type {
        case let .named(name):
            guard LoomType.builtins.contains(name) || file.types[name] != nil || generics.contains(name) else { throw error("unknown type \(name)", loc) }
        case let .optional(type), let .list(type):
            try validateType(type, loc, generics: generics)
        case let .dictionary(key, value):
            try validateType(key, loc, generics: generics)
            try validateType(value, loc, generics: generics)
        case .null, .unknown: break
        }
    }

    func validateDeclarations() throws {
        for (name, entry) in (ownTypes ?? file.types).sorted(by: { $0.key < $1.key }) {
            let module = name.hasPrefix("@") ? Int(name.dropFirst().prefix { $0 != "." }) ?? 0 : 0
            try locating(in: module) {
                if case let .record(fields) = entry.shape {
                    for (_, fieldType) in fields.sorted(by: { $0.key < $1.key }) { try validateType(fieldType, entry.loc) }
                }
                for type in entry.payloads.values { try validateType(type, entry.loc) }
            }
        }
        for (name, _, loc) in file.state {
            if let type = file.stateTypes[name] { try validateType(type, loc) }
        }
        for (name, function) in file.actionFunctions.sorted(by: { $0.key < $1.key }) {
            guard let types = file.functionTypes[name] else { continue }
            do {
                for parameter in function.params {
                    if let type = types.parameters[parameter] { try validateType(type, function.loc) }
                }
                if let result = types.result { try validateType(result, function.loc) }
            } catch let error as CompileError {
                throw Self.located(error, in: modules?.origins[name] ?? 0, of: modules)
            }
        }
        for function in file.functions {
            guard let types = file.functionTypes[function.name] else { continue }
            try locating(in: modules?.origins[function.name] ?? 0) {
                for name in function.params {
                    if let type = types.parameters[name] { try validateType(type, function.loc, generics: types.generics) }
                }
                if let result = types.result { try validateType(result, function.loc, generics: types.generics) }
            }
        }
        for (name, component) in file.components { try validateParameters(component, name) }
        guard ownTypes == nil else { return }
        for (name, component) in preludeComponents where file.components[name] == nil { try validateParameters(component, name) }
    }

    private func validateParameters(_ component: ComponentAST, _ name: String) throws {
        try locating(in: modules?.origins[name] ?? 0) {
            for type in component.paramTypes.values { try validateType(type, component.loc) }
        }
    }

    private func locating(in module: Int, _ body: () throws -> Void) throws {
        do {
            try body()
        } catch let error as CompileError {
            throw Codegen.located(error, in: module, of: modules)
        }
    }

    func requireType(_ expression: ExprAST, _ expected: LoomType, scope: Scope, loc: Location?, depth: Int = 0) throws {
        try work.spend(1)
        guard depth < 128 else { throw error("typed expression is too deeply nested", loc) }
        if case let .ident(name, _) = expression, let original = loweredExpressions[name], !compatible(typeOf(expression, scope), with: expected) {
            return try requireType(original, expected, scope: scope, loc: loc, depth: depth + 1)
        }
        if unrolling > 0, Self.projects(expression) {
            let (literal, origin) = resolved(expression, scope, members: true)
            switch literal {
            case .record, .list: return try requireType(literal, expected, scope: origin, loc: loc, depth: depth + 1)
            default: break
            }
        }
        switch (expected, expression) {
        case (.optional, .literal(.null)): return
        case (.optional, let .ternary(_, yes, no)):
            try requireType(yes, expected, scope: scope, loc: loc, depth: depth + 1)
            try requireType(no, expected, scope: scope, loc: loc, depth: depth + 1)
            return
        case let (.optional(type), _):
            let actual = typeOf(expression, scope)
            if actual == .null { return }
            if case .optional = actual { break }
            try requireType(expression, type, scope: scope, loc: loc, depth: depth + 1)
            return
        case let (.list(element), .list(items)):
            for item in items { try requireType(item, element, scope: scope, loc: loc, depth: depth + 1) }
            return
        case let (.dictionary(key, element), .record(fields)):
            for (name, expression) in fields {
                try requireType(.literal(.string(name)), key, scope: scope, loc: loc, depth: depth + 1)
                try requireType(expression, element, scope: scope, loc: loc, depth: depth + 1)
            }
            return
        case let (.dictionary(key, element), .call(name, arguments, _)) where mergesRecords(name, scope):
            let elements = [element, element.unwrapped]
            for argument in arguments {
                if case let .record(fields) = argument {
                    for (_, value) in fields { try requireType(value, element, scope: scope, loc: loc, depth: depth + 1) }
                    continue
                }
                let baseType = typeOf(argument, scope, depth: depth + 1).unwrapped
                let matches: Bool
                if case let .record(fields)? = declaration(baseType) {
                    work.add(fields.count)
                    matches = fields.values.allSatisfy { field in elements.contains { compatible(field, with: $0) } }
                } else {
                    matches = elements.contains { compatible(baseType, with: .dictionary(key, $0)) } || [.null, .named("record"), .named("value"), .named("any")].contains(baseType)
                }
                guard matches else { throw error("expected \(expected), got \(baseType.description(beside: expected))", loc) }
            }
            return
        case (_, let .ternary(_, yes, no)):
            try requireType(yes, expected, scope: scope, loc: loc, depth: depth + 1)
            try requireType(no, expected, scope: scope, loc: loc, depth: depth + 1)
            return
        default: break
        }
        if let shape = declaration(expected) {
            func checkRecord(_ fields: [String: LoomType], _ arguments: some Sequence<ExprAST>, allowRepeats: Bool) throws {
                var found = Set<String>()
                var allLiterals = true
                work.add(fields.count)
                for argument in arguments {
                    if case let .record(values) = argument {
                        for (name, expr) in values {
                            guard found.insert(name).inserted || allowRepeats else { throw error("duplicate field \(name) on \(expected)", loc) }
                            guard let type = fields[name] else { throw error("unknown field \(name) on \(expected)", loc) }
                            try requireType(expr, type, scope: scope, loc: loc, depth: depth + 1)
                        }
                    } else {
                        allLiterals = false
                        let baseType = typeOf(argument, scope, depth: depth + 1)
                        guard compatible(baseType, with: expected) || baseType == .named("record") else {
                            throw error("expected \(expected), got \(baseType.description(beside: expected))", loc)
                        }
                    }
                }
                if allLiterals && found.count != fields.count {
                    let missing = fields.lazy.filter { name, fieldType in
                        if case .optional = fieldType { return false }
                        return !found.contains(name)
                    }.map(\.key).min()
                    if let missing { throw error("missing field \(missing) on \(expected)", loc) }
                }
            }
            switch (shape, expression) {
            case let (.record(fields), .record):
                return try checkRecord(fields, CollectionOfOne(expression), allowRepeats: false)
            case let (.record(fields), .call(name, arguments, _)) where mergesRecords(name, scope):
                return try checkRecord(fields, arguments, allowRepeats: true)
            case let (.enumeration(cases), .enumCase(name, _)):
                if name == TypeCompletion.marker, case let .named(type) = expected, let declared = file.types[type] {
                    throw TypeCompletion(fields: declared.bareCases.map { ($0, "\(expected)") }, isEnum: true)
                }
                guard cases.contains(name) else { throw error("unknown case \(name) on \(expected)", loc) }
                if case let .named(type) = expected, file.types[type]?.payloads[name] != nil { throw error("\(expected).\(name) requires a payload", loc) }
                return
            default: break
            }
        }
        let actual = typeOf(expression, scope)
        guard passes(actual, as: expected) else { throw error("expected \(expected), got \(actual.description(beside: expected))", loc) }
    }

    private func mergesRecords(_ name: String, _ scope: Scope) -> Bool {
        name == "$mergeRecord" || name == "mergeRecord" && pureDeclaration(modules?.symbol(name, module: scope.module) ?? name) == nil
    }

    static func projects(_ expression: ExprAST) -> Bool {
        switch expression {
        case .ident, .field, .index: return true
        default: return false
        }
    }

    func canonical(_ type: LoomType, module: Int = 0) -> LoomType {
        guard let modules, !work.isSpent else { return type }
        work.add(1)
        switch type {
        case let .named(name): return .named(modules.typeSymbol(name, module: module))
        case let .list(a): return .list(canonical(a, module: module))
        case let .optional(a): return .optional(canonical(a, module: module))
        case let .dictionary(k, v): return .dictionary(canonical(k, module: module), canonical(v, module: module))
        case .null, .unknown: return type
        }
    }

    func linkedType(_ type: LoomType?, _ scope: Scope) -> LoomType? {
        scope.module == 0 ? type : type.map { canonical($0, module: scope.module) }
    }

    func compatible(_ actual: LoomType, with expected: LoomType) -> Bool {
        guard work.count(expected) else { return true }
        if actual == expected || canonical(actual) == canonical(expected) || actual == .unknown || expected == .unknown || [.named("value"), .named("any")].contains(expected) { return true }
        switch (canonical(actual), canonical(expected)) {
        case (.named("int"), .named("double")), (.named("int"), .named("number")), (.named("double"), .named("number")): return true
        case let (.list(a), .list(b)), let (.optional(a), .optional(b)): return compatible(a, with: b)
        case let (.dictionary(ak, av), .dictionary(bk, bv)): return compatible(ak, with: bk) && compatible(av, with: bv)
        case let (a, .optional(b)): return a == .null || compatible(a, with: b)
        default: return false
        }
    }

    private func passes(_ actual: LoomType, as expected: LoomType) -> Bool {
        work.add(1)
        if compatible(actual, with: expected) { return true }
        switch (canonical(actual), canonical(expected)) {
        case let (.list(a), .list(b)), let (.optional(a), .optional(b)): return passes(a, as: b)
        case let (.dictionary(ak, av), .dictionary(bk, bv)): return compatible(ak, with: bk) && passes(av, as: bv)
        case let (.named("record"), .dictionary(key, _)), let (.dictionary(key, _), .named("record")): return compatible(.named("string"), with: key)
        case let (.named("record"), .named(name)), let (.named(name), .named("record")):
            guard case .record? = declaration(.named(name)) else { return false }
            return true
        default: return false
        }
    }

    func typeOf(_ expression: ExprAST, _ scope: Scope, depth: Int = 0) -> LoomType {
        guard depth < 64, !work.isSpent else { return .unknown }
        return work.counted(inferredType(expression, scope, depth: depth))
    }

    private func inferredType(_ expression: ExprAST, _ scope: Scope, depth: Int) -> LoomType {
        func infer(_ expression: ExprAST) -> LoomType { typeOf(expression, scope, depth: depth + 1) }
        switch expression {
        case let .ident(name, _), let .binding(name, _):
            if let type = scope.lookupType(name) { return type }
            if let (value, origin) = scope.lookupParam(name) { return typeOf(value, origin, depth: depth + 1) }
            return scope.module == 0 ? file.stateTypes[name] ?? .unknown : .unknown
        case .literal(.string), .interpolation, .enumCase: return .named("string")
        case .literal(.int): return .named("int")
        case .literal(.double): return .named("double")
        case .literal(.bool): return .named("bool")
        case .literal(.null): return .null
        case .record: return .named("record")
        case let .list(items):
            guard let first = items.first else { return .list(.unknown) }
            let element = infer(first)
            return .list(items.dropFirst().allSatisfy { infer($0) == element } ? element : .unknown)
        case let .field(base, field, _):
            if let enumeration = enumReference(base, scope) {
                return field == "allCases" ? .list(.named(enumeration)) : .named(enumeration)
            }
            let type = infer(base)
            if let member = recordMemberType(field, of: type) { return member }
            if case let .dictionary(_, value) = type.unwrapped {
                guard ["count", "isEmpty", "first", "last"].contains(field) else { return .unknown }
                if case .optional = type, value == value.unwrapped { return .optional(value) }
                return value
            }
            if type == .named("string") || type.iterated != nil {
                if field == "count" { return .named("int") }
                if field == "isEmpty" { return .named("bool") }
                if field == "first" || field == "last" { return .optional(type.iterated ?? .unknown) }
            }
            return .unknown
        case let .index(base, index):
            let type = infer(base)
            if case let .literal(.string(field)) = index, let member = recordMemberType(field, of: type) { return member }
            return type.element ?? .unknown
        case let .unary(op, value): return op == .not ? .named("bool") : infer(value)
        case let .binary(op, left, right):
            let a = infer(left), b = infer(right)
            switch op {
            case .eq, .ne, .lt, .le, .gt, .ge: return .named("bool")
            case .and: return a == b ? a : .unknown
            case .or: return a == b || a.unwrapped == b ? b : .unknown
            case .coalesce: return a.unwrapped == b ? b : .unknown
            case .add where a == .named("string") || b == .named("string"): return .named("string")
            case .div: return .named("double")
            default: return a == b ? a : .unknown
            }
        case let .call(name, arguments, _):
            if let (enumeration, member, _) = enumConstructor(name, arguments, scope) {
                if member == "from" { return .optional(.named(enumeration)) }
                if file.types[enumeration]?.payloads[member] != nil { return .named(enumeration) }
            }
            let symbol = modules?.symbol(name, module: scope.module) ?? name
            if let types = file.functionTypes[symbol], let type = types.result {
                if types.generics.isEmpty { return type }
                if let function = pureDeclaration(symbol) {
                    let bindings = (try? genericBindings(types, parameters: function.params, arguments: arguments, scope: scope, loc: nil, depth: depth + 1)) ?? [:]
                    return substitute(type, generics: types.generics, bindings: bindings)
                }
            }
            if pureDeclaration(symbol) != nil { return .unknown }
            switch name {
            case "mergeRecord", "$mergeRecord":
                guard let base = arguments.first.map(infer) else { return .named("record") }
                guard case let .record(fields)? = declaration(base) else { return base }
                let keepsFields = arguments.dropFirst().allSatisfy { patch in
                    if case let .record(values) = patch {
                        work.add(values.count)
                        return values.allSatisfy { fields[$0.0] != nil }
                    }
                    return canonical(infer(patch)) == canonical(base)
                }
                return keepsFields ? base : .unknown
            case "jsonDecode":
                if arguments.count == 2, let name = jsonDecodeTypeName(arguments[1], scope: scope) { return .optional(.named(name)) }
                return .unknown
            case "dateParse": return .optional(.named("date"))
            case "dateFormat", "jsonEncode", "regexExtract": return .optional(.named("string"))
            case "regexFindAll": return .list(.named("string"))
            case "parseInt": return .optional(.named("int"))
            case "parseDouble": return .optional(.named("double"))
            case "dateDayRange": return .optional(.list(.named("date")))
            case "indexOf": return .named("int")
            case "oklch": return .optional(.list(.named("double")))
            case "oklchToRGB": return .optional(.list(.named("double")))
            case "luma": return .optional(.named("double"))
            case "log": return .optional(.named("double"))
            case "darker", "lighter", "mix", "mixColors": return .optional(.named("string"))
            case "textRuns": return .optional(.list(.named("record")))
            case "bitAnd", "bitOr", "bitXor", "shiftLeft", "shiftRight", "wrapMul", "hash32":
                return .optional(.named("int"))
            case "percentEncode": return .optional(.named("string"))
            case "placeDisc": return .optional(.list(.named("double")))
            case "capitalize": return .named("string")
            case "symbolAvailable": return .named("bool")
            case "imageSize": return .optional(.list(.named("double")))
            case "splitWhitespace": return .list(.named("string"))
            case "codepoints": return .list(.named("int"))
            case "fromCodepoints": return .optional(.named("string"))
            case "emojiStripSkinTone", "emojiWithSkinTone", "emojiNormalize", "keyLabel":
                return .named("string")
            case "dateParts": return .optional(.named("record"))
            case "uses12HourClock": return .optional(.named("bool"))
            case "shortTime", "datePattern", "formatPercent", "currencyName", "formatUnits", "formatCompactNumber", "formatDatePattern":
                return .optional(.named("string"))
            case "removeAt", "$removeAt":
                return arguments.first.map(infer) ?? .unknown
            case "filter", "sort", "sortBy", "reverse", "slice", "unique":
                let type = arguments.first.map(infer) ?? .unknown
                switch type.unwrapped {
                case .dictionary, .named("record"): return .unknown
                default:
                    if case .record? = declaration(type) { return .unknown }
                    return type
                }
            case "first", "last", "find", "minBy", "maxBy":
                return arguments.first.map { infer($0).iterated ?? .unknown } ?? .unknown
            case "str", "string", "trim", "upper", "lower", "join", "format", "l10n", "tr": return .named("string")
            case "count", "len", "round", "floor", "ceil": return .named("int")
            default: return .unknown
            }
        case let .ternary(_, a, b):
            let first = infer(a)
            return first == infer(b) ? first : .unknown
        default: return .unknown
        }
    }

    private func commonType(_ a: LoomType, _ b: LoomType) -> LoomType? {
        work.add(1)
        if a == b || canonical(a) == canonical(b) { return a }
        switch (a, b) {
        case (.unknown, _): return b
        case (_, .unknown): return a
        case let (.list(a), .list(b)): return commonType(a, b).map(LoomType.list)
        case let (.optional(a), .optional(b)): return commonType(a, b).map(LoomType.optional)
        case let (.dictionary(ak, av), .dictionary(bk, bv)):
            guard let key = commonType(ak, bk), let value = commonType(av, bv) else { return nil }
            return .dictionary(key, value)
        default:
            if compatible(a, with: b) { return b }
            return compatible(b, with: a) ? a : nil
        }
    }

    func inferredLocalType(_ value: ExprAST, mutable: Bool, _ scope: Scope) -> LoomType {
        let type = typeOf(value, scope)
        return mutable && type == .null ? .unknown : type
    }

    func genericBindings(_ types: FunctionTypes, parameters: [String], arguments: [ExprAST], scope: Scope, loc: Location?, depth: Int = 0) throws -> [String: LoomType] {
        var bindings: [String: LoomType] = [:]
        func bind(_ pattern: LoomType, _ actual: LoomType) throws {
            guard actual != .unknown, actual != .null else { return }
            switch (pattern, actual) {
            case let (.named(name), _) where types.generics.contains(name):
                let first = bindings[name] ?? actual
                guard let common = commonType(first, actual) else { throw error("type parameter \(name) is both \(first) and \(actual.description(beside: first))", loc) }
                bindings[name] = common
            case let (.list(a), .list(b)): try bind(a, b)
            case let (.optional(a), _): try bind(a, actual.unwrapped)
            case let (.dictionary(ak, av), .dictionary(bk, bv)):
                try bind(ak, bk)
                try bind(av, bv)
            default: break
            }
        }
        for (parameter, argument) in zip(parameters, arguments) {
            if let pattern = types.parameters[parameter] { try bind(pattern, typeOf(argument, scope, depth: depth)) }
        }
        return bindings
    }

    func substitute(_ type: LoomType, generics: Set<String>, bindings: [String: LoomType]) -> LoomType {
        work.add(1)
        switch type {
        case let .named(name) where generics.contains(name): return work.counted(bindings[name])
        case let .list(member): return .list(substitute(member, generics: generics, bindings: bindings))
        case let .optional(member): return .optional(substitute(member, generics: generics, bindings: bindings))
        case let .dictionary(key, member): return .dictionary(substitute(key, generics: generics, bindings: bindings), substitute(member, generics: generics, bindings: bindings))
        default: return type
        }
    }

    func jsonDecodeTypeName(_ expression: ExprAST, scope: Scope) -> String? {
        let name: String
        switch expression {
        case let .ident(type, _): name = type
        case let .field(.ident(alias, _), type, _): name = alias + "." + type
        default: return nil
        }
        return modules?.typeSymbol(name, module: scope.module) ?? name
    }

    func enumReference(_ expression: ExprAST, _ scope: Scope) -> String? {
        guard !file.types.isEmpty else { return nil }
        if case let .ident(name, _) = expression, scope.lookupReference(name) == nil,
           (scope.module != 0 || slots[name] == nil) {
            let resolved = modules?.typeSymbol(name, module: scope.module) ?? name
            if case .enumeration? = file.types[resolved]?.shape { return resolved }
            if case .enumeration? = file.types[name]?.shape { return name }
        }
        if case let .field(.ident(alias, _), name, _) = expression,
           scope.lookupReference(alias) == nil,
           (scope.module != 0 || slots[alias] == nil) {
            let qualified = alias + "." + name
            let resolved = modules?.typeSymbol(qualified, module: scope.module) ?? qualified
            if case .enumeration? = file.types[resolved]?.shape { return resolved }
            if case .enumeration? = file.types[qualified]?.shape { return qualified }
        }
        return nil
    }

    func enumConstructor(_ name: String, _ args: [ExprAST], _ scope: Scope) -> (String, String, [ExprAST])? {
        if args.count == 2, Builtin.named(name) != nil || EachOp.named(name) != nil, let enumeration = enumReference(args[0], scope) {
            return (enumeration, name, [args[1]])
        }
        guard !file.types.isEmpty, name.utf8.contains(UInt8(ascii: ".")) else { return nil }
        let parts = name.split(separator: ".")
        guard (parts.count == 2 || parts.count == 3), let last = parts.last else { return nil }
        let member = String(last)
        let expr: ExprAST
        if parts.count == 2 {
            expr = .ident(String(parts[0]), Location(line: 0, column: 0))
        } else {
            expr = .field(.ident(String(parts[0]), Location(line: 0, column: 0)), String(parts[1]))
        }
        guard let enumeration = enumReference(expr, scope) else { return nil }
        return (enumeration, member, args)
    }

    func checkMember(_ base: ExprAST, _ field: String, scope: Scope, loc: Location?) throws -> String? {
        if let name = enumReference(base, scope), case let .enumeration(cases)? = file.types[name]?.shape {
            let shown = Self.displayName(name)
            if field == TypeCompletion.marker { throw TypeCompletion(fields: cases.sorted().map { ($0, shown) } + [("allCases", "[\(shown)]")], isEnum: true) }
            guard cases.contains(field) else { throw error("unknown case \(field) on \(shown)", loc) }
            guard file.types[name]?.payloads[field] == nil else { throw error("\(shown).\(field) requires a payload", loc) }
            return field
        }
        let type = typeOf(base, scope)
        if case let .record(fields)? = declaration(type) {
            if field == TypeCompletion.marker {
                throw TypeCompletion(fields: fields.sorted(by: { $0.key < $1.key }).map { ($0.key, $0.value.description) }, isEnum: false)
            }
            guard fields[field] != nil else { throw error("unknown field \(field) on \(type)", loc) }
        }
        return nil
    }
}
