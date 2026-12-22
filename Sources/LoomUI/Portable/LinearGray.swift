import Foundation
import LoomCore

protocol LoomLinearGraySource {
    func mappingPremultipliedBGRA(_ convert: (inout [UInt8], Int, Int, Int) -> Bool) -> LoomPixelImage
}

enum LoomLinearGray {
    private static let linear: [Float] = (0 ..< 256).map { decode(Float($0) / 255) }

    static func decode(_ v: Float) -> Float { v <= 0.04045 ? v / 12.92 : powf((v + 0.055) / 1.055, 2.4) }
    static func encode(_ v: Float) -> Float { v <= 0.0031308 ? v * 12.92 : 1.055 * powf(v, 1 / 2.4) - 0.055 }

    static func image(_ source: some LoomLinearGraySource) -> LoomPixelImage {
        source.mappingPremultipliedBGRA(convert)
    }

    static func convert(_ bytes: inout [UInt8], width: Int, height: Int, row: Int) -> Bool {
        guard width > 0, height > 0, width <= row / 4, width <= bytes.count / 4,
              height - 1 <= (bytes.count - width * 4) / row else { return false }
        var last: (b: UInt8, g: UInt8, r: UInt8, a: UInt8, gray: UInt8) = (0, 0, 0, 0, 0)
        for y in 0 ..< height {
            for x in 0 ..< width {
                let i = y * row + x * 4
                let b = bytes[i], g = bytes[i + 1], r = bytes[i + 2], a = bytes[i + 3]
                if a == 0 || (r == g && g == b) { continue }
                if (b, g, r, a) != (last.b, last.g, last.r, last.a) { last = (b, g, r, a, gray(r, g, b, a)) }
                bytes[i] = last.gray
                bytes[i + 1] = last.gray
                bytes[i + 2] = last.gray
            }
        }
        return true
    }

    private static func gray(_ r: UInt8, _ g: UInt8, _ b: UInt8, _ a: UInt8) -> UInt8 {
        func light(_ v: UInt8) -> Float { a == 255 ? linear[Int(v)] : decode(min(1, Float(v) / Float(a))) }
        let y = 0.2225 * light(r) + 0.7169 * light(g) + 0.0606 * light(b)
        return UInt8(max(0, min(Float(a), (encode(y) * Float(a)).rounded())))
    }
}

#if !canImport(CoreGraphics)
extension LoomPixelImage: LoomLinearGraySource {
    func mappingPremultipliedBGRA(_ convert: (inout [UInt8], Int, Int, Int) -> Bool) -> LoomPixelImage {
        var bytes = pixels
        guard convert(&bytes, width, height, bytesPerRow) else { return self }
        return LoomPixelImage(width: width, height: height, bytesPerRow: bytesPerRow, pixels: bytes) ?? self
    }
}
#endif
