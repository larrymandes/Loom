import Metal
import XCTest
@testable import Loom3D

final class TiltShiftMetalParityTests: XCTestCase {
    func testPortableMatchesMetalOnRawTextures() throws {
        guard let device = MTLCreateSystemDefaultDevice() else { throw XCTSkip("Metal unavailable: CPU/Metal pixel parity not verified") }
        let queue = try XCTUnwrap(device.makeCommandQueue())
        let samplerDesc = MTLSamplerDescriptor()
        samplerDesc.minFilter = .linear
        samplerDesc.magFilter = .linear
        samplerDesc.sAddressMode = .clampToEdge
        samplerDesc.tAddressMode = .clampToEdge
        let sampler = try XCTUnwrap(device.makeSamplerState(descriptor: samplerDesc))
        _ = try XCTUnwrap(TiltShiftPipelines.shared(device, wait: true), "existing Metal shader must compile")
        let cases: [(Int, Int, Float, Float, Float, Float)] = [
            (4, 4, 0.5, 0, 24, 1), (31, 23, 0.39, 0.11, 6, 1),
            (64, 48, 0.65, 0.18, 12, 2), (97, 129, 0.5, 0.15, 24, 8),
        ]
        for (width, height, focus, band, blur, scale) in cases {
            let shape = TiltShiftFrame(effect: TiltShift3D(focus: focus, band: band, blur: blur), pixelsPerPoint: scale)
            var rgba = [UInt8]()
            for y in 0..<height {
                for x in 0..<width {
                    let a = (x * 19 + y * 31 + 97) % 256
                    rgba += [UInt8((x * 41 + y * 13) % (a + 1)), UInt8((x * 23 + y * 7) % (a + 1)),
                             UInt8((x * 17 + y * 29) % (a + 1)), UInt8(a)]
                }
            }
            var cpu = rgba
            let portable = TiltShiftRaster3D()
            XCTAssertTrue(portable.apply(shape, width: width, height: height, pixels: &cpu, byteLimit: 16 << 20))
            XCTAssertNotEqual(cpu, rgba)
            let descriptor = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: .bgra8Unorm, width: width, height: height, mipmapped: false)
            descriptor.storageMode = .shared
            descriptor.usage = [.renderTarget, .shaderRead]
            let texture = try XCTUnwrap(device.makeTexture(descriptor: descriptor))
            var bgra = rgba
            for i in stride(from: 0, to: bgra.count, by: 4) { bgra.swapAt(i, i + 2) }
            let area = MTLRegionMake2D(0, 0, width, height)
            texture.replace(region: area, mipmapLevel: 0, withBytes: bgra, bytesPerRow: width * 4)
            let command = try XCTUnwrap(queue.makeCommandBuffer())
            let native = TiltShiftPass()
            XCTAssertGreaterThan(native.encode(command, target: texture, frame: shape, device: device, sampler: sampler, wait: true), 0)
            XCTAssertEqual(native.levels.count, TiltShift3D.levelCount(sigma: blur * scale, width: width, height: height))
            command.commit()
            command.waitUntilCompleted()
            XCTAssertEqual(command.status, .completed)
            XCTAssertNil(command.error)
            texture.getBytes(&bgra, bytesPerRow: width * 4, from: area, mipmapLevel: 0)
            for i in stride(from: 0, to: bgra.count, by: 4) { bgra.swapAt(i, i + 2) }
            XCTAssertNotEqual(bgra, rgba)
            var total = 0, worst = 0
            for y in 0..<height {
                let sharp = shape.effect.ramp(atY: (Float(y) + 0.5) / Float(height)) == 0
                for x in 0..<width {
                    let at = (y * width + x) * 4
                    XCTAssertEqual(cpu[at + 3], rgba[at + 3], "CPU altered destination alpha")
                    XCTAssertEqual(bgra[at + 3], rgba[at + 3], "Metal altered destination alpha")
                    for c in 0..<3 {
                        if sharp {
                            XCTAssertEqual(cpu[at + c], rgba[at + c])
                            XCTAssertEqual(bgra[at + c], rgba[at + c])
                        }
                        let error = abs(Int(cpu[at + c]) - Int(bgra[at + c]))
                        total += error
                        worst = max(worst, error)
                    }
                }
            }
            let mean = Double(total) / Double(width * height * 3)
            print("TiltShift CPU/Metal on \(device.name) \(width)×\(height), max \(worst), mean \(mean) byte levels")
            XCTAssertLessThanOrEqual(worst, 4)
            XCTAssertLessThanOrEqual(mean, 1)
        }
    }
}
