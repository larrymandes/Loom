import XCTest
@testable import Loom3D

private enum TiltMetalReference {
    private struct Image {
        let width: Int
        let height: Int
        var pixels: [UInt8]

        func linearSample(_ u: Double, _ v: Double, _ channel: Int) -> Double {
            let x = u * Double(width) - 0.5
            let y = v * Double(height) - 0.5
            let ix = Int(x.rounded(.down)), iy = Int(y.rounded(.down))
            let fx = x - Double(ix), fy = y - Double(iy)
            func texel(_ a: Int, _ b: Int) -> Double {
                let a = min(max(a, 0), width - 1), b = min(max(b, 0), height - 1)
                return Double(pixels[(b * width + a) * 4 + channel])
            }
            return texel(ix, iy) * (1 - fx) * (1 - fy)
                 + texel(ix + 1, iy) * fx * (1 - fy)
                 + texel(ix, iy + 1) * (1 - fx) * fy
                 + texel(ix + 1, iy + 1) * fx * fy
        }

        func convolution(x: Int, y: Int, outputWidth: Int, outputHeight: Int,
                         channel: Int, weights: [Double], step: Double) -> Double {
            let u = (Double(x) + 0.5) / Double(outputWidth)
            let v = (Double(y) + 0.5) / Double(outputHeight)
            var value = 0.0
            for j in 0..<3 {
                for i in 0..<3 {
                    value += linearSample(u + Double(i - 1) * step / Double(width),
                                          v + Double(j - 1) * step / Double(height), channel)
                             * weights[i] * weights[j]
                }
            }
            return value
        }
    }

    private static let sigmaLevels = [0.0, 2.0, 4.47, 9.17, 18.44, 36.93, 73.9]

    private static func byte(_ value: Double) -> UInt8 {
        UInt8(min(255, max(0, value.rounded(.toNearestOrEven))))
    }

    private static func level(y: Double, focus: Double, band: Double, maxSigma: Double,
                              count: Int) -> Double {
        let distance: Double
        if y < focus {
            distance = (focus - band - y) / max(focus - band, 0.0001)
        } else {
            distance = (y - focus - band) / max(1 - focus - band, 0.0001)
        }
        let x = min(1, max(0, distance))
        let sigma = maxSigma * x * x * (3 - 2 * x)
        var result = 0.0
        for k in 0..<6 where sigma > sigmaLevels[k] {
            let lo = sigmaLevels[k] * sigmaLevels[k]
            let hi = sigmaLevels[k + 1] * sigmaLevels[k + 1]
            result = Double(k) + min(1, (sigma * sigma - lo) / (hi - lo))
        }
        return min(Double(count), result)
    }

    private static func dither(x: Int, y: Int) -> Double {
        func fract(_ x: Float) -> Float { x - x.rounded(.down) }
        let a = (Float(x) + 0.5) * 0.06711056 + (Float(y) + 0.5) * 0.00583715
        return Double(fract(52.9829189 * fract(a)) - 0.5)
    }

    static func render(_ original: [UInt8], width: Int, height: Int,
                       focus: Double, band: Double, blur: Double, scale: Double) -> [UInt8] {
        let maxSigma = blur * scale
        guard maxSigma > 0 else { return original }
        var pyramid = [Image(width: width, height: height, pixels: original)]
        while pyramid.count <= 6, let source = pyramid.last,
              source.width >= 4, source.height >= 4 {
            let w = (source.width + 1) / 2, h = (source.height + 1) / 2
            var destination = Image(width: w, height: h, pixels: [UInt8](repeating: 0, count: w * h * 4))
            for row in 0..<h {
                for col in 0..<w {
                    for channel in 0..<4 {
                        destination.pixels[(row * w + col) * 4 + channel] = byte(source.convolution(
                            x: col, y: row, outputWidth: w, outputHeight: h, channel: channel,
                            weights: [6.0 / 32.0, 20.0 / 32.0, 6.0 / 32.0], step: 5.0 / 3.0))
                    }
                }
            }
            pyramid.append(destination)
            if sigmaLevels[pyramid.count - 1] >= maxSigma { break }
        }
        let count = pyramid.count - 1
        guard count > 0 else { return original }
        for k in stride(from: count - 1, through: 0, by: -1) {
            let coarse = pyramid[k + 1]
            var destination = pyramid[k]
            for row in 0..<destination.height {
                let weight = min(1, max(0, level(y: (Double(row) + 0.5) / Double(destination.height),
                    focus: focus, band: band, maxSigma: maxSigma, count: count) - Double(k)))
                guard weight > 0 else { continue }
                for col in 0..<destination.width {
                    let noise = k == 0 ? dither(x: col, y: row) : 0
                    let offset = (row * destination.width + col) * 4
                    for channel in 0..<3 {
                        let source = coarse.convolution(x: col, y: row, outputWidth: destination.width,
                            outputHeight: destination.height, channel: channel,
                            weights: [0.25, 0.5, 0.25], step: 1) + noise
                        destination.pixels[offset + channel] = byte(source * weight + Double(destination.pixels[offset + channel]) * (1 - weight))
                    }
                }
            }
            pyramid[k] = destination
        }
        return pyramid[0].pixels
    }
}

final class TiltShiftRasterTests: XCTestCase {
    private func patterned(_ width: Int, _ height: Int) -> [UInt8] {
        var pixels: [UInt8] = []
        for y in 0..<height {
            for x in 0..<width {
                pixels += [UInt8((x * 53 + y * 31 + 19) % 256),
                           UInt8(((x + y) % 2 == 0) ? 7 : 249),
                           UInt8((x * x + y * 17 + 231) % 256),
                           [UInt8(0), 1, 37, 127, 254, 255][(x * 3 + y) % 6]]
            }
        }
        return pixels
    }

    private func frame(_ focus: Float, _ band: Float, _ blur: Float, _ scale: Float = 1) -> TiltShiftFrame {
        TiltShiftFrame(effect: TiltShift3D(focus: focus, band: band, blur: blur), pixelsPerPoint: scale)
    }

    private func compare(_ input: [UInt8], width: Int, height: Int, frame: TiltShiftFrame,
                         file: StaticString = #filePath, line: UInt = #line) {
        let expected = TiltMetalReference.render(input, width: width, height: height,
            focus: Double(frame.effect.focus), band: Double(frame.effect.band),
            blur: Double(frame.effect.blur), scale: Double(frame.pixelsPerPoint))
        let raster = TiltShiftRaster3D()
        var output = input
        XCTAssertTrue(raster.apply(frame, width: width, height: height, pixels: &output, byteLimit: 16 * 1024 * 1024), file: file, line: line)
        XCTAssertEqual(output.count, input.count, file: file, line: line)
        guard output.count == input.count else { return }
        XCTAssertNotEqual(output, input, "a nonzero effect must render", file: file, line: line)
        let sharpRows = (0..<height).filter {
            let y = (Double($0) + 0.5) / Double(height)
            return abs(y - Double(frame.effect.focus)) <= Double(frame.effect.band)
        }
        for y in sharpRows {
            let pixels = (y * width * 4)..<((y + 1) * width * 4)
            XCTAssertEqual(output[pixels], input[pixels], "focus band changed at row \(y)", file: file, line: line)
        }
        var worst = 0
        var mismatched = 0
        for i in output.indices {
            if i % 4 == 3 {
                if output[i] != input[i] { mismatched += 1 }
            } else {
                worst = max(worst, abs(Int(output[i]) - Int(expected[i])))
            }
        }
        XCTAssertEqual(mismatched, 0, "destination alpha must be byte-exact", file: file, line: line)
        XCTAssertLessThanOrEqual(worst, 1, "RGB exceeds one render-target LSB from the direct shader model", file: file, line: line)
    }

    func testDirectShaderOracleOddEvenOneAndMultipleLevels() {
        for (w, h, settings) in [(16, 12, frame(0.5, 0.12, 1.1)),
                                  (5, 7, frame(0.37, 0.09, 8.5, 1.75)),
                                  (23, 12, frame(0.24, 0.11, 6, 2)),
                                  (11, 15, frame(0.77, 0, 24)),
                                  (9, 5, frame(1, 0, 3)),
                                  (129, 129, frame(0.63, 0.13, 24, 4))] {
            compare(patterned(w, h), width: w, height: h, frame: settings)
        }
    }

    func testClampToEdgeAndAsymmetricFocus() {
        let w = 17, h = 15
        var pixels = [UInt8](repeating: 0, count: w * h * 4)
        for i in stride(from: 3, to: pixels.count, by: 4) { pixels[i] = UInt8((i + 67) % 256) }
        pixels[0...3] = [255, 17, 71, 0]
        let right = (w - 1) * 4
        pixels[right...right + 3] = [18, 242, 7, 255]
        let bottom = ((h - 1) * w) * 4
        pixels[bottom...bottom + 3] = [114, 39, 239, 30]
        compare(pixels, width: w, height: h, frame: frame(0, 0.03, 7, 2))
        compare(pixels, width: w, height: h, frame: frame(1, 0.03, 7, 2))
    }

    func testFourByFourCornerImpulseHasExactUNORMGolden() {
        var pixels = [UInt8](repeating: 0, count: 4 * 4 * 4)
        pixels[0] = 255
        pixels[3] = 255
        let input = pixels
        let raster = TiltShiftRaster3D()
        XCTAssertTrue(raster.apply(frame(0.5, 0, 24), width: 4, height: 4, pixels: &pixels, byteLimit: 1 << 20))
        let red: [UInt8] = [44, 34, 21, 13, 34, 27, 17, 10, 22, 17, 11, 6, 13, 10, 7, 3]
        for (i, expected) in red.enumerated() {
            XCTAssertEqual(pixels[i * 4], expected, "red at texel \(i)")
            XCTAssertEqual(pixels[i * 4 + 1], 0)
            XCTAssertEqual(pixels[i * 4 + 2], 0)
            XCTAssertEqual(pixels[i * 4 + 3], input[i * 4 + 3])
        }
    }

    func testConstantColorAndVaryingAlphaStayExactlyUnchanged() {
        let w = 19, h = 17
        let pixels = (0..<(w * h)).flatMap { i -> [UInt8] in [236, 61, 7, UInt8(i % 256)] }
        let raster = TiltShiftRaster3D()
        var output = pixels
        XCTAssertTrue(raster.apply(frame(0.42, 0.03, 12, 2), width: w, height: h, pixels: &output, byteLimit: 1 << 20))
        XCTAssertEqual(output, pixels, "normalized kernels and ±half-byte dither preserve a constant UNORM color; alpha never blends")
    }

    func testInvalidMutatedFrameReleasesAndLeavesInputUntouched() {
        let raster = TiltShiftRaster3D(), w = 17, h = 15, input = patterned(w, h)
        let enabled = frame(0.5, 0.1, 6)
        let invalid: [(inout TiltShiftFrame) -> Void] = [
            { $0.effect.focus = .greatestFiniteMagnitude },
            { $0.effect.focus = .nan },
            { $0.effect.focus = -0.01 },
            { $0.effect.band = 0.51 },
            { $0.effect.band = -.infinity },
            { $0.effect.blur = 25 },
            { $0.effect.blur = .nan },
            { $0.pixelsPerPoint = .greatestFiniteMagnitude },
            { $0.pixelsPerPoint = .infinity }
        ]
        for mutate in invalid {
            var pixels = input
            XCTAssertTrue(raster.apply(enabled, width: w, height: h, pixels: &pixels, byteLimit: 1 << 20))
            XCTAssertGreaterThan(raster.bytes, 0)
            pixels = input
            var change = enabled
            mutate(&change)
            XCTAssertFalse(raster.apply(change, width: w, height: h, pixels: &pixels, byteLimit: 1 << 20))
            XCTAssertEqual(pixels, input)
            XCTAssertEqual(raster.bytes, 0)
        }
        var pixels = input
        XCTAssertFalse(raster.apply(enabled, width: Int.max, height: h, pixels: &pixels, byteLimit: 1 << 20))
        XCTAssertEqual(pixels, input)
        XCTAssertFalse(raster.apply(enabled, width: w + 1, height: h, pixels: &pixels, byteLimit: 1 << 20))
        XCTAssertEqual(pixels, input)
        XCTAssertEqual(raster.bytes, 0)
    }

    func testPersistentPyramidChangingLevelCountNeverUsesStalePixels() {
        let raster = TiltShiftRaster3D(), w = 65, h = 49, input = patterned(w, h)
        let light = frame(0.52, 0.12, 1.5), medium = frame(0.52, 0.12, 8), heavy = frame(0.52, 0.12, 24, 2)
        func draw(_ frame: TiltShiftFrame, pixels input: [UInt8]) -> [UInt8] {
            var output = input
            XCTAssertTrue(raster.apply(frame, width: w, height: h, pixels: &output, byteLimit: 1 << 20))
            return output
        }
        let a = draw(light, pixels: input), smallBytes = raster.bytes
        let b = draw(medium, pixels: input), mediumBytes = raster.bytes
        let c = draw(heavy, pixels: input), largeBytes = raster.bytes
        XCTAssertGreaterThan(smallBytes, 0)
        XCTAssertGreaterThan(mediumBytes, smallBytes)
        XCTAssertGreaterThan(largeBytes, mediumBytes)
        XCTAssertNotEqual(a, b)
        XCTAssertNotEqual(b, c)
        XCTAssertEqual(draw(light, pixels: input), a)
        XCTAssertLessThanOrEqual(abs(raster.bytes - smallBytes), 4096)
        XCTAssertEqual(draw(heavy, pixels: input), c)
        XCTAssertLessThanOrEqual(abs(raster.bytes - largeBytes), 4096)
        XCTAssertEqual(draw(medium, pixels: input), b)
        XCTAssertLessThanOrEqual(abs(raster.bytes - mediumBytes), 4096)
        let other = input.map { $0 ^ 0xA5 }
        let expected = TiltMetalReference.render(other, width: w, height: h,
            focus: Double(medium.effect.focus), band: Double(medium.effect.band),
            blur: Double(medium.effect.blur), scale: Double(medium.pixelsPerPoint))
        let output = draw(medium, pixels: other)
        for i in stride(from: 3, to: output.count, by: 4) { XCTAssertEqual(output[i], other[i]) }
        XCTAssertLessThanOrEqual(zip(output, expected).map { abs(Int($0) - Int($1)) }.max() ?? 0, 1)
        XCTAssertEqual(draw(medium, pixels: input), b)
        var denied = input
        XCTAssertFalse(raster.apply(medium, width: w, height: h, pixels: &denied, byteLimit: mediumBytes), "retained pixels alone don't cover temporary row/tap scratch")
        XCTAssertEqual(denied, input)
        XCTAssertEqual(raster.bytes, 0)
        XCTAssertEqual(draw(heavy, pixels: input), c)
        XCTAssertLessThanOrEqual(abs(raster.bytes - largeBytes), 4096)
        raster.release()
        XCTAssertEqual(raster.bytes, 0)
    }

    func testNoEffectTinyTargetsAndBudgetDoNotModifyInput() {
        let raster = TiltShiftRaster3D(), w = 31, h = 21, input = patterned(w, h)
        var output = input
        let enabled = frame(0.5, 0.2, 12)
        XCTAssertTrue(raster.apply(enabled, width: w, height: h, pixels: &output, byteLimit: 1 << 20))
        let expectedMipBytes = (16 * 11 + 8 * 6 + 4 * 3) * 4
        XCTAssertGreaterThanOrEqual(raster.bytes, expectedMipBytes, "ceil-halving retains the three actual levels")
        XCTAssertLessThan(raster.bytes, 2 * expectedMipBytes, "retained pixels are bounded by the mip pyramid")
        output = input
        XCTAssertFalse(raster.apply(frame(0.5, 0.2, 0), width: w, height: h, pixels: &output, byteLimit: 1 << 20))
        XCTAssertEqual(output, input)
        XCTAssertEqual(raster.bytes, 0, "disabled effect must release retained mips")
        XCTAssertFalse(raster.apply(frame(0.5, 0.5, 12), width: w, height: h, pixels: &output, byteLimit: 1 << 20))
        XCTAssertEqual(output, input, "a band covering the entire image is off")
        XCTAssertEqual(raster.bytes, 0)
        XCTAssertFalse(raster.apply(frame(0.5, 0.2, 12, 0), width: w, height: h, pixels: &output, byteLimit: 1 << 20))
        XCTAssertEqual(output, input)
        XCTAssertEqual(raster.bytes, 0)
        output = patterned(3, 21)
        let tiny = output
        XCTAssertFalse(raster.apply(enabled, width: 3, height: 21, pixels: &output, byteLimit: 1 << 20))
        XCTAssertEqual(output, tiny)
        XCTAssertEqual(raster.bytes, 0)
        output = input
        XCTAssertTrue(raster.apply(enabled, width: w, height: h, pixels: &output, byteLimit: 1 << 20))
        output = input
        XCTAssertFalse(raster.apply(enabled, width: w, height: h, pixels: &output, byteLimit: 0))
        XCTAssertEqual(output, input, "allocation denied must be atomic, not partial blur")
        XCTAssertEqual(raster.bytes, 0)
        _ = raster.apply(enabled, width: w, height: h, pixels: &output, byteLimit: 1 << 20)
        XCTAssertGreaterThan(raster.bytes, 0)
        raster.release()
        XCTAssertEqual(raster.bytes, 0)
    }
}
