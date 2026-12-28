import CoreGraphics
import Foundation

/// One Apple Pencil contact while the pencil works like a mouse. What the
/// contact means shows only later, so nothing is pressed at first: lifted, it
/// is a click; held still, a right click; moved, a stroke, which then begins
/// where the tip landed and keeps every sample and its pressure.
struct PencilPress {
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

    private enum State {
        case deciding([Sample])
        case stroke
        case spent
    }

    private let first: Sample
    private var state: State

    init(_ first: Sample) {
        self.first = first
        state = .deciding([first])
    }

    mutating func moved(_ samples: [Sample]) -> [Output] {
        switch state {
        case .stroke:
            return samples.map(Output.drag)
        case .spent:
            // The menu is open: the tip points into it.
            return samples.last.map { [.point($0)] } ?? []
        case .deciding(let kept):
            let all = kept + samples
            guard samples.contains(where: { distance($0) > Self.slop }) else {
                state = .deciding(all)
                return []
            }
            state = .stroke
            return [.down(first)] + all.dropFirst().map(Output.drag)
        }
    }

    /// `holdDelay` has passed since the contact began.
    mutating func held() -> [Output] {
        guard case .deciding = state else { return [] }
        state = .spent
        return [.secondaryClick(first)]
    }

    mutating func ended(_ last: Sample) -> [Output] {
        let moves = moved([last])
        defer { state = .spent }
        switch state {
        case .deciding: return [.click(first)]
        case .stroke: return moves + [.up(last)]
        case .spent: return moves
        }
    }

    /// The system took the contact away: end a stroke, but never click.
    mutating func cancelled(_ last: Sample) -> [Output] {
        defer { state = .spent }
        if case .stroke = state { return [.up(last)] }
        return []
    }

    private func distance(_ sample: Sample) -> CGFloat {
        hypot(sample.location.x - first.location.x, sample.location.y - first.location.y)
    }
}
