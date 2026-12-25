import AppKit
import Carbon
import CoreGraphics
import CoreMedia
import CoreVideo
import Foundation
import ScreenCaptureKit

struct Failure: Error, CustomStringConvertible {
    let description: String
    init(_ message: String) { description = message }
}

let resolution = CGSize(width: 1440, height: 900)
let clockRate: Double = {
    var info = mach_timebase_info_data_t()
    mach_timebase_info(&info)
    return Double(info.numer) / Double(info.denom) / 1_000_000
}()

struct Box {
    let x: Int, y: Int, width: Int, height: Int
    func read(_ pixels: UnsafePointer<UInt8>, stride: Int) -> [UInt8] {
        var out = [UInt8]()
        out.reserveCapacity(width * height)
        for row in y ..< y + height {
            let start = pixels + row * stride + x * 4
            for col in 0 ..< width {
                // Green channel has high contrast for both fonts and the background.
                out.append(start[col * 4 + 1])
            }
        }
        return out
    }
}

struct Frame {
    let display: UInt64
    let callback: UInt64
    let probe: [UInt8]
    let content: UInt64
}

final class Frames: NSObject, SCStreamOutput, @unchecked Sendable {
    let probe: Box
    private let lock = NSCondition()
    private var frames: [Frame] = []
    private var invalidFrames = 0

    init(probe: Box) { self.probe = probe }

    func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer, of type: SCStreamOutputType) {
        guard type == .screen, let image = sampleBuffer.imageBuffer,
              let attachments = (CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: false)
                  as? [[SCStreamFrameInfo: Any]])?.first,
              let status = attachments[.status] as? Int,
              status == SCFrameStatus.complete.rawValue,
              let when = attachments[.displayTime] as? UInt64 else { return }
        CVPixelBufferLockBaseAddress(image, .readOnly)
        defer { CVPixelBufferUnlockBaseAddress(image, .readOnly) }
        guard let address = CVPixelBufferGetBaseAddress(image),
              CVPixelBufferGetWidth(image) == Int(resolution.width),
              CVPixelBufferGetHeight(image) == Int(resolution.height) else {
            lock.lock()
            invalidFrames += 1
            lock.unlock()
            return
        }
        let pixels = UnsafePointer(address.assumingMemoryBound(to: UInt8.self))
        let stride = CVPixelBufferGetBytesPerRow(image)
        var hash: UInt64 = 14695981039346656037
        // Ignore scrollbars, cursor and chrome. Measure changes across the document column.
        for y in Swift.stride(from: 290, to: 845, by: 5) {
            for x in Swift.stride(from: 470, to: 920, by: 5) {
                hash = (hash ^ UInt64(pixels[y * stride + x * 4 + 1])) &* 1099511628211
            }
        }
        let frame = Frame(display: when, callback: mach_absolute_time(),
                          probe: probe.read(pixels, stride: stride),
                          content: hash)
        lock.lock()
        frames.append(frame)
        lock.broadcast()
        lock.unlock()
    }

    func snapshot() -> [Frame] {
        lock.lock()
        defer { lock.unlock() }
        return frames
    }

    func awaitFrame(from tick: UInt64, timeout: Double = 0.8, where predicate: (Frame) -> Bool) throws -> Frame {
        let deadline = Date().addingTimeInterval(timeout)
        lock.lock()
        defer { lock.unlock() }
        var visited = frames.partitioningIndex { $0.display >= tick }
        repeat {
            while visited < frames.count {
                let frame = frames[visited]
                visited += 1
                if predicate(frame) { return frame }
            }
        } while lock.wait(until: deadline)
        throw Failure("No matching compositor frame. Complete frames: \(frames.count), invalid size: \(invalidFrames).")
    }
}

extension Array {
    // ScreenCaptureKit delivers the presentation timestamps in chronological order.
    func partitioningIndex(where predicate: (Element) -> Bool) -> Int {
        var low = 0, high = count
        while low < high {
            let mid = (low + high) / 2
            if predicate(self[mid]) { high = mid } else { low = mid + 1 }
        }
        return low
    }
}

func get<T>(_ object: AXUIElement, _ attribute: String) -> T? {
    var value: CFTypeRef?
    guard AXUIElementCopyAttributeValue(object, attribute as CFString, &value) == .success else {
        return nil
    }
    return value as? T
}

func resize(_ pid: pid_t) throws -> CGRect {
    let app = AXUIElementCreateApplication(pid)
    guard let window: AXUIElement = get(app, kAXMainWindowAttribute) else {
        throw Failure("Aero has no accessible main window.")
    }
    var size = resolution
    let screen = CGDisplayBounds(CGMainDisplayID())
    var origin = CGPoint(x: screen.midX - size.width / 2, y: screen.minY + 44)
    let position = AXValueCreate(.cgPoint, &origin)!
    let dimensions = AXValueCreate(.cgSize, &size)!
    let moved = AXUIElementSetAttributeValue(window, kAXPositionAttribute as CFString, position)
    let resized = AXUIElementSetAttributeValue(window, kAXSizeAttribute as CFString, dimensions)
    guard resized == .success, moved == .success else {
        throw Failure("Could not configure the target window: \(resized.rawValue), \(moved.rawValue).")
    }
    _ = AXUIElementSetAttributeValue(app, kAXFrontmostAttribute as CFString, kCFBooleanTrue)
    _ = AXUIElementPerformAction(window, kAXRaiseAction as CFString)
    return CGRect(origin: origin, size: size)
}

final class Input {
    let pid: pid_t
    let window: CGRect
    init(pid: pid_t, window: CGRect) { self.pid = pid; self.window = window }

    func ensureFocused() throws {
        if NSWorkspace.shared.frontmostApplication?.processIdentifier != pid {
            throw Failure("The isolated Aero window lost foreground focus. Sampling halted.")
        }
    }

    func mouse(_ type: CGEventType, _ x: Int, _ y: Int) throws {
        try ensureFocused()
        guard let event = CGEvent(mouseEventSource: nil, mouseType: type,
                                  mouseCursorPosition: CGPoint(x: window.minX + Double(x),
                                                               y: window.minY + Double(y)),
                                  mouseButton: .left) else {
            throw Failure("Could not create mouse event.")
        }
        if type == .leftMouseDown || type == .leftMouseUp { event.setIntegerValueField(.mouseEventClickState, value: 1) }
        event.post(tap: .cghidEventTap)
    }

    @discardableResult
    func click(_ x: Int, _ y: Int) throws -> UInt64 {
        try mouse(.mouseMoved, x, y)
        let tick = mach_absolute_time()
        try mouse(.leftMouseDown, x, y)
        try mouse(.leftMouseUp, x, y)
        return tick
    }

    @discardableResult
    func key(_ code: CGKeyCode, flags: CGEventFlags = []) throws -> UInt64 {
        try ensureFocused()
        let down = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: true)!
        let up = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: false)!
        down.flags = flags
        up.flags = flags
        let tick = mach_absolute_time()
        down.post(tap: .cghidEventTap)
        up.post(tap: .cghidEventTap)
        return tick
    }

    func wheel(at x: Int, _ y: Int, delta: Int32) {
        let event = CGEvent(scrollWheelEvent2Source: nil, units: .pixel,
                            wheelCount: 1, wheel1: delta, wheel2: 0, wheel3: 0)!
        event.location = CGPoint(x: window.minX + Double(x), y: window.minY + Double(y))
        event.post(tap: .cghidEventTap)
    }
}

func fixed60(_ display: CGDirectDisplayID, _ original: CGDisplayMode) throws -> CGDisplayMode {
    let options = [kCGDisplayShowDuplicateLowResolutionModes as String: true] as CFDictionary
    guard let modes = CGDisplayCopyAllDisplayModes(display, options) else { throw Failure("No display modes.") }
    let available = (0 ..< CFArrayGetCount(modes)).map { index in
        Unmanaged<CGDisplayMode>.fromOpaque(CFArrayGetValueAtIndex(modes, index)!).takeUnretainedValue()
    }.filter { abs($0.refreshRate - 60) < 0.001 }
    if NSScreen.main.map({ $0.visibleFrame.height > resolution.height + 18 }) == true,
       let same = available.first(where: { mode in
        mode.width == original.width && mode.height == original.height && mode.pixelWidth == original.pixelWidth
       }) {
        return same
    }
    if let larger = available.filter({ mode in
        mode.width >= 1500 && mode.height >= 1040 && mode.pixelWidth == 2 * mode.width
    }).min(by: { $0.width * $0.height < $1.width * $1.height }) {
        return larger
    }
    throw Failure("No fixed 60 Hz Retina mode accommodating the complete window.")
}

func ms(_ from: UInt64, _ to: UInt64) -> Double { Double(Int64(to) - Int64(from)) * clockRate }
func percentile(_ values: [Double], _ fraction: Double) -> Double? {
    guard !values.isEmpty else { return nil }
    return values.sorted()[max(0, Int(ceil(Double(values.count) * fraction)) - 1)]
}

func summary(_ values: [Double]) -> [String: Any] {
    [
        "count": values.count,
        "p50_ms": percentile(values, 0.5) as Any,
        "p95_ms": percentile(values, 0.95) as Any,
        "p99_ms": percentile(values, 0.99) as Any,
        "max_ms": values.max() as Any,
    ]
}

func sleep(_ seconds: Double) async throws {
    try await Task.sleep(nanoseconds: UInt64(seconds * 1_000_000_000))
}

func sample(_ pid: pid_t, _ theme: String, _ clickX: Int, _ clickY: Int, _ box: Box,
            _ count: Int, _ scrollSeconds: Int, destination: URL) async throws -> [String: Any] {
    guard CGPreflightScreenCaptureAccess(), CGPreflightPostEventAccess(), AXIsProcessTrusted() else {
        throw Failure("Screen Recording, Post Event, and Accessibility permissions are required.")
    }
    guard let running = NSRunningApplication(processIdentifier: pid) else {
        throw Failure("Aero PID does not exist.")
    }
    let display = CGMainDisplayID()
    let original = CGDisplayCopyDisplayMode(display)!
    let mode = try fixed60(display, original)
    guard CGDisplaySetDisplayMode(display, mode, nil) == .success else { throw Failure("Failed to set 60 Hz.") }
    let cursor = CGEvent(source: nil)?.location
    defer {
        let result = CGDisplaySetDisplayMode(display, original, nil)
        if let cursor { CGWarpMouseCursorPosition(cursor) }
        fputs("Display restored: \(result.rawValue), mode \(CGDisplayCopyDisplayMode(display)?.ioDisplayModeID ?? 0)\n", stderr)
    }
    try await sleep(1.0)
    let actual = CGDisplayCopyDisplayMode(display)!
    guard abs(actual.refreshRate - 60) < 0.001 else { throw Failure("Display is not running at fixed 60 Hz.") }
    _ = running.activate()
    try await sleep(0.4)
    let geometry = try resize(pid)
    let previousInput = TISCopyCurrentKeyboardInputSource().takeRetainedValue()
    let inputs = TISCreateInputSourceList(
        [kTISPropertyInputSourceID as String: "com.apple.keylayout.ABC"] as CFDictionary, false
    ).takeRetainedValue()
    guard CFArrayGetCount(inputs) == 1 else { throw Failure("ABC input source is unavailable.") }
    let abc = Unmanaged<TISInputSource>.fromOpaque(CFArrayGetValueAtIndex(inputs, 0)).takeUnretainedValue()
    guard TISSelectInputSource(abc) == noErr else { throw Failure("Could not select ABC input source.") }
    defer { TISSelectInputSource(previousInput) }
    try await sleep(0.4)
    let content = try await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: true)
    guard let window = content.windows.first(where: {
        $0.owningApplication?.processID == pid && $0.windowLayer == 0
    }) else { throw Failure("No ScreenCaptureKit window for the isolated Aero process.") }
    guard abs(window.frame.width - resolution.width) < 1 && abs(window.frame.height - resolution.height) < 1 else {
        throw Failure("Unexpected captured window size: \(window.frame).")
    }
    guard abs(geometry.minX - window.frame.minX) < 2 && abs(geometry.minY - window.frame.minY) < 2 else {
        throw Failure("Window did not move to the configured origin. Actual: \(window.frame).")
    }
    fputs("Window \(window.windowID) \(window.frame), display mode \(actual.ioDisplayModeID) at \(actual.refreshRate) Hz\n", stderr)
    if let setup = ProcessInfo.processInfo.environment["AERO_P1_SETUP_IMAGE"] {
        let capture = Process()
        capture.executableURL = URL(fileURLWithPath: "/usr/sbin/screencapture")
        capture.arguments = ["-x", "-o", "-l", String(window.windowID), setup]
        try capture.run()
        capture.waitUntilExit()
        guard capture.terminationStatus == 0 else { throw Failure("Could not save the setup window image.") }
    }
    let input = Input(pid: pid, window: window.frame)
    let frames = Frames(probe: box)
    let capture = SCStreamConfiguration()
    capture.width = Int(resolution.width)
    capture.height = Int(resolution.height)
    capture.minimumFrameInterval = CMTime(value: 1, timescale: 120)
    capture.queueDepth = 5
    capture.showsCursor = false
    capture.pixelFormat = kCVPixelFormatType_32BGRA
    let filter = SCContentFilter(desktopIndependentWindow: window)
    let stream = SCStream(filter: filter, configuration: capture, delegate: nil)
    try stream.addStreamOutput(frames, type: .screen, sampleHandlerQueue: DispatchQueue(label: "aero.p1.frames"))
    try await stream.startCapture()
    do {
        try input.click(clickX, clickY)
        try await sleep(0.15)
        let cursorEnd = try input.key(124, flags: .maskCommand)
        try await sleep(0.7)
        let blankFrames = frames.snapshot().filter { ms(cursorEnd, $0.display) >= 100 }
        guard let blank = blankFrames.last else { throw Failure("No initial frame.") }
        let background = blank.probe.sorted()[blank.probe.count / 2]
        guard (background < 128) == (theme == "dark") else {
            throw Failure("Compositor pixels do not match expected \(theme) theme: \(background).")
        }
        let first = try input.key(46, flags: .maskShift)
        let calibration = try frames.awaitFrame(from: first) { frame in
            zip(frame.probe, blank.probe).filter { abs(Int($0) - Int($1)) > 50 }.count >= 30
        }
        guard let note = ProcessInfo.processInfo.environment["AERO_P1_NOTE"] else {
            throw Failure("AERO_P1_NOTE must point to the isolated fixture for glyph verification.")
        }
        try await sleep(0.9)
        let saved = try String(contentsOfFile: note, encoding: .utf8)
        guard saved.contains(" · ENDM\n") else {
            throw Failure("The warm-up event did not commit the expected M glyph to the isolated source.")
        }
        let glyphFrames = frames.snapshot().filter { $0.display >= calibration.display }
        guard let reference = glyphFrames.last else { throw Failure("No settled glyph frame.") }
        // The caret blinks between input trials. Only compare pixels stable within both states.
        let mask = reference.probe.indices.filter { index in
            let before = Int(blank.probe[index])
            let after = Int(reference.probe[index])
            return abs(after - before) > 50
                && blankFrames.allSatisfy { abs(Int($0.probe[index]) - before) <= 20 }
                && glyphFrames.allSatisfy { abs(Int($0.probe[index]) - after) <= 20 }
        }
        guard Set(mask.map { $0 % box.width }).count >= 6 else {
            throw Failure("Glyph calibration only matched a narrow cursor or the wrong pixel region.")
        }
        let useBackspace = ProcessInfo.processInfo.environment["AERO_P1_RESET"] == "backspace"
        let resetKey: CGKeyCode = useBackspace ? 51 : 6
        let resetFlags: CGEventFlags = useBackspace ? [] : .maskCommand
        func matches(_ frame: Frame, _ wanted: Frame) -> Bool {
            mask.filter { abs(Int(frame.probe[$0]) - Int(wanted.probe[$0])) <= 20 }.count * 10 >= mask.count * 9
        }
        fputs("Validated warm-up glyph and stable mask of \(mask.count) pixels\n", stderr)
        func awaitGlyph(from tick: UInt64, matching expected: Frame, stage: String) throws -> Frame {
            do {
                return try frames.awaitFrame(from: tick) { matches($0, expected) }
            } catch {
                throw Failure("\(stage): \(error)")
            }
        }
        let reset = try input.key(resetKey, flags: resetFlags)
        _ = try awaitGlyph(from: reset, matching: blank, stage: "Reset warm-up glyph")
        let inputStarted = Date().timeIntervalSince1970
        var keyRows: [[String: Any]] = []
        for trial in 0 ..< count + 15 {
            // Vary the event phase against the 60 Hz compositor clock.
            try await sleep(0.038 + Double((trial * 17) % 31) / 1000)
            let posted = try input.key(46, flags: .maskShift)
            let appeared = try awaitGlyph(from: posted, matching: reference, stage: "Insert glyph in trial \(trial + 1)")
            if trial >= 15 {
                keyRows.append(["event_ticks": posted, "display_ticks": appeared.display,
                                "latency_ms": ms(posted, appeared.display),
                                "callback_ms_after_display": ms(appeared.display, appeared.callback)])
            }
            let reset = try input.key(resetKey, flags: resetFlags)
            _ = try awaitGlyph(from: reset, matching: blank, stage: "Reset glyph in trial \(trial + 1)")
        }
        fputs("Captured \(keyRows.count) valid glyph trials, mask \(mask.count) pixels\n", stderr)
        // Remove selection and move clear of the layout probe before the scroll scenario.
        try input.key(53)
        try input.key(53)
        try input.mouse(.mouseMoved, 790, 590)
        try await sleep(0.25)
        let scrollWarmup = 60
        let scrollStarted = Date().timeIntervalSince1970
        let wheelStart = mach_absolute_time()
        var sent: [UInt64] = []
        for tick in 0 ... scrollWarmup + scrollSeconds * 60 {
            let elapsed = ms(wheelStart, mach_absolute_time())
            let delay = Double(tick) * 1000 / 60 - elapsed
            if delay > 0 { try await sleep(delay / 1000) }
            if tick % 30 == 0 { try input.ensureFocused() }
            if tick >= scrollWarmup { sent.append(mach_absolute_time()) }
            input.wheel(at: 790, 590, delta: -15)
        }
        let scrollStart = sent[0]
        try await sleep(0.15)
        let end = sent.last ?? scrollStart
        let scrolling = frames.snapshot().filter { $0.display >= scrollStart && $0.display <= end }
        var displayed: [Frame] = []
        for frame in scrolling where frame.content != displayed.last?.content { displayed.append(frame) }
        let intervals = zip(displayed, displayed.dropFirst()).map { ms($0.display, $1.display) }
        let gaps = intervals + [displayed.first.map { ms(scrollStart, $0.display) } ?? ms(scrollStart, end),
                                displayed.last.map { ms($0.display, end) } ?? ms(scrollStart, end)]
        var result: [String: Any] = [
            "theme": theme, "display_hz": actual.refreshRate, "window_width": window.frame.width,
            "low_power_mode": ProcessInfo.processInfo.isLowPowerModeEnabled,
            "thermal_state": ProcessInfo.processInfo.thermalState.rawValue,
            "input_started_unix_seconds": inputStarted, "scroll_started_unix_seconds": scrollStarted,
            "window_height": window.frame.height, "retina_scale": filter.pointPixelScale,
            "probe_background_luma": background,
            "glyph_probe_mask_pixels": mask.count, "calibrated_glyph": "M", "input_samples": keyRows,
            "glyph_reset": useBackspace ? "backspace" : "undo",
            "input_summary": summary(keyRows.map { $0["latency_ms"] as! Double }),
            "scroll_seconds": ms(scrollStart, end) / 1000, "scroll_warmup_events": scrollWarmup, "scroll_events": sent,
            "captured_scroll_frames": scrolling.count, "scroll_frame_ticks": displayed.map(\.display),
            "scroll_summary": summary(intervals), "scroll_max_gap_ms": gaps.max() as Any,
            "tick_ms": clockRate, "probe": [box.x, box.y, box.width, box.height],
        ]
        try JSONSerialization.data(withJSONObject: result, options: [.prettyPrinted, .sortedKeys])
            .write(to: destination, options: .atomic)
        let textMask = blank.probe.indices.filter { index in
            abs(Int(blank.probe[index]) - Int(background)) > 50
                && blankFrames.allSatisfy { abs(Int($0.probe[index]) - Int(blank.probe[index])) <= 20 }
        }
        guard textMask.count >= 20 else { throw Failure("No stable text mask for note-open frames.") }
        result["reopen_started_unix_seconds"] = Date().timeIntervalSince1970
        try input.click(90, 191)
        try await sleep(0.6)
        try input.key(18, flags: .maskCommand)
        try input.key(13, flags: .maskCommand)
        try await sleep(0.3)
        var openRows: [[String: Any]] = []
        for _ in 0 ..< 10 {
            let posted = try input.click(90, 164)
            let appeared = try frames.awaitFrame(from: posted, timeout: 2) { frame in
                textMask.filter { abs(Int(frame.probe[$0]) - Int(blank.probe[$0])) <= 20 }.count * 10
                    >= textMask.count * 9
            }
            openRows.append(["event_ticks": posted, "display_ticks": appeared.display,
                             "latency_ms": ms(posted, appeared.display)])
            try await sleep(0.3)
            try input.key(13, flags: .maskCommand)
            try await sleep(0.2)
        }
        try await stream.stopCapture()
        result["note_reopen_samples"] = openRows
        result["note_reopen_summary"] = summary(openRows.map { $0["latency_ms"] as! Double })
        return result
    } catch {
        if let setup = ProcessInfo.processInfo.environment["AERO_P1_SETUP_IMAGE"] {
            let capture = Process()
            capture.executableURL = URL(fileURLWithPath: "/usr/sbin/screencapture")
            capture.arguments = ["-x", "-o", "-l", String(window.windowID), setup + ".failed.png"]
            try? capture.run()
            capture.waitUntilExit()
        }
        try? await stream.stopCapture()
        throw error
    }
}

func check(_ result: [String: Any]) throws {
    guard let input = result["input_summary"] as? [String: Any],
          let count = input["count"] as? Int, count >= 200,
          let p95 = input["p95_ms"] as? Double, p95.isFinite,
          let p99 = input["p99_ms"] as? Double, p99.isFinite,
          let seconds = result["scroll_seconds"] as? Double, seconds >= 29,
          let scroll = result["scroll_summary"] as? [String: Any],
          let scrollP95 = scroll["p95_ms"] as? Double, scrollP95.isFinite,
          let gap = result["scroll_max_gap_ms"] as? Double, gap.isFinite else {
        throw Failure("Performance gate requires 200 valid inputs and 30 seconds of compositor scroll samples.")
    }
    guard p95 <= 50 && p99 <= 100 else {
        throw Failure("Input p95 \(p95) ms or p99 \(p99) ms exceeds its budget.")
    }
    guard scrollP95 <= 20 && gap < 100 else {
        throw Failure("Scroll p95 \(scrollP95) ms or maximum gap \(gap) ms exceeds its budget.")
    }
    guard let reopen = result["note_reopen_summary"] as? [String: Any],
          let reopenCount = reopen["count"] as? Int, reopenCount >= 10,
          let reopenP95 = reopen["p95_ms"] as? Double, reopenP95.isFinite, reopenP95 <= 1000 else {
        throw Failure("Performance gate requires 10 note-reopen frames with p95 at most 1000 ms.")
    }
    print("PASS: input p95 \(p95) ms, scroll p95 \(scrollP95) ms, maximum gap \(gap) ms, reopen p95 \(reopenP95) ms")
}

let args = CommandLine.arguments
do {
    if args.count == 3 && args[1] == "check" {
        let data = try Data(contentsOf: URL(fileURLWithPath: args[2]))
        guard let result = try JSONSerialization.jsonObject(with: data) as? [String: Any] else {
            throw Failure("Performance result must be a JSON object.")
        }
        try check(result)
    } else if args.count == 3 && args[1] == "resize", let pid = pid_t(args[2]) {
        print(try resize(pid))
    } else if args.count == 13 && args[1] == "sample", let pid = pid_t(args[2]) {
        let point = args[4...9].map { Int($0)! }
        let box = Box(x: point[2], y: point[3], width: point[4], height: point[5])
        let result = try await sample(pid, args[3], point[0], point[1], box, Int(args[10])!, Int(args[11])!,
                                      destination: URL(fileURLWithPath: args[12]))
        let data = try JSONSerialization.data(withJSONObject: result, options: [.prettyPrinted, .sortedKeys])
        try data.write(to: URL(fileURLWithPath: args[12]), options: .atomic)
    } else {
        throw Failure("Usage: window-perf check RESULT | resize PID | sample PID THEME CLICK_X CLICK_Y PROBE_X PROBE_Y PROBE_W PROBE_H COUNT SCROLL_SECONDS OUTPUT")
    }
} catch {
    fputs("P1: \(error)\n", stderr)
    exit(1)
}
