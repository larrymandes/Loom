import Foundation
import LoomCore
import XCTest
@testable import LoomUI

final class LinearGrayPixelTests: XCTestCase {
    func testPremultipliedBGRAUsesLinearLightAndRetainsAlpha() {
        var pixels: [UInt8] = [0, 0, 255, 255, 0, 255, 0, 255, 255, 0, 0, 255, 0, 0, 128, 128, 32, 64, 96, 128]
        XCTAssertTrue(LoomLinearGray.convert(&pixels, width: 5, height: 1, row: 20))
        XCTAssertEqual(pixels, [130, 130, 130, 255, 220, 220, 220, 255, 70, 70, 70, 255, 65, 65, 65, 128, 72, 72, 72, 128])
    }

    func testPaddingAndNeutralOrTransparentPixelsStayUntouched() {
        let color: [UInt8] = [23, 184, 81, 192], gray: [UInt8] = [162, 162, 162, 192]
        let neutral: [UInt8] = [7, 7, 7, 50], transparent: [UInt8] = [11, 12, 13, 0], padding: [UInt8] = [1, 2, 3, 4]
        var pixels = color + neutral + padding + transparent + color
        XCTAssertTrue(LoomLinearGray.convert(&pixels, width: 2, height: 2, row: 12))
        XCTAssertEqual(pixels, gray + neutral + padding + transparent + gray)
    }

    func testIncompleteRowsDoNotPartiallyRewriteTheBuffer() {
        let initial: [UInt8] = [0, 0, 255, 255, 0, 255, 0, 255]
        for (width, height, row) in [(2, 2, 8), (2, 1, 4), (0, 1, 4), (1, 0, 4)] {
            var pixels = initial
            XCTAssertFalse(LoomLinearGray.convert(&pixels, width: width, height: height, row: row))
            XCTAssertEqual(pixels, initial)
        }
    }

    func testLinearLightMatchesAnIndependentReferenceAcrossAlphaLevels() {
        var pixels: [UInt8] = [], expected: [UInt8] = []
        func light(_ v: Double) -> Double { v <= 0.04045 ? v / 12.92 : pow((v + 0.055) / 1.055, 2.4) }
        for a in 1...255 {
            for color in [(a, a / 3, 0), (a / 4, a, a / 2), (0, a / 5, a)] {
                let (r, g, b) = color
                let y = (0.2225 * light(Double(r) / Double(a)) + 0.7169 * light(Double(g) / Double(a))
                         + 0.0606 * light(Double(b) / Double(a)))
                let gray = UInt8(((y <= 0.0031308 ? 12.92 * y : 1.055 * pow(y, 1 / 2.4) - 0.055) * Double(a)).rounded())
                pixels += [UInt8(b), UInt8(g), UInt8(r), UInt8(a)]
                expected += [gray, gray, gray, UInt8(a)]
            }
        }
        let count = pixels.count
        XCTAssertTrue(LoomLinearGray.convert(&pixels, width: count / 4, height: 1, row: count))
        XCTAssertEqual(pixels, expected)
    }

    #if !canImport(CoreGraphics)
    func testPortableImageKeepsItsDimensionsStrideAndOriginalBytes() throws {
        let input: [UInt8] = [0, 0, 128, 128, 1, 2, 3, 4, 0, 255, 0, 255, 5, 6, 7, 8]
        let image = try XCTUnwrap(LoomPixelImage(width: 1, height: 2, bytesPerRow: 8, pixels: input))
        let gray = LoomLinearGray.image(image)
        XCTAssertEqual(gray.width, 1)
        XCTAssertEqual(gray.height, 2)
        XCTAssertEqual(gray.bytesPerRow, 8)
        XCTAssertEqual(gray.pixels, [65, 65, 65, 128, 1, 2, 3, 4, 220, 220, 220, 255, 5, 6, 7, 8])
        XCTAssertEqual(image.pixels, input)
    }
    #endif
}
