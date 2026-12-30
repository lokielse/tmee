// Meeting playback: the recorded tracks mixed by an AVMutableComposition and played by AVPlayer.
// AVPlayer readies its item, advances playback and completes seeks through the main queue, so the
// main thread must be running its run loop. Opening loads the files and waits for the item: it
// blocks and must never run on the main thread. The controls never wait and may run on any thread,
// main included.

import AVFoundation
import Foundation
import AppKit

/// Longest `tmee_player_open` waits for the files to load and the item to become ready.
private let openTimeout: DispatchTimeInterval = .seconds(10)

/// One open player. AVPlayer itself is safe to drive from any thread; `lock` guards the rest.
private final class Player: @unchecked Sendable {
    let player: AVPlayer
    let durationMs: Int64
    /// Hands out the pictures of the screen recording to a view that draws them itself; nil
    /// without video.
    private let videoOutput: AVPlayerItemVideoOutput?
    private let lock = NSLock()
    /// Rate `play` uses; applied at once while playing.
    private var rate: Float = 1
    /// Target of the latest seek until it completes: AVPlayer's currentTime lags behind a seek, and
    /// the UI must not see the old position in between.
    private var pendingSeekMs: Int64?
    /// Bumped per seek, so only the latest seek's completion clears `pendingSeekMs`.
    private var seekSeq: UInt64 = 0

    init(player: AVPlayer, durationMs: Int64, videoOutput: AVPlayerItemVideoOutput?) {
        self.player = player
        self.durationMs = durationMs
        self.videoOutput = videoOutput
    }

    /// The picture for where playback is now, if there is one that was not handed out before:
    /// asked again without playing or seeking in between, this is nil.
    func copyFrame() -> CVPixelBuffer? {
        guard let videoOutput else { return nil }
        let now = player.currentTime()
        guard now.isNumeric, videoOutput.hasNewPixelBuffer(forItemTime: now) else { return nil }
        return videoOutput.copyPixelBuffer(forItemTime: now, itemTimeForDisplay: nil)
    }

    var positionMs: Int64 {
        lock.lock()
        let pending = pendingSeekMs
        lock.unlock()
        if let pending { return pending }
        let t = player.currentTime()
        guard t.isNumeric else { return 0 }
        return min(max(Int64((t.seconds * 1000).rounded()), 0), durationMs)
    }

    var isPlaying: Bool { player.rate != 0 }

    func play() {
        // At the end (or past it), start over instead of doing nothing.
        if positionMs >= durationMs { seek(0) }
        lock.lock()
        let r = rate
        lock.unlock()
        player.rate = r
    }

    func pause() { player.pause() }

    func seek(_ ms: Int64) {
        let target = min(max(ms, 0), durationMs)
        lock.lock()
        seekSeq += 1
        let seq = seekSeq
        pendingSeekMs = target
        lock.unlock()
        player.seek(to: CMTime(value: target, timescale: 1000), toleranceBefore: .zero, toleranceAfter: .zero) { [weak self] _ in
            guard let self else { return }
            self.lock.lock()
            if self.seekSeq == seq { self.pendingSeekMs = nil }
            self.lock.unlock()
        }
    }

    func setRate(_ r: Float) {
        guard r.isFinite, r > 0 else { return }
        lock.lock()
        rate = r
        lock.unlock()
        if player.rate != 0 { player.rate = r }
    }

    @MainActor private var videoWindow: NSWindow?

    /// `title`: what the window is called, in the app's language.
    @MainActor func showVideo(title: String) {
        guard player.currentItem != nil else { return }
        if videoWindow == nil {
            let window = NSPanel(contentRect: NSRect(x: 0, y: 0, width: 720, height: 405),
                                  styleMask: [.titled, .closable, .resizable, .nonactivatingPanel],
                                  backing: .buffered, defer: false)
            // Keep the recording visible while the user seeks from the transcript.
            window.isFloatingPanel = true
            window.hidesOnDeactivate = true
            window.isReleasedWhenClosed = false
            let layer = AVPlayerLayer(player: player)
            layer.videoGravity = .resizeAspect
            layer.backgroundColor = NSColor.black.cgColor
            window.contentView?.layer = layer
            window.contentView?.wantsLayer = true
            window.center()
            videoWindow = window
        }
        // Also for a window that is open already: the meeting may have been renamed.
        videoWindow?.title = title
        videoWindow?.orderFront(nil)
    }

    func close() {
        DispatchQueue.main.async { [self] in
            videoWindow?.close()
            videoWindow = nil
        }
        player.pause()
        player.replaceCurrentItem(with: nil)
    }
}

/// Players by handle; like SpeechRegistry, ids are never reused.
private enum PlayerRegistry {
    private static let lock = NSLock()
    nonisolated(unsafe) private static var next: UInt = 1
    nonisolated(unsafe) private static var live: [UInt: Player] = [:]

    static func insert(_ p: Player) -> UnsafeMutableRawPointer? {
        lock.lock()
        defer { lock.unlock() }
        let id = next
        next += 1
        live[id] = p
        return UnsafeMutableRawPointer(bitPattern: id)
    }

    static func get(_ h: UnsafeMutableRawPointer?) -> Player? {
        guard let h else { return nil }
        lock.lock()
        defer { lock.unlock() }
        return live[UInt(bitPattern: h)]
    }

    static func remove(_ h: UnsafeMutableRawPointer?) -> Player? {
        guard let h else { return nil }
        lock.lock()
        defer { lock.unlock() }
        return live.removeValue(forKey: UInt(bitPattern: h))
    }
}

/// Insert the first track of each requested type at its offset (negative → 0).
private func compose(_ files: [(URL, Int64, AVMediaType)]) async throws -> AVMutableComposition {
    let composition = AVMutableComposition()
    for (url, offsetMs, type) in files {
        let asset = AVURLAsset(url: url)
        guard let source = try await asset.loadTracks(withMediaType: type).first else {
            throw CaptureFailure(code: tmeeErrOther, message: "no \(type.rawValue) track in \(url.path)")
        }
        let range = try await source.load(.timeRange)
        if type == .video {
            guard range.duration.isNumeric, range.duration.seconds > 0, try await source.load(.isPlayable) else {
                throw CaptureFailure(code: tmeeErrOther, message: "unplayable video")
            }
        }
        guard let track = composition.addMutableTrack(withMediaType: type, preferredTrackID: kCMPersistentTrackID_Invalid) else {
            throw CaptureFailure(code: tmeeErrOther, message: "cannot add a composition track")
        }
        try track.insertTimeRange(range, of: source, at: CMTime(value: max(offsetMs, 0), timescale: 1000))
    }
    return composition
}

/// Waits (blocking) until `item` is ready to play; false if it failed or `deadline` passed.
private func waitUntilReady(_ item: AVPlayerItem, deadline: DispatchTime) -> Bool {
    let settled = DispatchSemaphore(value: 0)
    let observation = item.observe(\.status, options: [.initial, .new]) { item, _ in
        if item.status != .unknown { settled.signal() }
    }
    defer { observation.invalidate() }
    guard settled.wait(timeout: deadline) == .success else { return false }
    return item.status == .readyToPlay
}

@_cdecl("tmee_player_open")
public func tmeePlayerOpen(_ paths: UnsafePointer<UnsafePointer<CChar>?>?, _ offsets: UnsafePointer<Int64>?,
                           _ n: UInt32, _ err: UnsafeMutablePointer<Int32>?) -> UnsafeMutableRawPointer? {
    tmeePlayerOpenMedia(paths, offsets, n, nil, 0, err)
}

@_cdecl("tmee_player_open_media")
public func tmeePlayerOpenMedia(_ paths: UnsafePointer<UnsafePointer<CChar>?>?, _ offsets: UnsafePointer<Int64>?,
                                _ n: UInt32, _ video: UnsafePointer<CChar>?, _ videoOffsetMs: Int64,
                                _ err: UnsafeMutablePointer<Int32>?) -> UnsafeMutableRawPointer? {
    guard let paths, let offsets, n > 0 else {
        err?.pointee = tmeeErrOther
        return nil
    }
    var files: [(URL, Int64, AVMediaType)] = []
    for i in 0..<Int(n) {
        guard let p = paths[i] else {
            err?.pointee = tmeeErrOther
            return nil
        }
        let url = URL(fileURLWithPath: String(cString: p))
        guard FileManager.default.fileExists(atPath: url.path) else {
            NSLog("TmeeKit player: missing %@", url.path)
            err?.pointee = tmeeErrOther
            return nil
        }
        files.append((url, offsets[i], .audio))
    }
    if let video {
        files.append((URL(fileURLWithPath: String(cString: video)), videoOffsetMs, .video))
    }
    let deadline = DispatchTime.now() + openTimeout
    let composed = blocking(timeout: deadline) { () async -> Result<AVMutableComposition, Error> in
        do { return .success(try await compose(files)) } catch { return .failure(error) }
    }
    let composition: AVMutableComposition
    switch composed {
    case .success(let c)?: composition = c
    case .failure(let e)?:
        NSLog("TmeeKit player: %@", "\(e)")
        err?.pointee = tmeeErrOther
        return nil
    case nil:
        NSLog("TmeeKit player: loading timed out")
        err?.pointee = tmeeErrOther
        return nil
    }
    let item = AVPlayerItem(asset: composition)
    item.audioTimePitchAlgorithm = .timeDomain // suited to speech at other rates
    var videoOutput: AVPlayerItemVideoOutput?
    if video != nil {
        // What GPUI draws: two planes, full range, backed by an IOSurface that Metal can read.
        let output = AVPlayerItemVideoOutput(pixelBufferAttributes: [
            kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
            kCVPixelBufferMetalCompatibilityKey as String: true,
        ])
        item.add(output)
        videoOutput = output
    }
    let player = AVPlayer(playerItem: item)
    player.automaticallyWaitsToMinimizeStalling = false // local files: start at once
    player.actionAtItemEnd = .pause
    guard waitUntilReady(item, deadline: deadline) else {
        NSLog("TmeeKit player: item not ready: %@", "\(item.error.map { "\($0)" } ?? "timed out")")
        err?.pointee = tmeeErrOther
        return nil
    }
    let d = composition.duration
    let durationMs = d.isNumeric ? Int64((d.seconds * 1000).rounded()) : 0
    err?.pointee = tmeeOK
    return PlayerRegistry.insert(Player(player: player, durationMs: durationMs, videoOutput: videoOutput))
}

@_cdecl("tmee_player_show_video")
public func tmeePlayerShowVideo(_ h: UnsafeMutableRawPointer?, _ title: UnsafePointer<CChar>?) {
    guard let p = PlayerRegistry.get(h) else { return }
    // Copied now: the caller's string is gone by the time the main queue runs this.
    let title = title.map { String(cString: $0) } ?? "Tmee"
    DispatchQueue.main.async { p.showVideo(title: title) }
}

@_cdecl("tmee_player_copy_frame")
public func tmeePlayerCopyFrame(_ h: UnsafeMutableRawPointer?) -> UnsafeMutableRawPointer? {
    guard let frame = PlayerRegistry.get(h)?.copyFrame() else { return nil }
    return Unmanaged.passRetained(frame).toOpaque()
}

@_cdecl("tmee_frame_info")
public func tmeeFrameInfo(_ frame: UnsafeMutableRawPointer?, _ width: UnsafeMutablePointer<UInt32>?,
                          _ height: UnsafeMutablePointer<UInt32>?, _ format: UnsafeMutablePointer<UInt32>?) {
    guard let frame else { return }
    let buffer = Unmanaged<CVPixelBuffer>.fromOpaque(frame).takeUnretainedValue()
    width?.pointee = UInt32(CVPixelBufferGetWidth(buffer))
    height?.pointee = UInt32(CVPixelBufferGetHeight(buffer))
    format?.pointee = CVPixelBufferGetPixelFormatType(buffer)
}

@_cdecl("tmee_frame_release")
public func tmeeFrameRelease(_ frame: UnsafeMutableRawPointer?) {
    guard let frame else { return }
    Unmanaged<CVPixelBuffer>.fromOpaque(frame).release()
}

@_cdecl("tmee_player_play")
public func tmeePlayerPlay(_ h: UnsafeMutableRawPointer?) {
    PlayerRegistry.get(h)?.play()
}

@_cdecl("tmee_player_pause")
public func tmeePlayerPause(_ h: UnsafeMutableRawPointer?) {
    PlayerRegistry.get(h)?.pause()
}

@_cdecl("tmee_player_seek")
public func tmeePlayerSeek(_ h: UnsafeMutableRawPointer?, _ ms: Int64) {
    PlayerRegistry.get(h)?.seek(ms)
}

@_cdecl("tmee_player_position_ms")
public func tmeePlayerPositionMs(_ h: UnsafeMutableRawPointer?) -> Int64 {
    PlayerRegistry.get(h)?.positionMs ?? 0
}

@_cdecl("tmee_player_duration_ms")
public func tmeePlayerDurationMs(_ h: UnsafeMutableRawPointer?) -> Int64 {
    PlayerRegistry.get(h)?.durationMs ?? 0
}

@_cdecl("tmee_player_is_playing")
public func tmeePlayerIsPlaying(_ h: UnsafeMutableRawPointer?) -> Bool {
    PlayerRegistry.get(h)?.isPlaying ?? false
}

@_cdecl("tmee_player_set_rate")
public func tmeePlayerSetRate(_ h: UnsafeMutableRawPointer?, _ rate: Float) {
    PlayerRegistry.get(h)?.setRate(rate)
}

@_cdecl("tmee_player_close")
public func tmeePlayerClose(_ h: UnsafeMutableRawPointer?) {
    PlayerRegistry.remove(h)?.close()
}
