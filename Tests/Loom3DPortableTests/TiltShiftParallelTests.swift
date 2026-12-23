import Foundation
import XCTest
@testable import Loom3D

final class TiltShiftParallelTests: XCTestCase {
    func testParallelMatchesConstrainedSerialWithPartialBandsAndOddExtents() throws {
        guard ProcessInfo.processInfo.activeProcessorCount >= 2 else { throw XCTSkip("need two active CPU workers") }
        let cases: [(Int, Int, Float, Float, Float, Float, Int)] = [
            (512, 512, 0.48, 0.13, 6, 2, 540 * 1024),
            (513, 513, 0.21, 0.08, 6, 2, 540 * 1024),
            (1024, 768, 0.81, 0.07, 6, 2, 1536 * 1024),
            (257, 1025, 0.45, 0, 24, 8, 540 * 1024),
        ]
        for (w, h, focus, band, blur, scale, budget) in cases {
            let shape = TiltShiftFrame(effect: TiltShift3D(focus: focus, band: band, blur: blur), pixelsPerPoint: scale)
            var source = [UInt8](repeating: 0, count: w * h * 4)
            for i in source.indices {
                let a = i * 19 + i / 4 * 31 + i / (w * 4) * 47
                source[i] = UInt8(truncatingIfNeeded: a ^ (i / 133))
            }
            var parallel = source, serial = source
            let a = TiltShiftRaster3D(), b = TiltShiftRaster3D()
            XCTAssertTrue(a.apply(shape, width: w, height: h, pixels: &parallel, byteLimit: 16 << 20), "ample parallel budget, \(w)x\(h)")
            XCTAssertTrue(b.apply(shape, width: w, height: h, pixels: &serial, byteLimit: budget), "constrained serial budget, \(w)x\(h)")
            XCTAssertNotEqual(parallel, source)
            XCTAssertEqual(parallel, serial, "tiny tail or partially skipped band changed in parallel \(w)x\(h)")
            XCTAssertLessThanOrEqual(abs(a.bytes - b.bytes), 4096, "lane scratch should not be retained across frames")
            for i in stride(from: 3, to: parallel.count, by: 4) {
                XCTAssertEqual(parallel[i], source[i], "parallel path altered destination alpha")
            }
            print("Complete image comparison \(w)x\(h), \(parallel.count) bytes, constrained budget \(budget), retained mip bytes \(a.bytes), levels \(TiltShift3D.levelCount(sigma: blur * scale, width: w, height: h))")
        }
    }
}
