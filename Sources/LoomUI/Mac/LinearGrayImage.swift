import CoreGraphics
import Foundation
import LoomCore

extension CGImage: LoomLinearGraySource {
    func mappingPremultipliedBGRA(_ convert: (inout [UInt8], Int, Int, Int) -> Bool) -> LoomPixelImage {
        guard let bitmap = LoomBitmap(width: width, height: height, space: LoomRasterSpace.sRGB) else { return self }
        bitmap.context.draw(self, in: CGRect(x: 0, y: 0, width: width, height: height))
        guard let drawn = bitmap.makeImage(), let source = drawn.dataProvider?.data else { return self }
        var bytes = [UInt8](source as Data)
        let row = drawn.bytesPerRow
        guard convert(&bytes, drawn.width, drawn.height, row),
              let provider = CGDataProvider(data: Data(bytes) as CFData) else { return self }
        return CGImage(width: drawn.width, height: drawn.height, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: row, space: LoomRasterSpace.sRGB,
                       bitmapInfo: CGBitmapInfo(rawValue: LoomBitmap.bgra), provider: provider, decode: nil, shouldInterpolate: true, intent: .defaultIntent) ?? self
    }
}
