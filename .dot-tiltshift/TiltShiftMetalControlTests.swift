import Foundation
import Metal
import XCTest
@testable import Loom3D

final class TiltShiftMetalControlTests: XCTestCase {
    private let width = 4, height = 4
    private var region: MTLRegion { MTLRegionMake2D(0, 0, width, height) }
    private var origin: MTLOrigin { MTLOrigin(x: 0, y: 0, z: 0) }

    private func texture(_ device: MTLDevice, _ w: Int, _ h: Int, _ storage: MTLStorageMode) throws -> MTLTexture {
        let d = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: .bgra8Unorm, width: w, height: h, mipmapped: false)
        d.storageMode = storage
        d.usage = [.renderTarget, .shaderRead]
        return try XCTUnwrap(device.makeTexture(descriptor: d))
    }

    private func finish(_ command: MTLCommandBuffer, _ name: String) {
        command.commit()
        command.waitUntilCompleted()
        print("METAL_CONTROL command \(name) status=\(command.status.rawValue) error=\(String(describing: command.error))")
        XCTAssertEqual(command.status, .completed, name)
        XCTAssertNil(command.error, name)
    }

    private func direct(_ texture: MTLTexture) -> [UInt8] {
        var bytes = [UInt8](repeating: 0, count: texture.width * texture.height * 4)
        texture.getBytes(&bytes, bytesPerRow: texture.width * 4,
                         from: MTLRegionMake2D(0, 0, texture.width, texture.height), mipmapLevel: 0)
        return bytes
    }

    private func blitRead(_ texture: MTLTexture, device: MTLDevice, queue: MTLCommandQueue, name: String) throws -> [UInt8] {
        let stride = ((texture.width * 4 + 255) / 256) * 256
        let byteCount = stride * texture.height
        let sentinel = [UInt8](repeating: 0xA5, count: byteCount)
        let buffer = try XCTUnwrap(device.makeBuffer(bytes: sentinel, length: byteCount, options: .storageModeShared))
        let command = try XCTUnwrap(queue.makeCommandBuffer())
        let blit = try XCTUnwrap(command.makeBlitCommandEncoder())
        blit.copy(from: texture, sourceSlice: 0, sourceLevel: 0, sourceOrigin: origin,
                  sourceSize: MTLSize(width: texture.width, height: texture.height, depth: 1),
                  to: buffer, destinationOffset: 0, destinationBytesPerRow: stride, destinationBytesPerImage: byteCount)
        blit.endEncoding()
        finish(command, name)
        let bytes = Data(bytes: buffer.contents(), count: byteCount)
        return (0..<texture.height).flatMap { row in
            Array(bytes[row * stride ..< row * stride + texture.width * 4])
        }
    }

    private func inputTexture(_ bytes: [UInt8], storage: MTLStorageMode, device: MTLDevice, queue: MTLCommandQueue) throws -> MTLTexture {
        let staging = try texture(device, width, height, .shared)
        staging.replace(region: region, mipmapLevel: 0, withBytes: bytes, bytesPerRow: width * 4)
        if storage == .shared { return staging }
        let target = try texture(device, width, height, .private)
        let command = try XCTUnwrap(queue.makeCommandBuffer())
        let blit = try XCTUnwrap(command.makeBlitCommandEncoder())
        blit.copy(from: staging, sourceSlice: 0, sourceLevel: 0, sourceOrigin: origin,
                  sourceSize: MTLSize(width: width, height: height, depth: 1),
                  to: target, destinationSlice: 0, destinationLevel: 0, destinationOrigin: origin)
        blit.endEncoding()
        finish(command, "upload-private")
        return target
    }

    private func report(_ label: String, _ actual: [UInt8], _ expected: [UInt8], tolerance: Int = 0) {
        XCTAssertEqual(actual.count, expected.count, label)
        let errors = zip(actual, expected).map { abs(Int($0.0) - Int($0.1)) }
        let maximum = errors.max() ?? 0
        print("METAL_CONTROL \(label) max=\(maximum) actual=\(actual) expected=\(expected)")
        XCTAssertLessThanOrEqual(maximum, tolerance, label)
    }

    private func reportReads(_ label: String, target: MTLTexture, expected: [UInt8], device: MTLDevice,
                             queue: MTLCommandQueue, tolerance: Int = 0) throws {
        if target.storageMode == .shared {
            report(label + "-direct", direct(target), expected, tolerance: tolerance)
        }
        let viaBlit = try blitRead(target, device: device, queue: queue, name: label + "-readback")
        report(label + "-blit", viaBlit, expected, tolerance: tolerance)
    }

    func testClearAndVertexFragmentWrites() throws {
        let device = try XCTUnwrap(MTLCreateSystemDefaultDevice(), "Need an actual Metal device; not a pass if unavailable")
        let queue = try XCTUnwrap(device.makeCommandQueue())
        print("METAL_CONTROL device=\(device.name)")
        let library = try device.makeLibrary(source: TiltShiftPipelines.source + """

        fragment float4 loom3dDiagnosticRed() { return float4(1, 0, 0, 1); }
        """, options: nil)
        let descriptor = MTLRenderPipelineDescriptor()
        descriptor.vertexFunction = try XCTUnwrap(library.makeFunction(name: "loom3dTiltShiftVertex"))
        descriptor.fragmentFunction = try XCTUnwrap(library.makeFunction(name: "loom3dDiagnosticRed"))
        descriptor.colorAttachments[0].pixelFormat = .bgra8Unorm
        let pipeline = try device.makeRenderPipelineState(descriptor: descriptor)
        let initial = (0..<width * height).flatMap { _ -> [UInt8] in [17, 33, 65, 127] }
        let green = (0..<width * height).flatMap { _ -> [UInt8] in [0, 255, 0, 255] }
        let red = (0..<width * height).flatMap { _ -> [UInt8] in [0, 0, 255, 255] }
        for storage in [MTLStorageMode.shared, .private] {
            let label = storage == .shared ? "shared" : "private"
            let target = try inputTexture(initial, storage: storage, device: device, queue: queue)
            try reportReads(label + "-upload", target: target, expected: initial, device: device, queue: queue)
            let clear = MTLRenderPassDescriptor()
            clear.colorAttachments[0].texture = target
            clear.colorAttachments[0].clearColor = MTLClearColor(red: 0, green: 1, blue: 0, alpha: 1)
            clear.colorAttachments[0].loadAction = .clear
            clear.colorAttachments[0].storeAction = .store
            let clearCommand = try XCTUnwrap(queue.makeCommandBuffer())
            let clearEncoder = try XCTUnwrap(clearCommand.makeRenderCommandEncoder(descriptor: clear))
            clearEncoder.endEncoding()
            finish(clearCommand, label + "-clear")
            try reportReads(label + "-clear", target: target, expected: green, device: device, queue: queue)

            let draw = MTLRenderPassDescriptor()
            draw.colorAttachments[0].texture = target
            draw.colorAttachments[0].loadAction = .load
            draw.colorAttachments[0].storeAction = .store
            let drawCommand = try XCTUnwrap(queue.makeCommandBuffer())
            let drawEncoder = try XCTUnwrap(drawCommand.makeRenderCommandEncoder(descriptor: draw))
            drawEncoder.setRenderPipelineState(pipeline)
            drawEncoder.drawPrimitives(type: .triangle, vertexStart: 0, vertexCount: 3)
            drawEncoder.endEncoding()
            finish(drawCommand, label + "-fullscreen")
            try reportReads(label + "-fullscreen", target: target, expected: red, device: device, queue: queue)
        }
    }

    func testNativePyramidAndFinalReadbacks() throws {
        let device = try XCTUnwrap(MTLCreateSystemDefaultDevice(), "Need an actual Metal device; not a pass if unavailable")
        let queue = try XCTUnwrap(device.makeCommandQueue())
        let samplerDesc = MTLSamplerDescriptor()
        samplerDesc.minFilter = .linear
        samplerDesc.magFilter = .linear
        samplerDesc.sAddressMode = .clampToEdge
        samplerDesc.tAddressMode = .clampToEdge
        let sampler = try XCTUnwrap(device.makeSamplerState(descriptor: samplerDesc))
        _ = try XCTUnwrap(TiltShiftPipelines.shared(device, wait: true))
        let shape = TiltShiftFrame(effect: TiltShift3D(focus: 0.5, band: 0, blur: 24), pixelsPerPoint: 1)
        var input = [UInt8](repeating: 0, count: width * height * 4)
        input[2] = 255
        input[3] = 255
        let down: [UInt8] = [64, 4, 4, 0]
        let blurred: [UInt8] = [44, 34, 21, 13, 34, 27, 17, 10, 22, 17, 11, 6, 13, 10, 7, 3]
        var expected = input
        for i in blurred.indices { expected[i * 4 + 2] = blurred[i] }

        for storage in [MTLStorageMode.shared, .private] {
            let label = storage == .shared ? "tilt-shared" : "tilt-private"
            let target = try inputTexture(input, storage: storage, device: device, queue: queue)
            try reportReads(label + "-upload", target: target, expected: input, device: device, queue: queue)
            let pass = TiltShiftPass()
            let command = try XCTUnwrap(queue.makeCommandBuffer())
            let calls = pass.encode(command, target: target, frame: shape, device: device, sampler: sampler, wait: true)
            XCTAssertEqual(calls, 2, label)
            XCTAssertEqual(pass.levels.count, 1, label)
            finish(command, label + "-actual-pass")
            let mip = try XCTUnwrap(pass.levels.first)
            XCTAssertEqual(mip.width, 2, label)
            XCTAssertEqual(mip.height, 2, label)
            let actualMip = try blitRead(mip, device: device, queue: queue, name: label + "-mip-readback")
            let expectedMip = down.flatMap { value -> [UInt8] in [0, 0, value, value] }
            report(label + "-first-mip", actualMip, expectedMip, tolerance: 2)
            let actualFinal = try blitRead(target, device: device, queue: queue, name: label + "-final-readback")
            XCTAssertNotEqual(actualFinal, input, label + "-blur-must-write")
            report(label + "-final-blit", actualFinal, expected, tolerance: 4)
            XCTAssertEqual(stride(from: 3, to: actualFinal.count, by: 4).map { actualFinal[$0] },
                           stride(from: 3, to: input.count, by: 4).map { input[$0] }, label + "-alpha-is-preserved")
            if storage == .shared {
                let read = direct(target)
                report(label + "-final-direct", read, expected, tolerance: 4)
                XCTAssertEqual(read, actualFinal, label + "-CPU-readback-agrees")
            }
        }
    }
}
