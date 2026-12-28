import CoreGraphics
import Foundation

/// One Apple Pencil contact while the pencil works like a mouse. What the
/// contact means shows only later, so nothing is pressed at first: lifted, it
/// is a click; held still, a right click; moved, what `Style` says. A stroke
/// begins where the tip landed and keeps every sample and its pressure.
struct PencilPress {
    enum Style {
        /// Moving is a stroke.
        case drag
        /// Moving only moves the pointer: hover for a screen that cannot feel
        /// a tip above it.
        case glide
        /// The contact right after a tap while gliding, as on a trackpad:
        /// moving is a stroke, and so is holding still, with no right click.
        case grab
    }

    struct Sample: Equatable {
        /// In the view, in points: what the slop is measured in.
        var location: CGPoint
        /// Normalized to the video, like all input.
        var x: Double
        var y: Double
        var pressure = 0.0
        var azimuth = 0.0
        var altitude = 0.0
    }

    enum Output: Equatable {
        case point(Sample)
        case click(Sample)
        case secondaryClick(Sample)
        case down(Sample)
        case drag(Sample)
        case up(Sample)
    }

    /// UIKit's own long press: long enough not to be a slow tap.
    static let holdDelay: TimeInterval = 0.5
    /// How far, in points, a resting tip may tremble; about a millimeter.
    static let slop: CGFloat = 6

    /// How soon and how near a contact must follow a tap to belong to it.
    static let tapInterval: TimeInterval = 0.35
    static let tapDistance: CGFloat = 20

    /// A finished tap, to count the next one.
    struct Tap {
        var time: TimeInterval
        var location: CGPoint
        var count: Int

        func isFollowed(by location: CGPoint, at time: TimeInterval) -> Bool {
            time - self.time <= PencilPress.tapInterval
                && hypot(location.x - self.location.x, location.y - self.location.y) <= PencilPress.tapDistance
        }
    }

    private enum State {
        case deciding([Sample])
        case stroke
        case pointing
    }

    let style: Style
    private let first: Sample
    private var state: State

    init(_ first: Sample, style: Style) {
        self.first = first
        self.style = style
        state = .deciding([first])
    }

    mutating func moved(_ samples: [Sample]) -> [Output] {
        switch state {
        case .stroke:
            return samples.map(Output.drag)
        case .pointing:
            return samples.last.map { [.point($0)] } ?? []
        case .deciding(let kept):
            let all = kept + samples
            guard samples.contains(where: { distance($0) > Self.slop }) else {
                state = .deciding(all)
                return []
            }
            if style == .glide {
                state = .pointing
                return samples.last.map { [.point($0)] } ?? []
            }
            state = .stroke
            return [.down(first)] + all.dropFirst().map(Output.drag)
        }
    }

    /// `holdDelay` has passed since the contact began.
    mutating func held() -> [Output] {
        guard case .deciding = state else { return [] }
        if style == .grab {
            state = .stroke
            return [.down(first)]
        }
        state = .pointing   // into the menu that just opened
        return [.secondaryClick(first)]
    }

    mutating func ended(_ last: Sample) -> [Output] {
        let moves = moved([last])
        defer { state = .pointing }
        switch state {
        case .deciding: return [.click(first)]
        case .stroke: return moves + [.up(last)]
        case .pointing: return moves
        }
    }

    /// The system took the contact away: end a stroke, but never click.
    mutating func cancelled(_ last: Sample) -> [Output] {
        defer { state = .pointing }
        if case .stroke = state { return [.up(last)] }
        return []
    }

    private func distance(_ sample: Sample) -> CGFloat {
        hypot(sample.location.x - first.location.x, sample.location.y - first.location.y)
    }
}
