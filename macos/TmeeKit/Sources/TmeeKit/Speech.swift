// On-device speech recognition with SpeechAnalyzer + SpeechTranscriber: locale list, asset
// installation, live streams fed with pushed PCM, and whole-file transcription.
// The blocking entry points wait on a semaphore for a Task, so they must never run on the main
// thread (or inside Swift concurrency).

import AVFoundation
import CoreMedia
import Foundation
import Speech

/// Mirrors `tmee_progress_cb` in tmeekit.h.
public typealias TmeeProgressCallback = @convention(c) (UnsafeMutableRawPointer?, Double) -> Void

/// Mirrors `tmee_stt_cb` in tmeekit.h.
public typealias TmeeSttCallback = @convention(c) (
    UnsafeMutableRawPointer?, Bool, UnsafePointer<CChar>?, Double, Double
) -> Void

/// Longest `tmee_stt_finish` waits for the last results.
private let finishTimeout: DispatchTimeInterval = .seconds(10)

/// Converted buffers a stream queues for the analyzer before dropping the oldest: 5 s of 10 ms
/// pushes, ~40 s of 4096-frame pushes, under 1.5 MB either way. Only reached when the analyzer
/// falls far behind; a dead analyzer stops the pushes instead (see `SttSink.fail`).
private let maxQueuedBuffers = 500

// MARK: - Helpers

/// Runs `body` on the Swift concurrency pool and blocks the calling thread until it returns, or
/// until `timeout` passes (then nil; the task keeps running). Never call it on the main thread.
private func blocking<T>(timeout: DispatchTime = .distantFuture, _ body: @escaping () async -> T) -> T? {
    let box = ResultBox<T>()
    let done = DispatchSemaphore(value: 0)
    Task.detached {
        box.value = await body()
        done.signal()
    }
    guard done.wait(timeout: timeout) == .success else { return nil }
    return box.value
}

private final class ResultBox<T>: @unchecked Sendable {
    var value: T?
}

/// Serializes calls into a C callback and stops them for good on `close()`, which waits for an
/// in-flight call, so once it returns Rust may free `ctx`.
private final class GuardedCallback: @unchecked Sendable {
    private let lock = NSLock()
    private var open = true

    func call(_ body: () -> Void) {
        lock.lock()
        defer { lock.unlock() }
        if open { body() }
    }

    func close() {
        lock.lock()
        open = false
        lock.unlock()
    }
}

/// Delivers transcriber results to a `tmee_stt_cb`.
private final class SttSink: @unchecked Sendable {
    private let cb: TmeeSttCallback
    private let ctx: UnsafeMutableRawPointer?
    private let guarded = GuardedCallback()
    private let failLock = NSLock()
    private var failedFlag = false

    init(cb: TmeeSttCallback, ctx: UnsafeMutableRawPointer?) {
        self.cb = cb
        self.ctx = ctx
    }

    func deliver(_ r: SpeechTranscriber.Result) {
        let text = String(r.text.characters)
        let start = r.range.start.seconds
        let end = r.range.end.seconds
        guarded.call {
            text.withCString { cb(ctx, r.isFinal, $0, start.isFinite ? start : 0, end.isFinite ? end : 0) }
        }
    }

    /// Whether the results ended with an error (the analyzer is dead).
    var failed: Bool {
        failLock.lock()
        defer { failLock.unlock() }
        return failedFlag
    }

    /// The analyzer died: tells Rust once with a NULL `text`, then closes.
    func fail() {
        failLock.lock()
        failedFlag = true
        failLock.unlock()
        guarded.call { cb(ctx, false, nil, 0, 0) }
        guarded.close()
    }

    func close() { guarded.close() }
}

private struct SpeechFailure: Error {
    let code: Int32
    let message: String
}

private func bcp47(_ locale: Locale) -> String { locale.identifier(.bcp47) }

/// The supported locale equivalent to `id`; throws UNSUPPORTED naming `id` otherwise.
private func supportedLocale(_ id: String) async throws -> Locale {
    guard let locale = await SpeechTranscriber.supportedLocale(equivalentTo: Locale(identifier: id)) else {
        throw SpeechFailure(code: tmeeErrUnsupported, message: "speech recognition does not support \(id)")
    }
    return locale
}

private func makeTranscriber(_ locale: Locale, live: Bool) -> SpeechTranscriber {
    SpeechTranscriber(locale: locale, transcriptionOptions: [],
                      reportingOptions: live ? [.volatileResults, .fastResults] : [],
                      attributeOptions: [.audioTimeRange])
}

/// Throws NOT_INSTALLED when the transcriber's assets are not on this Mac. AssetInventory reports
/// assets that are on disk as only `.supported` until this process reserves their locale, which
/// `assetInstallationRequest` does (returning nil when nothing needs downloading); it never
/// downloads by itself.
private func requireInstalled(_ t: SpeechTranscriber, _ id: String) async throws {
    if await AssetInventory.status(forModules: [t]) == .installed { return }
    let request = try await AssetInventory.assetInstallationRequest(supporting: [t])
    guard request == nil, await AssetInventory.status(forModules: [t]) == .installed else {
        throw SpeechFailure(code: tmeeErrNotInstalled, message: "speech model for \(id) is not installed")
    }
}

private func failureCode(_ error: Error, _ what: String) -> Int32 {
    if let f = error as? SpeechFailure {
        NSLog("TmeeKit speech: %@", f.message)
        return f.code
    }
    NSLog("TmeeKit speech: %@ failed: %@", what, "\(error)")
    return tmeeErrOther
}

// MARK: - Locales

@_cdecl("tmee_stt_locales")
public func tmeeSttLocales() -> UnsafeMutablePointer<CChar>? {
    let list = blocking { () async -> [[String: String]] in
        let installed = Set(await SpeechTranscriber.installedLocales.map(bcp47))
        let english = Locale(identifier: "en_US")
        return await SpeechTranscriber.supportedLocales.map { locale in
            let id = bcp47(locale)
            return [
                "id": id,
                "name": english.localizedString(forIdentifier: id) ?? id,
                "status": installed.contains(id) ? "installed" : "downloadable",
            ]
        }.sorted { $0["id"]! < $1["id"]! }
    } ?? []
    guard let data = try? JSONSerialization.data(withJSONObject: list),
          let json = String(data: data, encoding: .utf8) else { return strdup("[]") }
    return strdup(json)
}

// MARK: - Install

@_cdecl("tmee_stt_install")
public func tmeeSttInstall(_ locale: UnsafePointer<CChar>?, _ cb: TmeeProgressCallback?,
                           _ ctx: UnsafeMutableRawPointer?) -> Int32 {
    guard let locale else { return tmeeErrOther }
    let id = String(cString: locale)
    let guarded = GuardedCallback()
    // Monotonic: KVO can report out of order; nothing follows the final 1.0. Only read and
    // written inside `guarded.call`, which serializes.
    let progress = ResultBox<Double>()
    let report = { (fraction: Double) in
        guarded.call {
            let last = progress.value ?? -1
            let value = min(max(fraction, last, 0), 1)
            guard last < 1, value > last else { return }
            progress.value = value
            cb?(ctx, value)
        }
    }
    let code = blocking { () async -> Int32 in
        do {
            let transcriber = makeTranscriber(try await supportedLocale(id), live: true)
            if let request = try await AssetInventory.assetInstallationRequest(supporting: [transcriber]) {
                let observation = request.progress.observe(\.fractionCompleted) { p, _ in report(p.fractionCompleted) }
                defer { observation.invalidate() }
                try await request.downloadAndInstall()
            }
            try await requireInstalled(transcriber, id)
            report(1)
            return tmeeOK
        } catch {
            return failureCode(error, "installing speech assets for \(id)")
        }
    } ?? tmeeErrOther
    guarded.close()
    return code
}

// MARK: - Live stream

private final class SpeechStream: @unchecked Sendable {
    private let sink: SttSink
    private let analyzer: SpeechAnalyzer
    private let input: AsyncStream<AnalyzerInput>.Continuation
    private let results: Task<Void, Never>
    private let inputFormat: AVAudioFormat
    private let converter: AVAudioConverter
    /// Guards `converter`, `finished` and `dropping`.
    private let pushLock = NSLock()
    private var finished = false
    /// The queue is full and the oldest buffers are being dropped (logged once per episode).
    private var dropping = false

    private init(sink: SttSink, analyzer: SpeechAnalyzer, input: AsyncStream<AnalyzerInput>.Continuation,
                 results: Task<Void, Never>, inputFormat: AVAudioFormat, converter: AVAudioConverter) {
        self.sink = sink
        self.analyzer = analyzer
        self.input = input
        self.results = results
        self.inputFormat = inputFormat
        self.converter = converter
    }

    static func start(locale id: String, sampleRate: UInt32, channels: UInt32, sink: SttSink) async throws -> SpeechStream {
        guard sampleRate > 0, channels > 0,
              let inputFormat = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: Double(sampleRate),
                                              channels: AVAudioChannelCount(channels), interleaved: true) else {
            throw SpeechFailure(code: tmeeErrOther, message: "bad input format \(sampleRate) Hz x \(channels)")
        }
        let transcriber = makeTranscriber(try await supportedLocale(id), live: true)
        try await requireInstalled(transcriber, id)
        guard let format = await SpeechAnalyzer.bestAvailableAudioFormat(compatibleWith: [transcriber]),
              let converter = AVAudioConverter(from: inputFormat, to: format) else {
            throw SpeechFailure(code: tmeeErrOther, message: "no audio format for \(id)")
        }
        converter.downmix = channels > 1
        let results = Task {
            do {
                for try await r in transcriber.results { sink.deliver(r) }
            } catch {
                NSLog("TmeeKit speech: results for %@ failed: %@", id, "\(error)")
                sink.fail()
            }
        }
        let analyzer = SpeechAnalyzer(modules: [transcriber])
        let (stream, input) = AsyncStream<AnalyzerInput>.makeStream(bufferingPolicy: .bufferingNewest(maxQueuedBuffers))
        do {
            try await analyzer.start(inputSequence: stream)
        } catch {
            results.cancel()
            throw error
        }
        return SpeechStream(sink: sink, analyzer: analyzer, input: input, results: results,
                            inputFormat: inputFormat, converter: converter)
    }

    /// Copies, converts and enqueues the samples; never waits for the analyzer. No-op once the
    /// analyzer died.
    func push(_ samples: UnsafePointer<Float>, frames: UInt32) {
        pushLock.lock()
        defer { pushLock.unlock() }
        guard !finished, !sink.failed, frames > 0,
              let buf = AVAudioPCMBuffer(pcmFormat: inputFormat, frameCapacity: frames),
              let dst = buf.floatChannelData?[0] else { return }
        dst.update(from: samples, count: Int(frames * inputFormat.channelCount))
        buf.frameLength = frames
        var fed = false
        convertAndYield(frames: frames) { inputStatus in
            if fed {
                inputStatus.pointee = .noDataNow
                return nil
            }
            fed = true
            inputStatus.pointee = .haveData
            return buf
        }
    }

    /// Under `pushLock`. Runs the converter once with `next` as its input block and enqueues the output.
    private func convertAndYield(frames: UInt32,
                                 _ next: (UnsafeMutablePointer<AVAudioConverterInputStatus>) -> AVAudioBuffer?) {
        let ratio = converter.outputFormat.sampleRate / inputFormat.sampleRate
        let capacity = AVAudioFrameCount((Double(frames) * ratio).rounded(.up)) + 64
        guard let out = AVAudioPCMBuffer(pcmFormat: converter.outputFormat, frameCapacity: capacity) else { return }
        var error: NSError?
        let status = converter.convert(to: out, error: &error) { _, inputStatus in next(inputStatus) }
        guard status != .error, out.frameLength > 0 else { return }
        if case .dropped = input.yield(AnalyzerInput(buffer: out)) {
            if !dropping { NSLog("TmeeKit speech: analyzer is falling behind, dropping the oldest audio") }
            dropping = true
        } else {
            dropping = false
        }
    }

    /// Ends input, waits (at most `finishTimeout`) for the remaining finals, then closes the sink.
    func finish() -> Int32 {
        pushLock.lock()
        if !finished, !sink.failed {
            // Flush the samples the converter still holds.
            convertAndYield(frames: 4096) { inputStatus in
                inputStatus.pointee = .endOfStream
                return nil
            }
        }
        finished = true
        pushLock.unlock()
        input.finish()
        let analyzer = analyzer
        let results = results
        let code = blocking(timeout: .now() + finishTimeout) { () async -> Int32 in
            do {
                try await analyzer.finalizeAndFinishThroughEndOfInput()
                await results.value
                return tmeeOK
            } catch {
                return failureCode(error, "finishing a stream")
            }
        }
        sink.close()
        if code == nil {
            NSLog("TmeeKit speech: stream did not finish within the timeout")
            results.cancel()
            Task { await analyzer.cancelAndFinishNow() }
        }
        return sink.failed ? tmeeErrOther : code ?? tmeeErrOther
    }
}

/// Live streams by handle; like CaptureRegistry, ids are never reused.
private enum SpeechRegistry {
    private static let lock = NSLock()
    nonisolated(unsafe) private static var next: UInt = 1
    nonisolated(unsafe) private static var live: [UInt: SpeechStream] = [:]

    static func insert(_ s: SpeechStream) -> UnsafeMutableRawPointer? {
        lock.lock()
        defer { lock.unlock() }
        let id = next
        next += 1
        live[id] = s
        return UnsafeMutableRawPointer(bitPattern: id)
    }

    static func get(_ h: UnsafeMutableRawPointer?) -> SpeechStream? {
        guard let h else { return nil }
        lock.lock()
        defer { lock.unlock() }
        return live[UInt(bitPattern: h)]
    }

    static func remove(_ h: UnsafeMutableRawPointer?) -> SpeechStream? {
        guard let h else { return nil }
        lock.lock()
        defer { lock.unlock() }
        return live.removeValue(forKey: UInt(bitPattern: h))
    }
}

@_cdecl("tmee_stt_start")
public func tmeeSttStart(_ locale: UnsafePointer<CChar>?, _ sampleRate: UInt32, _ channels: UInt32,
                         _ cb: TmeeSttCallback?, _ ctx: UnsafeMutableRawPointer?,
                         _ err: UnsafeMutablePointer<Int32>?) -> UnsafeMutableRawPointer? {
    guard let locale, let cb else {
        err?.pointee = tmeeErrOther
        return nil
    }
    let id = String(cString: locale)
    let sink = SttSink(cb: cb, ctx: ctx)
    let result = blocking { () async -> Result<SpeechStream, Error> in
        do {
            return .success(try await SpeechStream.start(locale: id, sampleRate: sampleRate, channels: channels, sink: sink))
        } catch {
            return .failure(error)
        }
    }
    switch result {
    case .success(let stream):
        err?.pointee = tmeeOK
        return SpeechRegistry.insert(stream)
    case .failure(let error):
        sink.close()
        err?.pointee = failureCode(error, "starting a stream for \(id)")
    case nil:
        sink.close()
        err?.pointee = tmeeErrOther
    }
    return nil
}

@_cdecl("tmee_stt_push")
public func tmeeSttPush(_ handle: UnsafeMutableRawPointer?, _ interleaved: UnsafePointer<Float>?, _ frames: UInt32) {
    guard let interleaved else { return }
    SpeechRegistry.get(handle)?.push(interleaved, frames: frames)
}

@_cdecl("tmee_stt_finish")
public func tmeeSttFinish(_ handle: UnsafeMutableRawPointer?) -> Int32 {
    SpeechRegistry.remove(handle)?.finish() ?? tmeeErrOther
}

// MARK: - File

@_cdecl("tmee_stt_transcribe_file")
public func tmeeSttTranscribeFile(_ path: UnsafePointer<CChar>?, _ locale: UnsafePointer<CChar>?,
                                  _ cb: TmeeSttCallback?, _ ctx: UnsafeMutableRawPointer?) -> Int32 {
    guard let path, let locale, let cb else { return tmeeErrOther }
    let url = URL(fileURLWithPath: String(cString: path))
    let id = String(cString: locale)
    let sink = SttSink(cb: cb, ctx: ctx)
    let code = blocking { () async -> Int32 in
        do {
            let transcriber = makeTranscriber(try await supportedLocale(id), live: false)
            try await requireInstalled(transcriber, id)
            let file = try AVAudioFile(forReading: url)
            let results = Task {
                for try await r in transcriber.results where r.isFinal { sink.deliver(r) }
            }
            let analyzer = SpeechAnalyzer(modules: [transcriber])
            do {
                try await analyzer.start(inputAudioFile: file, finishAfterFile: true)
            } catch {
                results.cancel()
                throw error
            }
            try await results.value
            return tmeeOK
        } catch {
            return failureCode(error, "transcribing \(url.lastPathComponent)")
        }
    } ?? tmeeErrOther
    sink.close()
    return code
}
