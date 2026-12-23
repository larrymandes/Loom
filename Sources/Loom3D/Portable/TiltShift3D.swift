import Foundation
import LoomCore
import LoomSIMD

struct TiltShift3D: Equatable {
    var focus: Float
    var band: Float
    var blur: Float

    static let maxBlur: Float = 24
    static let maxLevels = 6
    static let levelSigma: [Float] = [0, 2.0, 4.47, 9.17, 18.44, 36.93, 73.9]

    init(focus: Float, band: Float, blur: Float) {
        self.focus = focus.clamped(0...1)
        self.band = band.clamped(0...0.5)
        self.blur = blur.clamped(0...Self.maxBlur)
    }

    init?(_ value: Value?) {
        guard let list = value?.asList, list.count == 3 else { return nil }
        self.init(focus: Scene3DModel.float(list[0], 0.5), band: Scene3DModel.float(list[1], 0.1), blur: Scene3DModel.float(list[2], 0))
        guard blur > 0, focus - band > 0 || focus + band < 1 else { return nil }
    }

    func ramp(atY y: Float) -> Float {
        let offset = y - focus
        let distance = offset < 0 ? (-offset - band) / max(focus - band, 1e-4) : (offset - band) / max(1 - focus - band, 1e-4)
        let t = distance.clamped(0...1)
        return t * t * (3 - 2 * t)
    }

    func sigma(atY y: Float, pixelsPerPoint: Float) -> Float {
        blur * pixelsPerPoint * ramp(atY: y)
    }

    static func level(forSigma sigma: Float) -> Float {
        var level: Float = 0
        for k in 0 ..< maxLevels where sigma > levelSigma[k] {
            let lo = levelSigma[k], hi = levelSigma[k + 1]
            level = Float(k) + ((sigma * sigma - lo * lo) / (hi * hi - lo * lo)).clamped(0...1)
        }
        return level
    }

    static func levelCount(sigma: Float, width: Int, height: Int) -> Int {
        guard sigma > 0, width >= 4, height >= 4 else { return 0 }
        var count = 0
        var w = width, h = height
        while count < maxLevels, w >= 4, h >= 4 {
            w = (w + 1) / 2
            h = (h + 1) / 2
            count += 1
            if levelSigma[count] >= sigma { break }
        }
        return count
    }

    static func levelSizes(width: Int, height: Int, count: Int) -> [SIMD2<Int>] {
        var w = width, h = height
        return (0..<max(0, min(count, maxLevels))).map { _ in
            w = (w + 1) / 2
            h = (h + 1) / 2
            return SIMD2(w, h)
        }
    }

    func blurredRows(height: Int) -> [Range<Int>] {
        guard height > 0 else { return [] }
        let top = min(height, max(0, Int((Float(height) * (focus - band)).rounded(.up)) + 1))
        let bottom = min(height, max(0, Int((Float(height) * (focus + band)).rounded(.down)) - 1))
        if top >= bottom { return [0 ..< height] }
        return [0 ..< top, bottom ..< height].filter { !$0.isEmpty }
    }
}

struct TiltShiftFrame {
    var effect: TiltShift3D
    var pixelsPerPoint: Float
}
