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

/// Converted buffers a stream queues for the analyzer before dropping the oldest: 30 s of 10 ms
/// pushes, ~4 min of 4096-frame pushes, under 10 MB either way. The first recording in a language
/// can wait more than 5 s for its model to load, and its first words must still be there then. A
/// dead analyzer stops the pushes instead (see `SttSink.fail`).
private let maxQueuedBuffers = 3000

// MARK: - Helpers

/// Runs `body` on the Swift concurrency pool and blocks the calling thread until it returns, or
/// until `timeout` passes (then nil; the task keeps running). Never call it on the main thread.
func blocking<T>(timeout: DispatchTime = .distantFuture, _ body: @escaping () async -> T) -> T? {
    let box = ResultBox<T>()
    let done = DispatchSemaphore(value: 0)
    Task.detached {
        box.value = await body()
        done.signal()
    }
    guard done.wait(timeout: timeout) == .success else { return nil }
    return box.value
}

final class ResultBox<T>: @unchecked Sendable {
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

private let localesInUse = LocalesInUse()

/// An app may reserve only `AssetInventory.maximumReservedLocales` locales, and nothing else ever
/// gives one back: when they are used up, releases one that nothing is using.
private func makeRoom(for locale: Locale) async {
    let reserved = await AssetInventory.reservedLocales
    let release = localeToRelease(for: bcp47(locale), reserved: reserved.map(bcp47), inUse: localesInUse.ids,
                                  limit: AssetInventory.maximumReservedLocales)
    guard let release, let old = reserved.first(where: { bcp47($0) == release }) else { return }
    NSLog("TmeeKit speech: releasing the reserved locale %@ to make room for %@", release, bcp47(locale))
    await AssetInventory.release(reservedLocale: old)
}

/// Throws NOT_INSTALLED when the transcriber's assets are not on this Mac. AssetInventory reports
/// assets that are on disk as only `.supported` until this process reserves their locale, which
/// `assetInstallationRequest` does (returning nil when nothing needs downloading); it never
/// downloads by itself.
private func requireInstalled(_ t: SpeechTranscriber, _ locale: Locale) async throws {
    if await AssetInventory.status(forModules: [t]) == .installed { return }
    await makeRoom(for: locale)
    let request = try await AssetInventory.assetInstallationRequest(supporting: [t])
    guard request == nil, await AssetInventory.status(forModules: [t]) == .installed else {
        throw SpeechFailure(code: tmeeErrNotInstalled, message: "speech model for \(bcp47(locale)) is not installed")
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
            let locale = try await supportedLocale(id)
            localesInUse.begin(bcp47(locale))
            defer { localesInUse.end(bcp47(locale)) }
            let transcriber = makeTranscriber(locale, live: true)
            await makeRoom(for: locale)
            if let request = try await AssetInventory.assetInstallationRequest(supporting: [transcriber]) {
                // Something is missing. The first real progress may take long on a slow network.
                report(0)
                let observation = request.progress.observe(\.fractionCompleted) { p, _ in report(p.fractionCompleted) }
                defer { observation.invalidate() }
                try await request.downloadAndInstall()
            }
            try await requireInstalled(transcriber, locale)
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
    /// In `localesInUse` until `finish`.
    private let localeId: String
    private let sink: SttSink
    private let analyzer: SpeechAnalyzer
    private let input: AsyncStream<AnalyzerInput>.Continuation
    private let results: Task<Void, Never>
    private let inputFormat: AVAudioFormat
    private let converter: AVAudioConverter
    /// Guards `converter`, `position`, `finished` and `dropping`.
    private let pushLock = NSLock()
    /// Where the next converted buffer starts, in frames of the converter's output. Counts every
    /// pushed frame, also those that never reach the analyzer: each buffer carries its start time,
    /// so a dropped one leaves a gap instead of moving all later results earlier.
    private var position: Int64 = 0
    private var finished = false
    /// The queue is full and the oldest buffers are being dropped (logged once per episode).
    private var dropping = false

    private init(localeId: String, sink: SttSink, analyzer: SpeechAnalyzer, input: AsyncStream<AnalyzerInput>.Continuation,
                 results: Task<Void, Never>, inputFormat: AVAudioFormat, converter: AVAudioConverter) {
        self.localeId = localeId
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
        let locale = try await supportedLocale(id)
        let localeId = bcp47(locale)
        localesInUse.begin(localeId)
        var started = false
        defer { if !started { localesInUse.end(localeId) } }
        let transcriber = makeTranscriber(locale, live: true)
        try await requireInstalled(transcriber, locale)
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
        started = true
        return SpeechStream(localeId: localeId, sink: sink, analyzer: analyzer, input: input, results: results,
                            inputFormat: inputFormat, converter: converter)
    }

    /// Copies, converts and enqueues the samples; never waits for the analyzer. No-op once the
    /// analyzer died.
    func push(_ samples: UnsafePointer<Float>, frames: UInt32) {
        pushLock.lock()
        defer { pushLock.unlock() }
        guard !finished, !sink.failed, frames > 0 else { return }
        guard let buf = AVAudioPCMBuffer(pcmFormat: inputFormat, frameCapacity: frames),
              let dst = buf.floatChannelData?[0] else {
            position += outputFrames(frames)
            return
        }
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

    /// `frames` input frames, in frames of the converter's output.
    private func outputFrames(_ frames: UInt32) -> Int64 {
        Int64((Double(frames) * converter.outputFormat.sampleRate / inputFormat.sampleRate).rounded())
    }

    /// Under `pushLock`. Runs the converter once with `next` as its input block and enqueues the output.
    private func convertAndYield(frames: UInt32,
                                 _ next: @escaping (UnsafeMutablePointer<AVAudioConverterInputStatus>) -> AVAudioBuffer?) {
        let capacity = AVAudioFrameCount(outputFrames(frames)) + 64
        guard let out = AVAudioPCMBuffer(pcmFormat: converter.outputFormat, frameCapacity: capacity) else {
            position += outputFrames(frames)
            return
        }
        var error: NSError?
        let status = converter.convert(to: out, error: &error) { _, inputStatus in next(inputStatus) }
        guard status != .error else {
            position += outputFrames(frames)
            return
        }
        guard out.frameLength > 0 else { return }
        let start = CMTime(value: position, timescale: CMTimeScale(converter.outputFormat.sampleRate))
        position += Int64(out.frameLength)
        if case .dropped = input.yield(AnalyzerInput(buffer: out, bufferStartTime: start)) {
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
        localesInUse.end(localeId)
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
            let locale = try await supportedLocale(id)
            localesInUse.begin(bcp47(locale))
            defer { localesInUse.end(bcp47(locale)) }
            let transcriber = makeTranscriber(locale, live: false)
            try await requireInstalled(transcriber, locale)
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
