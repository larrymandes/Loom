import XCTest
@testable import Loom3D

final class TiltShiftLifecycleTests: XCTestCase {
    private func image(_ w: Int, _ h: Int, salt: Int) -> [UInt8] {
        (0..<(w * h * 4)).map { i in
            let base = i * 37 + i / 4 * 19 + salt * 31
            return UInt8(truncatingIfNeeded: base ^ (i / 97))
        }
    }

    private func make(_ blur: Float, focus: Float = 0.48, band: Float = 0.12, scale: Float = 2) -> TiltShiftFrame {
        TiltShiftFrame(effect: TiltShift3D(focus: focus, band: band, blur: blur), pixelsPerPoint: scale)
    }

    func testReusedPyramidAcrossResizeAndAnimationMatchesFresh() {
        let raster = TiltShiftRaster3D()
        let requests: [(Int, Int, TiltShiftFrame)] = [
            (64, 48, make(7)), (64, 48, make(1.0, focus: 0.19)),
            (64, 48, make(24, focus: 0.71, scale: 4)),
            (63, 47, make(10, focus: 0.11, band: 0.01)),
            (64, 48, make(6, focus: 0.88, band: 0.02)),
            (33, 95, make(16, focus: 0, band: 0.11)),
            (33, 96, make(13, focus: 1, band: 0.18)),
            (129, 129, make(24, scale: 8)),
            (129, 129, make(1, focus: 0.40, band: 0)),
            (4, 4, make(24)), (64, 48, make(7)),
        ]
        for (i, request) in requests.enumerated() {
            let (w, h, frame) = request
            let source = image(w, h, salt: i)
            var actual = source
            var expected = source
            let fresh = TiltShiftRaster3D()
            XCTAssertTrue(raster.apply(frame, width: w, height: h, pixels: &actual, byteLimit: 16 << 20), "request \(i)")
            XCTAssertTrue(fresh.apply(frame, width: w, height: h, pixels: &expected, byteLimit: 16 << 20), "request \(i)")
            XCTAssertEqual(actual, expected, "cached levels made a difference in request \(i)")
            XCTAssertEqual(source, image(w, h, salt: i), "caller array sharing was mutated")
            let actualMipBytes = TiltShift3D.levelSizes(width: w, height: h, count: TiltShift3D.levelCount(sigma: frame.effect.blur * frame.pixelsPerPoint, width: w, height: h)).reduce(0) { $0 + 4 * $1.x * $1.y }
            XCTAssertGreaterThanOrEqual(raster.bytes, actualMipBytes)
            XCTAssertLessThanOrEqual(raster.bytes, fresh.bytes + 4096, "obsolete large levels survived a shape/ramp change")
            for j in stride(from: 3, to: actual.count, by: 4) {
                XCTAssertEqual(actual[j], source[j], "alpha changed")
            }
        }
        raster.release()
        XCTAssertEqual(raster.bytes, 0)
    }

    func testInvalidRequestsAndInsufficientScratchFailAtomically() {
        let w = 64, h = 63, input = image(w, h, salt: 3), frame = make(7)
        let raster = TiltShiftRaster3D()
        var output = input
        XCTAssertTrue(raster.apply(frame, width: w, height: h, pixels: &output, byteLimit: 1 << 20))
        let retained = raster.bytes
        XCTAssertGreaterThan(retained, 0)

        output = input
        XCTAssertFalse(raster.apply(frame, width: w, height: h, pixels: &output, byteLimit: retained))
        XCTAssertEqual(output, input)
        XCTAssertEqual(raster.bytes, 0)
        XCTAssertTrue(raster.apply(frame, width: w, height: h, pixels: &output, byteLimit: 1 << 20))

        var invalid: [(TiltShiftFrame, Int, Int, Int)] = [
            (frame, -1, h, 1 << 20), (frame, Int.max, h, 1 << 20),
            (frame, w, h + 1, 1 << 20), (frame, w, h, -1),
            (make(7, scale: .nan), w, h, 1 << 20),
            (make(7, scale: .infinity), w, h, 1 << 20),
            (make(7, scale: .greatestFiniteMagnitude), w, h, 1 << 20),
            (make(0), w, h, 1 << 20), (make(7, focus: 0.5, band: 0.5), w, h, 1 << 20),
        ]
        var malformed = frame
        malformed.effect.focus = .greatestFiniteMagnitude
        invalid.append((malformed, w, h, 1 << 20))
        malformed = frame
        malformed.effect.band = .infinity
        invalid.append((malformed, w, h, 1 << 20))
        malformed = frame
        malformed.effect.blur = .nan
        invalid.append((malformed, w, h, 1 << 20))
        for (i, request) in invalid.enumerated() {
            output = input
            XCTAssertTrue(raster.apply(frame, width: w, height: h, pixels: &output, byteLimit: 1 << 20))
            output = input
            let (bad, width, height, budget) = request
            XCTAssertFalse(raster.apply(bad, width: width, height: height, pixels: &output, byteLimit: budget), "request \(i)")
            XCTAssertEqual(output, input, "invalid request \(i) partially wrote pixels")
            XCTAssertEqual(raster.bytes, 0, "invalid request \(i) left retired levels")
        }
    }
}
