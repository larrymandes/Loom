#if canImport(Darwin)
import Darwin
#elseif canImport(Glibc)
import Glibc
#elseif canImport(Musl)
import Musl
#else
import Foundation
#endif

public struct SpringRest: Equatable, Sendable {
    public enum Result: Equatable, Sendable {
        case settled(at: Double)
        case nonsettling
    }

    public let mass: Double
    public let stiffness: Double
    public let damping: Double
    public let displacement: Double
    public let initialVelocity: Double

    public init?(mass: Double, stiffness: Double, damping: Double, displacement: Double, initialVelocity: Double) {
        guard mass.isFinite, mass > 0, stiffness.isFinite, stiffness > 0 else { return nil }
        guard damping.isFinite, damping >= 0 else { return nil }
        guard displacement.isFinite, initialVelocity.isFinite else { return nil }
        self.mass = mass
        self.stiffness = stiffness
        self.damping = damping
        self.displacement = displacement
        self.initialVelocity = initialVelocity
    }

    public func restTime(displacementTolerance: Double, speedTolerance: Double) -> Result? {
        guard displacementTolerance.isFinite, displacementTolerance > 0 else { return nil }
        guard speedTolerance.isFinite, speedTolerance > 0 else { return nil }
        if displacement == 0 && initialVelocity == 0 { return .settled(at: 0) }

        let decay = damping / (2 * mass)
        let natural = (stiffness / mass).squareRoot()
        let x0 = displacement
        let v0 = initialVelocity

        if decay == 0 { return .nonsettling }

        let difference = decay * decay - natural * natural
        if difference < 0 {
            let damped = (-difference).squareRoot()
            let b = (v0 + decay * x0) / damped
            let amplitude = hypot(x0, b)
            let byDisplacement = SpringRest.logRatio(amplitude, displacementTolerance) / decay
            let bySpeed = SpringRest.logRatio(amplitude * natural, speedTolerance) / decay
            return SpringRest.finite(max(0, byDisplacement, bySpeed))
        }

        if difference == 0 {
            let slope = v0 + decay * x0
            let peak = abs(slope) > 0 ? max(0, 1 / decay - abs(x0) / abs(slope)) : 0
            let speedPeak = abs(slope) > 0 ? max(0, 1 / decay - abs(v0) / (decay * abs(slope))) : 0
            let start = max(peak, speedPeak)
            return SpringRest.search(from: start, scale: 1 / decay) { t in
                let envelope = exp(-decay * t)
                let x = (abs(x0) + abs(slope) * t) * envelope
                let v = (abs(v0) + decay * abs(slope) * t) * envelope
                return x <= displacementTolerance && v <= speedTolerance
            }
        }

        let root = difference.squareRoot()
        let fast = -decay - root
        let slow = (stiffness / mass) / fast
        let c1 = (v0 - fast * x0) / (slow - fast)
        let c2 = x0 - c1
        return SpringRest.search(from: 0, scale: 1 / -slow) { t in
            let slowTerm = exp(slow * t)
            let fastTerm = exp(fast * t)
            let x = abs(c1) * slowTerm + abs(c2) * fastTerm
            let v = abs(c1 * slow) * slowTerm + abs(c2 * fast) * fastTerm
            return x <= displacementTolerance && v <= speedTolerance
        }
    }

    private static func search(from start: Double, scale: Double, within: (Double) -> Bool) -> Result? {
        guard start.isFinite, scale.isFinite, scale > 0 else { return nil }
        if within(start) { return .settled(at: start) }
        var low = start
        var high = start + scale
        var steps = 0
        while !within(high) {
            low = high
            high = start + (high - start) * 2
            steps += 1
            guard steps < 128, high.isFinite else { return nil }
        }
        for _ in 0..<128 {
            let middle = (low + high) / 2
            if middle <= low || middle >= high { break }
            if within(middle) { high = middle } else { low = middle }
        }
        return .settled(at: high)
    }

    private static func logRatio(_ value: Double, _ tolerance: Double) -> Double {
        value <= tolerance ? 0 : log(value) - log(tolerance)
    }

    private static func finite(_ time: Double) -> Result? {
        time.isFinite ? .settled(at: time) : nil
    }
}
