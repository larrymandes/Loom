import LoomCore
import LoomCoreAnimation
import QuartzCore

private extension LoomAnimationTiming.Preset {
    var mediaName: CAMediaTimingFunctionName {
        switch self {
        case .linear: return .linear
        case .easeIn: return .easeIn
        case .easeOut: return .easeOut
        case .easeInOut: return .easeInEaseOut
        case .default: return .default
        }
    }
}

public extension LoomTiming {
    var function: CAMediaTimingFunction {
        switch self {
        case let .named(name):
            let preset = LoomAnimationTiming.Preset(rawValue: name) ?? .default
            return CAMediaTimingFunction(name: preset.mediaName)
        case let .bezier(a, b, c, d):
            return CAMediaTimingFunction(controlPoints: Float(a), Float(b), Float(c), Float(d))
        }
    }
}

public final class LoomAnimationCompletion: NSObject, CAAnimationDelegate {
    private var completion: ((Bool) -> Void)?

    public init(_ completion: @escaping (Bool) -> Void) { self.completion = completion }

    public func animationDidStop(_ anim: CAAnimation, finished flag: Bool) {
        let done = completion
        completion = nil
        done?(flag)
    }
}

public struct LoomKeyframeTiming {
    private let main: CAMediaTimingFunction
    private let segments: [CAMediaTimingFunction]
    private let tracks: [String: LoomTiming]

    public init(_ frames: LoomKeyframes) {
        main = LoomCurve.timingFunction(frames.timing)
        segments = frames.curves?.map(LoomCurve.timingFunction) ?? []
        tracks = frames.trackCurves
    }

    public func functions(for track: String?, values: Int) -> [CAMediaTimingFunction] {
        let count = max(1, values - 1)
        if let track, let own = tracks[track] {
            return Array(repeating: LoomCurve.timingFunction(own), count: count)
        }
        if segments.isEmpty { return Array(repeating: main, count: count) }
        return (0..<count).map { segments[min($0, segments.count - 1)] }
    }
}

extension LoomCurve {
    public func timingFunction(_ name: String) -> CAMediaTimingFunction { LoomTiming.named(name).function }

    public static func timingFunction(_ t: LoomTiming) -> CAMediaTimingFunction { t.function }

    public func animation(keyPath: String, from: Any?, to: Any? = nil, additive: Bool = false) -> CAAnimation {
        let a: CABasicAnimation
        switch kind {
        case let .spring(mass, stiffness, damping, springDuration):
            let s = CASpringAnimation(keyPath: keyPath)
            s.mass = CGFloat(mass)
            s.stiffness = CGFloat(stiffness)
            s.damping = CGFloat(damping)
            if springDuration > 0 {
                s.duration = springDuration
                s.speed = Float(springDuration / duration)
                s.timingFunction = timingFunction("linear")
            } else {
                s.duration = s.settlingDuration
            }
            a = s
        case let .timing(name):
            a = CABasicAnimation(keyPath: keyPath)
            a.duration = duration
            a.timingFunction = timingFunction(name)
        case let .bezier(x1, y1, x2, y2):
            a = CABasicAnimation(keyPath: keyPath)
            a.duration = duration
            a.timingFunction = LoomTiming.bezier(x1, y1, x2, y2).function
        }
        a.fromValue = from
        if let to = to { a.toValue = to }
        if additive { a.isAdditive = true }
        return delay > 0 ? LoomCurve.afterCommit(a, delay: delay) : a
    }

    public static func afterCommit(_ a: CAAnimation, delay: Double, layer: CALayer? = nil) -> CAAnimation {
        let total = delay + a.duration * (a.autoreverses ? 2 : 1) * Double(max(1, a.repeatCount)) / Double(a.speed)
        guard total.isFinite, total < 86_400 else {
            a.beginTime = (layer?.convertTime(CACurrentMediaTime(), from: nil) ?? CACurrentMediaTime()) + delay
            a.fillMode = .backwards
            return a
        }
        a.beginTime = delay
        a.fillMode = .backwards
        let group = CAAnimationGroup()
        group.animations = [a]
        group.duration = total
        return group
    }
}
