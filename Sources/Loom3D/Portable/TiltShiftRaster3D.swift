import Foundation

final class TiltShiftRaster3D {
    private static let maxSide = 16_384
    private static let rowSlots = 6
    private static let bandRows = 32
    private static let pixelsPerWorker = 131_072
    private static let maxWorkers = 6

    private struct Level {
        let size: SIMD2<Int>
        var pixels: [UInt8]
    }

    private var levels: [Level] = []
    var bytes: Int { levels.reduce(0) { $0 + $1.pixels.capacity } }

    func release() { levels = [] }

    private enum Kernel {
        case down, up
        var step: Float { self == .down ? 5.0 / 3.0 : 1 }
        var edge: Float { self == .down ? 6.0 / 32.0 : 0.25 }
        var center: Float { self == .down ? 20.0 / 32.0 : 0.5 }
    }

    private struct Taps {
        var indices = SIMD8<Int32>(repeating: 0)
        var weights = SIMD8<Float>(repeating: 0)
        var count = 0

        mutating func add(_ index: Int, _ weight: Float) {
            guard weight > 0 else { return }
            for i in 0..<count where indices[i] == Int32(index) {
                weights[i] += weight
                return
            }
            indices[count] = Int32(index)
            weights[count] = weight
            count += 1
        }

        func contains(_ index: Int) -> Bool {
            for i in 0..<count where Int(indices[i]) == index { return true }
            return false
        }
    }

    private static func plan(source: Int, destination: Int, kernel: Kernel) -> [Taps] {
        (0..<destination).map { coordinate in
            let uv = (Float(coordinate) + 0.5) / Float(destination)
            var taps = Taps()
            for i in -1...1 {
                let offset = Float(i) * kernel.step / Float(source)
                let at = (uv + offset) * Float(source) - 0.5
                let floor = Int(at.rounded(.down)), part = at - Float(floor)
                let weight = i == 0 ? kernel.center : kernel.edge
                taps.add(max(0, min(source - 1, floor)), weight * (1 - part))
                taps.add(max(0, min(source - 1, floor + 1)), weight * part)
            }
            return taps
        }
    }

    private static func quantize(_ value: Float) -> UInt8 {
        UInt8(max(0, min(255, value)).rounded(.toNearestOrEven))
    }

    #if !os(Linux) && !os(Windows)
    private static func color(_ p: [UInt8], _ index: Int) -> SIMD4<Float> {
        SIMD4(Float(p[index]), Float(p[index + 1]), Float(p[index + 2]), Float(p[index + 3]))
    }
    #else
    private static func color(_ p: Span<UInt8>, _ index: Int) -> SIMD4<Float> {
        SIMD4(Float(p[index]), Float(p[index + 1]), Float(p[index + 2]), Float(p[index + 3]))
    }
    #endif

    private static func noise(x: Int, y: Int) -> Float {
        func fract(_ x: Float) -> Float { x - x.rounded(.down) }
        let dot = (Float(x) + 0.5) * 0.06711056 + (Float(y) + 0.5) * 0.00583715
        return fract(52.9829189 * fract(dot)) - 0.5
    }

    private static func filterRows(_ source: [UInt8], size: SIMD2<Int>,
                                   into target: inout [UInt8], destination: SIMD2<Int>,
                                   across: [Taps], down: [Taps], rows: [Range<Int>], base: Int,
                                   scratch: inout [SIMD4<Float>], kernel: Kernel,
                                   frame: TiltShiftFrame, level: Int, count: Int) {
        let width = destination.x, height = destination.y
        #if !os(Linux) && !os(Windows)
        let input = source
        #else
        let input = source.span
        var rowCache = scratch.mutableSpan
        var output = target.mutableSpan
        #endif
        var stored = [Int](repeating: -1, count: rowSlots)
        for range in rows {
            for y in range {
                let weight: Float
                if kernel == .down {
                    weight = 1
                } else {
                    let sigma = frame.effect.sigma(atY: (Float(y) + 0.5) / Float(height), pixelsPerPoint: frame.pixelsPerPoint)
                    let depth = min(Float(count), TiltShift3D.level(forSigma: sigma))
                    weight = max(0, min(1, depth - Float(level)))
                    if weight == 0 { continue }
                }
                let ys = down[y]
                var slots = SIMD8<Int32>(repeating: 0)
                for i in 0..<ys.count {
                    let sourceY = Int(ys.indices[i])
                    let slot: Int
                    if let known = stored.firstIndex(of: sourceY) {
                        slot = known
                    } else {
                        slot = stored.firstIndex { !ys.contains($0) }!
                        stored[slot] = sourceY
                        let from = sourceY * size.x * 4, to = slot * width
                        for x in 0..<width {
                            let xs = across[x]
                            var sum = SIMD4<Float>.zero
                            for j in 0..<xs.count {
                                let pixel = from + Int(xs.indices[j]) * 4
                                sum += color(input, pixel) * xs.weights[j]
                            }
                            #if !os(Linux) && !os(Windows)
                            scratch[to + x] = sum
                            #else
                            rowCache[to + x] = sum
                            #endif
                        }
                    }
                    slots[i] = Int32(slot)
                }
                for x in 0..<width {
                    var sum = SIMD4<Float>.zero
                    #if !os(Linux) && !os(Windows)
                    for i in 0..<ys.count { sum += scratch[Int(slots[i]) * width + x] * ys.weights[i] }
                    #else
                    for i in 0..<ys.count { sum += rowCache[Int(slots[i]) * width + x] * ys.weights[i] }
                    #endif
                    let at = ((y - base) * width + x) * 4
                    if kernel == .down {
                        #if !os(Linux) && !os(Windows)
                        for c in 0..<4 { target[at + c] = quantize(sum[c]) }
                        #else
                        for c in 0..<4 { output[at + c] = quantize(sum[c]) }
                        #endif
                    } else {
                        let dither: Float = level == 0 ? noise(x: x, y: y) : 0
                        for c in 0..<3 {
                            #if !os(Linux) && !os(Windows)
                            let old = Float(target[at + c])
                            target[at + c] = quantize((sum[c] + dither) * weight + old * (1 - weight))
                            #else
                            let old = Float(output[at + c])
                            output[at + c] = quantize((sum[c] + dither) * weight + old * (1 - weight))
                            #endif
                        }
                    }
                }
            }
        }
    }

    private final class Lane {
        var pixels: [UInt8] = []
        var scratch: [SIMD4<Float>] = []
    }

    private static func workerCount(width: Int, height: Int, limit: Int) -> Int {
        max(1, min(limit, maxWorkers, ProcessInfo.processInfo.activeProcessorCount, width * height / pixelsPerWorker))
    }

    private static func scratchBytes(width: Int, height: Int, workers: Int) -> Int {
        let plans = (width + height) * MemoryLayout<Taps>.stride
        let rows = width * rowSlots * MemoryLayout<SIMD4<Float>>.stride
        let bandBytes = workers > 1 ? width * bandRows * 4 : 0
        return plans + workers * (rows + bandBytes + 4096)
    }

    private static func filter(_ source: [UInt8], size: SIMD2<Int>,
                               into target: inout [UInt8], destination: SIMD2<Int>,
                               kernel: Kernel, frame: TiltShiftFrame, level: Int, count: Int, workers: Int, scratchBudget: Int) -> Bool {
        let width = destination.x, height = destination.y
        let across = plan(source: size.x, destination: width, kernel: kernel)
        let down = plan(source: size.y, destination: height, kernel: kernel)
        let rows = kernel == .down ? [0..<height] : frame.effect.blurredRows(height: height)
        let countWorkers = workerCount(width: width, height: height, limit: workers)
        let plansBytes = (across.capacity + down.capacity) * MemoryLayout<Taps>.stride
        func serial() -> Bool {
            var scratch = [SIMD4<Float>](repeating: .zero, count: width * rowSlots)
            guard plansBytes + scratch.capacity * MemoryLayout<SIMD4<Float>>.stride + 4096 <= scratchBudget else { return false }
            filterRows(source, size: size, into: &target, destination: destination, across: across, down: down,
                       rows: rows, base: 0, scratch: &scratch, kernel: kernel, frame: frame, level: level, count: count)
            return true
        }
        if countWorkers == 1 { return serial() }
        var lanes = (0..<countWorkers).map { _ in Lane() }
        let strideBytes = width * 4
        for lane in lanes {
            lane.pixels = Array(repeating: 0, count: bandRows * strideBytes)
            lane.scratch = Array(repeating: .zero, count: width * rowSlots)
        }
        let laneBytes = lanes.reduce(0) { $0 + $1.pixels.capacity + $1.scratch.capacity * MemoryLayout<SIMD4<Float>>.stride + 4096 }
        guard plansBytes + laneBytes <= scratchBudget else { lanes = []; return serial() }
        let active = lanes
        for run in rows {
            var row = run.lowerBound
            while row < run.upperBound {
                let batch = (0..<countWorkers).compactMap { i -> Range<Int>? in
                    let start = row + i * bandRows
                    return start < run.upperBound ? start..<min(run.upperBound, start + bandRows) : nil
                }
                for (i, band) in batch.enumerated() {
                    let bytes = (band.lowerBound * strideBytes)..<(band.upperBound * strideBytes)
                    if kernel == .up { lanes[i].pixels.replaceSubrange(0..<bytes.count, with: target[bytes]) }
                }
                DispatchQueue.concurrentPerform(iterations: batch.count) { i in
                    let lane = active[i], band = batch[i]
                    filterRows(source, size: size, into: &lane.pixels, destination: destination, across: across, down: down,
                               rows: [band], base: band.lowerBound, scratch: &lane.scratch, kernel: kernel,
                               frame: frame, level: level, count: count)
                }
                for (i, band) in batch.enumerated() {
                    let bytes = (band.lowerBound * strideBytes)..<(band.upperBound * strideBytes)
                    target.replaceSubrange(bytes, with: lanes[i].pixels.prefix(bytes.count))
                }
                row = batch.last!.upperBound
            }
        }
        return true
    }

    @discardableResult
    func apply(_ frame: TiltShiftFrame, width: Int, height: Int, pixels: inout [UInt8], byteLimit: Int) -> Bool {
        guard (1...Self.maxSide).contains(width), (1...Self.maxSide).contains(height), pixels.count == width * height * 4,
              frame.pixelsPerPoint.isFinite, frame.pixelsPerPoint > 0, byteLimit > 0,
              (0...TiltShift3D.maxBlur).contains(frame.effect.blur), frame.effect.blur > 0,
              (0...1).contains(frame.effect.focus), (0...0.5).contains(frame.effect.band),
              frame.effect.focus - frame.effect.band > 0 || frame.effect.focus + frame.effect.band < 1 else { release(); return false }
        let sigma = frame.effect.blur * frame.pixelsPerPoint
        guard sigma.isFinite else { release(); return false }
        let count = TiltShift3D.levelCount(sigma: sigma, width: width, height: height)
        guard count > 0 else { release(); return false }
        let sizes = TiltShift3D.levelSizes(width: width, height: height, count: count)
        let storage = sizes.reduce(0) { $0 + $1.x * $1.y * 4 }
        guard storage <= byteLimit, Self.scratchBytes(width: width, height: height, workers: 1) <= byteLimit - storage else { release(); return false }
        let common = zip(levels, sizes).prefix { $0.0.size == $0.1 }.count
        if common < levels.count { levels.removeLast(levels.count - common) }
        for size in sizes.dropFirst(common) {
            levels.append(Level(size: size, pixels: [UInt8](repeating: 0, count: size.x * size.y * 4)))
        }
        let retained = bytes
        guard retained <= byteLimit else { release(); return false }
        let scratchBudget = byteLimit - retained
        var workers = Self.workerCount(width: width, height: height, limit: Self.maxWorkers)
        while workers > 1, Self.scratchBytes(width: width, height: height, workers: workers) > scratchBudget { workers -= 1 }
        guard Self.scratchBytes(width: width, height: height, workers: workers) <= scratchBudget else { release(); return false }
        let full = SIMD2(width, height)
        for k in sizes.indices {
            let source = k == 0 ? pixels : levels[k - 1].pixels
            let size = k == 0 ? full : sizes[k - 1]
            guard Self.filter(source, size: size, into: &levels[k].pixels, destination: sizes[k], kernel: .down,
                              frame: frame, level: k, count: count, workers: workers, scratchBudget: scratchBudget) else { release(); return false }
        }
        for k in sizes.indices.reversed() {
            let source = levels[k].pixels
            if k == 0 {
                guard Self.filter(source, size: sizes[k], into: &pixels, destination: full, kernel: .up,
                                  frame: frame, level: k, count: count, workers: workers, scratchBudget: scratchBudget) else { release(); return false }
            } else {
                guard Self.filter(source, size: sizes[k], into: &levels[k - 1].pixels, destination: sizes[k - 1], kernel: .up,
                                  frame: frame, level: k, count: count, workers: workers, scratchBudget: scratchBudget) else { release(); return false }
            }
        }
        return true
    }
}
