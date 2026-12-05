// Print the CoreGraphics window number of the largest on-screen, normal-layer window
// owned by the process id given as the only argument (nothing when there is none).
// Used by the desktop QA driver (`--qa=<case>`) to capture only its own window.
import CoreGraphics
import Foundation

guard CommandLine.arguments.count == 2, let pid = Int(CommandLine.arguments[1]) else {
    FileHandle.standardError.write("usage: winid <pid>\n".data(using: .utf8)!)
    exit(2)
}
let list =
    CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] ?? []
var best: (num: Int, area: Double)? = nil
for w in list {
    guard (w[kCGWindowOwnerPID as String] as? Int) == pid,
        (w[kCGWindowLayer as String] as? Int) == 0,
        let num = w[kCGWindowNumber as String] as? Int,
        let b = w[kCGWindowBounds as String] as? [String: Double]
    else { continue }
    let area = (b["Width"] ?? 0) * (b["Height"] ?? 0)
    if best == nil || area > best!.area { best = (num, area) }
}
if let b = best { print(b.num) }
