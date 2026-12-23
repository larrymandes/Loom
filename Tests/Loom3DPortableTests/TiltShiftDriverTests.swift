import XCTest
import LoomCompiler
@testable import LoomCore
@testable import Loom3D

final class TiltShiftDriverTests: XCTestCase {
    private final class Stage {
        let runtime: LoomRuntime
        let driver = SceneDriver3D(trust: .app)

        init() throws {
            runtime = LoomRuntime(document: try LoomCompiler.compile("""
                state shift = nil
                state linear = false
                Scene3D(camera: .ortho(size: 4, position: [0, 0, 10], target: [0, 0, 0]), background: "#101010", shadows: false, linear: linear, tiltShift: shift) {
                    for i in range(20) key i {
                        Mesh(.box).position([-1.9 + i * 0.2, 0, 0]).size([0.1, 3.8, 0.1]).material(.unlit("#ffffff"))
                    }
                }.frame(width: 100, height: 100)
                """), trust: .app)
            sync()
        }

        func sync(width: CGFloat = 100, height: CGFloat = 100) {
            _ = runtime.flush()
            var container = runtime.root.kind == .scene3D ? runtime.root : nil
            runtime.root.forEachDescendant { if $0.kind == .scene3D { container = $0 } }
            guard let container else { XCTFail("missing 3D scene"); return }
            container.frame = CGRect(x: 0, y: 0, width: width, height: height)
            driver.sync(container)
        }

        func draw() -> Bool { driver.draw(width: 100, height: 100) }
        func setTilt(_ on: Bool) {
            runtime.set("shift", on ? .list([.double(0.5), .double(0.2), .double(6)]) : .null)
            sync()
        }
    }

    func testSceneTiltShiftBlursEdgesWithoutChangingBandAlphaOrRest() throws {
        let stage = try Stage()
        XCTAssertTrue(stage.draw())
        let off = stage.driver.pixels
        XCTAssertEqual(off.count, 100 * 100 * 4)
        guard off.count == 100 * 100 * 4 else { return }
        XCTAssertGreaterThan(Set(off).count, 2)
        stage.setTilt(true)
        XCTAssertTrue(stage.draw())
        let on = stage.driver.pixels, withBlur = stage.driver.bufferBytes
        XCTAssertEqual(on.count, off.count)
        guard on.count == off.count else { return }
        XCTAssertNotEqual(on, off)
        let band = 32 * 100 * 4..<68 * 100 * 4
        XCTAssertEqual(on[band], off[band])
        for i in stride(from: 3, to: on.count, by: 4) { XCTAssertEqual(on[i], off[i]) }
        XCTAssertFalse(stage.driver.wantsClock)
        stage.sync()
        XCTAssertFalse(stage.draw())
        stage.setTilt(false)
        XCTAssertTrue(stage.draw())
        XCTAssertEqual(stage.driver.pixels, off)
        XCTAssertLessThan(stage.driver.bufferBytes, withBlur)
        stage.runtime.set("linear", .bool(true))
        stage.setTilt(true)
        XCTAssertTrue(stage.draw())
        XCTAssertEqual(stage.driver.pixels, off)
        XCTAssertLessThan(stage.driver.bufferBytes, withBlur)
        stage.runtime.set("linear", .bool(false))
        stage.sync()
        XCTAssertTrue(stage.draw())
        XCTAssertEqual(stage.driver.pixels, on)
    }

    func testReleaseResizeAndInvalidTargetRecoverTheEffect() throws {
        let stage = try Stage()
        stage.setTilt(true)
        XCTAssertTrue(stage.draw())
        let on = stage.driver.pixels
        XCTAssertEqual(on.count, 100 * 100 * 4)
        let beforeBadPixel = stage.driver.bufferBytes
        XCTAssertFalse(stage.driver.draw(width: 0, height: 100))
        XCTAssertLessThan(stage.driver.bufferBytes, beforeBadPixel)
        XCTAssertTrue(stage.draw())
        XCTAssertEqual(stage.driver.pixels, on)
        XCTAssertTrue(stage.driver.draw(width: 80, height: 80))
        XCTAssertEqual(stage.driver.pixels.count, 80 * 80 * 4)
        XCTAssertTrue(stage.draw())
        XCTAssertEqual(stage.driver.pixels, on)
        let beforeBadLogical = stage.driver.bufferBytes
        stage.sync(width: 0, height: 0)
        XCTAssertLessThan(stage.driver.bufferBytes, beforeBadLogical)
        XCTAssertFalse(stage.draw())
        stage.sync()
        XCTAssertTrue(stage.draw())
        XCTAssertEqual(stage.driver.pixels, on)
        stage.driver.release()
        XCTAssertLessThan(stage.driver.bufferBytes, 1000)
        XCTAssertTrue(stage.draw())
        XCTAssertEqual(stage.driver.pixels, on)
    }

    func testTiltShiftConfigurationAndSharedPyramidSizes() {
        func list(_ v: Double...) -> Value { .list(v.map(Value.double)) }
        XCTAssertNil(TiltShift3D(nil))
        XCTAssertNil(TiltShift3D(list(0.5, 0.1, 0)))
        XCTAssertNil(TiltShift3D(list(0.5, 0.5, 6)))
        XCTAssertEqual(TiltShift3D(list(2, -1, 99)), TiltShift3D(focus: 1, band: 0, blur: 24))
        let count = TiltShift3D.levelCount(sigma: 18, width: 31, height: 17)
        XCTAssertEqual(count, 3)
        XCTAssertEqual(TiltShift3D.levelSizes(width: 31, height: 17, count: count), [SIMD2(16, 9), SIMD2(8, 5), SIMD2(4, 3)])
        XCTAssertEqual(TiltShift3D.levelSizes(width: 31, height: 17, count: 0), [])
    }
}
