// Screen or window video capture: ScreenCaptureKit -> H.264 in a fragmented MP4 (AVAssetWriter),
// plus capture-target listing and media duration probing.

import AVFoundation
import CoreGraphics
import CoreMedia
import Darwin
import Foundation
import ScreenCaptureKit

private let targetDisplay: UInt8 = 0
private let targetWindow: UInt8 = 1
private let framesPerSecond: Int32 = 15
/// Longest output side; keeps H.264 within the hardware encoder's limits.
private let maxDimension: Double = 3840

// MARK: - Helpers

private final class WaitBox<T>: @unchecked Sendable {
    var value: T?
}

/// Runs `body` and blocks until it calls back, or `timeout` passes (then nil).
/// Never call on a queue the callback needs.
private func waitFor<T>(_ timeout: TimeInterval, _ body: (@escaping (T) -> Void) -> Void) -> T? {
    let box = WaitBox<T>()
    let sem = DispatchSemaphore(value: 0)
    body { v in
        box.value = v
        sem.signal()
    }
    return sem.wait(timeout: .now() + timeout) == .timedOut ? nil : box.value
}

private func isPermissionError(_ error: Error) -> Bool {
    let e = error as NSError
    return e.domain == SCStreamErrorDomain && e.code == SCStreamError.Code.userDeclined.rawValue
}

private func shareableContent(timeout: TimeInterval) -> Result<SCShareableContent, CaptureFailure> {
    let r: (SCShareableContent?, Error?)? = waitFor(timeout) { done in
        SCShareableContent.getExcludingDesktopWindows(true, onScreenWindowsOnly: true) { c, e in done((c, e)) }
    }
    guard let r else { return .failure(CaptureFailure(code: tmeeErrOther, message: "SCShareableContent timed out")) }
    if let c = r.0 { return .success(c) }
    let err = r.1 ?? CaptureFailure(code: tmeeErrOther, message: "no shareable content")
    let code = isPermissionError(err) ? tmeeErrPermission : tmeeErrOther
    return .failure(CaptureFailure(code: code, message: "SCShareableContent: \(err)"))
}

// MARK: - Targets

/// Displays come from Core Graphics, which needs no permission, so the picker always offers them.
/// Windows need ScreenCaptureKit (Screen Recording permission); without it none are listed.
func listCaptureTargets() -> [[String: Any]] {
    var out: [[String: Any]] = []
    var count: UInt32 = 0
    if CGGetActiveDisplayList(0, nil, &count) == .success, count > 0 {
        var ids = [CGDirectDisplayID](repeating: 0, count: Int(count))
        if CGGetActiveDisplayList(count, &ids, &count) == .success {
            for (i, id) in ids.prefix(Int(count)).enumerated() {
                let main = CGDisplayIsMain(id) != 0 ? " (main)" : ""
                let title = "Display \(i + 1)\(main), \(CGDisplayPixelsWide(id))×\(CGDisplayPixelsHigh(id))"
                out.append(["kind": "display", "id": id, "title": title, "app": ""])
            }
        }
    }
    guard CGPreflightScreenCaptureAccess(), case .success(let content) = shareableContent(timeout: 3) else { return out }
    let pid = getpid()
    for w in content.windows where w.windowLayer == 0 && w.isOnScreen && w.frame.width >= 50 && w.frame.height >= 50 {
        guard let title = w.title, !title.isEmpty, let app = w.owningApplication, app.processID != pid else { continue }
        out.append(["kind": "window", "id": w.windowID, "title": title, "app": app.applicationName])
    }
    return out
}

@_cdecl("tmee_list_capture_targets")
public func tmeeListCaptureTargets() -> UnsafeMutablePointer<CChar>? {
    guard let data = try? JSONSerialization.data(withJSONObject: listCaptureTargets()),
          let json = String(data: data, encoding: .utf8) else { return strdup("[]") }
    return strdup(json)
}

// MARK: - Media duration

@_cdecl("tmee_media_duration_ms")
public func tmeeMediaDurationMs(_ path: UnsafePointer<CChar>?) -> Int64 {
    guard let path else { return -1 }
    let url = URL(fileURLWithPath: String(cString: path))
    guard FileManager.default.fileExists(atPath: url.path) else { return -1 }
    let asset = AVURLAsset(url: url)
    let ms: Int64? = waitFor(10) { done in
        Task {
            // A file with no tracks (not a movie) reports duration 0 instead of failing.
            guard let (d, tracks) = try? await asset.load(.duration, .tracks),
                  !tracks.isEmpty, d.isNumeric, d.seconds >= 0 else { return done(-1) }
            done(Int64((d.seconds * 1000).rounded()))
        }
    }
    return ms ?? -1
}

// MARK: - Video capture

final class VideoCapture: NSObject, TmeeCapture, SCStreamOutput, SCStreamDelegate {
    private let filter: SCContentFilter
    private let writer: AVAssetWriter
    private let input: AVAssetWriterInput
    private let width: Int
    private let height: Int
    /// Delegate and sample callbacks run here, serially.
    private let queue = DispatchQueue(label: "io.github.lokielse.tmee.video")
    private let statusLock = NSLock()
    private var statusCode: Int32 = tmeeOK
    private var stream: SCStream?
    // Touched only on `queue`.
    private var sessionStarted = false
    private var finished = false
    private var lastPTS = CMTime.invalid

    init(filter: SCContentFilter, url: URL) throws {
        self.filter = filter
        let scale = Double(filter.pointPixelScale)
        var w = Double(filter.contentRect.width) * scale
        var h = Double(filter.contentRect.height) * scale
        guard w >= 2, h >= 2 else { throw CaptureFailure(code: tmeeErrDevice, message: "empty capture area") }
        let shrink = min(1, maxDimension / max(w, h))
        w *= shrink
        h *= shrink
        width = Int(w) & ~1 // H.264 needs even dimensions
        height = Int(h) & ~1

        try? FileManager.default.removeItem(at: url) // AVAssetWriter refuses an existing file
        do {
            writer = try AVAssetWriter(outputURL: url, fileType: .mp4)
        } catch {
            throw CaptureFailure(code: tmeeErrOther, message: "AVAssetWriter: \(error)")
        }
        // Fragments make the file playable up to the last fragment if the process dies.
        writer.movieFragmentInterval = CMTime(seconds: 2, preferredTimescale: 600)
        let bitsPerSecond = Int(Double(width * height) * Double(framesPerSecond) * 0.06)
        input = AVAssetWriterInput(mediaType: .video, outputSettings: [
            AVVideoCodecKey: AVVideoCodecType.h264,
            AVVideoWidthKey: width,
            AVVideoHeightKey: height,
            AVVideoCompressionPropertiesKey: [
                AVVideoAverageBitRateKey: max(bitsPerSecond, 500_000),
                AVVideoExpectedSourceFrameRateKey: framesPerSecond,
                AVVideoMaxKeyFrameIntervalKey: Int(framesPerSecond) * 2,
                AVVideoProfileLevelKey: AVVideoProfileLevelH264HighAutoLevel,
            ],
        ])
        input.expectsMediaDataInRealTime = true
        super.init()
        guard writer.canAdd(input) else { throw CaptureFailure(code: tmeeErrOther, message: "cannot add video input") }
        writer.add(input)
    }

    var status: Int32 {
        statusLock.lock()
        defer { statusLock.unlock() }
        return statusCode
    }

    /// Records the first failure only.
    private func fail(_ code: Int32, _ message: String) {
        statusLock.lock()
        let first = statusCode == tmeeOK
        if first { statusCode = code }
        statusLock.unlock()
        if first { NSLog("TmeeKit video: %@", message) }
    }

    func start() throws {
        guard writer.startWriting() else {
            throw CaptureFailure(code: tmeeErrOther, message: "startWriting: \(String(describing: writer.error))")
        }
        let cfg = SCStreamConfiguration()
        cfg.width = width
        cfg.height = height
        cfg.minimumFrameInterval = CMTime(value: 1, timescale: framesPerSecond)
        cfg.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        cfg.showsCursor = true
        cfg.capturesAudio = false
        cfg.queueDepth = 6
        let stream = SCStream(filter: filter, configuration: cfg, delegate: self)
        self.stream = stream
        do {
            try stream.addStreamOutput(self, type: .screen, sampleHandlerQueue: queue)
        } catch {
            throw CaptureFailure(code: tmeeErrOther, message: "addStreamOutput: \(error)")
        }
        let started: Error?? = waitFor(10) { done in stream.startCapture { done($0) } }
        guard let started else { throw CaptureFailure(code: tmeeErrOther, message: "startCapture timed out") }
        if let err = started {
            let code = isPermissionError(err) ? tmeeErrPermission : tmeeErrOther
            throw CaptureFailure(code: code, message: "startCapture: \(err)")
        }
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        let code = isPermissionError(error) ? tmeeErrPermission : tmeeErrOther
        queue.async { [weak self] in self?.fail(code, "stream stopped: \(error)") }
    }

    func stream(_ stream: SCStream, didOutputSampleBuffer sb: CMSampleBuffer, of type: SCStreamOutputType) {
        guard type == .screen, !finished, sb.isValid, isCompleteFrame(sb) else { return }
        if writer.status == .failed {
            fail(tmeeErrOther, "writer failed: \(String(describing: writer.error))")
            return
        }
        let pts = sb.presentationTimeStamp
        if !sessionStarted {
            writer.startSession(atSourceTime: pts)
            sessionStarted = true
        }
        guard input.isReadyForMoreMediaData else { return } // encoder busy: drop this frame
        if input.append(sb) {
            lastPTS = pts
        } else {
            fail(tmeeErrOther, "append failed: \(String(describing: writer.error))")
        }
    }

    /// Idle and blank frames carry no new image.
    private func isCompleteFrame(_ sb: CMSampleBuffer) -> Bool {
        guard let atts = CMSampleBufferGetSampleAttachmentsArray(sb, createIfNecessary: false) as? [[SCStreamFrameInfo: Any]],
              let raw = atts.first?[.status] as? Int,
              let status = SCFrameStatus(rawValue: raw) else { return false }
        return status == .complete
    }

    /// Safe on a partially started capture.
    func stop() {
        if let stream {
            _ = waitFor(5) { done in stream.stopCapture { _ in done(()) } }
            try? stream.removeStreamOutput(self, type: .screen)
            self.stream = nil
        }
        // Drain callbacks; none touches the writer afterwards.
        let (started, last): (Bool, CMTime) = queue.sync {
            finished = true
            return (sessionStarted, lastPTS)
        }
        guard writer.status == .writing else { return }
        guard started else {
            writer.cancelWriting()
            return
        }
        input.markAsFinished()
        // SCK only delivers frames when the screen changes: extend the last frame up to now, unless
        // the stream died earlier (then the video ends at its last frame).
        let now = CMClockGetTime(CMClockGetHostTimeClock())
        let extend = status == tmeeOK && last.isValid && now > last
        writer.endSession(atSourceTime: extend ? now : last)
        _ = waitFor(10) { done in writer.finishWriting { done(()) } }
        if writer.status != .completed {
            NSLog("TmeeKit video: finishWriting: %@", String(describing: writer.error))
        }
    }
}

private func makeFilter(kind: UInt8, id: UInt32) throws -> SCContentFilter {
    if !CGPreflightScreenCaptureAccess() {
        throw CaptureFailure(code: tmeeErrPermission, message: "Screen Recording permission not granted")
    }
    let content: SCShareableContent
    switch shareableContent(timeout: 5) {
    case .success(let c): content = c
    case .failure(let f): throw f
    }
    switch kind {
    case targetDisplay:
        guard let display = content.displays.first(where: { $0.displayID == id }) else {
            throw CaptureFailure(code: tmeeErrDevice, message: "no display \(id)")
        }
        // Tmee's own windows (status menu, library) never appear in the recording.
        let own = content.applications.filter { $0.processID == getpid() }
        return SCContentFilter(display: display, excludingApplications: own, exceptingWindows: [])
    case targetWindow:
        guard let window = content.windows.first(where: { $0.windowID == id }) else {
            throw CaptureFailure(code: tmeeErrDevice, message: "no window \(id)")
        }
        return SCContentFilter(desktopIndependentWindow: window)
    default:
        throw CaptureFailure(code: tmeeErrOther, message: "unknown target kind \(kind)")
    }
}

@_cdecl("tmee_video_start")
public func tmeeVideoStart(_ kind: UInt8, _ id: UInt32, _ outPath: UnsafePointer<CChar>?,
                           _ err: UnsafeMutablePointer<Int32>?) -> UnsafeMutableRawPointer? {
    guard let outPath else {
        err?.pointee = tmeeErrOther
        return nil
    }
    let url = URL(fileURLWithPath: String(cString: outPath))
    do {
        let cap = try VideoCapture(filter: makeFilter(kind: kind, id: id), url: url)
        do {
            try cap.start()
        } catch {
            cap.stop()
            throw error
        }
        err?.pointee = tmeeOK
        return CaptureRegistry.insert(cap)
    } catch let f as CaptureFailure {
        NSLog("TmeeKit video: %@", f.message)
        err?.pointee = f.code
    } catch {
        err?.pointee = tmeeErrOther
    }
    return nil
}

@_cdecl("tmee_video_status")
public func tmeeVideoStatus(_ handle: UnsafeMutableRawPointer?) -> Int32 {
    guard let cap = CaptureRegistry.get(handle) as? VideoCapture else { return tmeeErrOther }
    return cap.status
}
