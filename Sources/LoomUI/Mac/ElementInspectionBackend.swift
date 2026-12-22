import AppKit
import LoomCore

extension LoomView: ElementInspectionHost {
    @_spi(LoomTools) public func agentProbe(element: String?, question: String?, tokens: Int) -> [Value] {
        inspectionValues(agentTree(limit: 400, details: true, element: element, question: question, tokens: tokens))
    }

    func inspectionColor(_ ref: ColorRef) -> [CGFloat]? {
        theme.color(ref, default: "text").converted(to: LoomRasterSpace.sRGB, intent: .defaultIntent, options: nil)?.components
    }

    func inspectionText(_ style: Style, fitting width: CGFloat?) -> (font: String, fullWidth: CGFloat?, lines: Int) {
        let font = theme.font(style.font)
        let name = "\(font.fontName) \(font.pointSize)"
        guard let full = LoomTextMeasure.shape(style.text, font: font, kern: style.kerning, maxWidth: 1_000_000, lineLimit: nil) else {
            return (name, nil, 0)
        }
        let lines = width.flatMap { LoomTextMeasure.shape(style.text, font: font, kern: style.kerning, maxWidth: $0, lineLimit: nil)?.lines.count }
        return (name, full.width, lines ?? 0)
    }
}
