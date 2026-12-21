// System audio capture (Core Audio process tap) plus the pieces shared with Mic.swift:
// callback sink, fixed-format converter, host-time conversion and the handle registry.

import AVFoundation
import CoreAudio
import Darwin
import Foundation

/// Mirrors `tmee_audio_cb` in tmeekit.h.
public typealias TmeeAudioCallback = @convention(c) (
    UnsafeMutableRawPointer?, UInt64, UnsafePointer<Float>?, UInt32, UInt32, UInt32
) -> Void

// Error codes shared with tmeekit.h.
let tmeeOK: Int32 = 0
let tmeeErrPermission: Int32 = 1
let tmeeErrDevice: Int32 = 2
let tmeeErrOther: Int32 = 3
let tmeeErrUnsupported: Int32 = 4
let tmeeErrNotInstalled: Int32 = 5
let tmeeErrUnavailable: Int32 = 6

struct CaptureFailure: Error {
    let code: Int32
    let message: String
}

/// Anything `tmee_capture_stop` can stop.
protocol TmeeCapture: AnyObject {
    /// Stops audio, guarantees no further callback, releases OS resources. Called once.
    func stop()
}

// MARK: - Host time

private let timebase: mach_timebase_info_data_t = {
    var tb = mach_timebase_info_data_t()
    mach_timebase_info(&tb)
    return tb
}()

/// Mach host ticks to nanoseconds (the CLOCK_UPTIME_RAW timeline).
func hostTicksToNanos(_ ticks: UInt64) -> UInt64 {
    if timebase.numer == timebase.denom { return ticks }
    let wide = ticks.multipliedFullWidth(by: UInt64(timebase.numer))
    return UInt64(timebase.denom).dividingFullWidth(wide).quotient
}

// MARK: - Callback sink

/// Delivers converted audio to the Rust callback until closed. `close()` waits for an in-flight
/// delivery, so once it returns the callback is never invoked again and Rust may free `ctx`.
final class CallbackSink {
    private let cb: TmeeAudioCallback
    private let ctx: UnsafeMutableRawPointer?
    private let lock = NSLock()
    private var open = true

    init(cb: TmeeAudioCallback, ctx: UnsafeMutableRawPointer?) {
        self.cb = cb
        self.ctx = ctx
    }

    /// `buffer` must be float32 interleaved (the converter's output format).
    func deliver(_ buffer: AVAudioPCMBuffer, hostTimeNs: UInt64) {
        guard buffer.frameLength > 0, let data = buffer.floatChannelData?[0] else { return }
        let fmt = buffer.format
        lock.lock()
        defer { lock.unlock() }
        guard open else { return }
        cb(ctx, hostTimeNs, UnsafePointer(data), buffer.frameLength, fmt.channelCount, UInt32(fmt.sampleRate))
    }

    func close() {
        lock.lock()
        open = false
        lock.unlock()
    }
}

// MARK: - Fixed-format converter

/// Converts whatever a device or tap delivers (any rate, channel count, interleaving) to float32
/// interleaved at a fixed rate and channel count. Not thread-safe: use from one serial context.
final class FixedFormatConverter {
    let outFormat: AVAudioFormat
    private let downmix: Bool
    private var inFormat: AVAudioFormat?
    private var converter: AVAudioConverter?

    init?(sampleRate: Double, channels: AVAudioChannelCount, downmix: Bool) {
        guard let f = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: sampleRate,
                                    channels: channels, interleaved: true) else { return nil }
        outFormat = f
        self.downmix = downmix
    }

    func convert(_ input: AVAudioPCMBuffer) -> AVAudioPCMBuffer? {
        guard input.frameLength > 0 else { return nil }
        if inFormat != input.format || converter == nil {
            guard let c = AVAudioConverter(from: input.format, to: outFormat) else { return nil }
            c.downmix = downmix
            converter = c
            inFormat = input.format
        }
        guard let converter else { return nil }
        let ratio = outFormat.sampleRate / input.format.sampleRate
        let capacity = AVAudioFrameCount((Double(input.frameLength) * ratio).rounded(.up)) + 64
        guard let out = AVAudioPCMBuffer(pcmFormat: outFormat, frameCapacity: capacity) else { return nil }
        var fed = false
        var error: NSError?
        let status = converter.convert(to: out, error: &error) { _, inputStatus in
            if fed {
                inputStatus.pointee = .noDataNow
                return nil
            }
            fed = true
            inputStatus.pointee = .haveData
            return input
        }
        guard status != .error, out.frameLength > 0 else { return nil }
        return out
    }
}

// MARK: - Handle registry

/// Handles are opaque never-reused integers, so stopping a handle twice (or a stale one) is a
/// harmless no-op instead of a use-after-free.
enum CaptureRegistry {
    private static let lock = NSLock()
    nonisolated(unsafe) private static var next: UInt = 1
    nonisolated(unsafe) private static var live: [UInt: TmeeCapture] = [:]

    static func insert(_ c: TmeeCapture) -> UnsafeMutableRawPointer? {
        lock.lock()
        defer { lock.unlock() }
        let id = next
        next += 1
        live[id] = c
        return UnsafeMutableRawPointer(bitPattern: id)
    }

    /// The live capture for `h` without removing it; nil once stopped.
    static func get(_ h: UnsafeMutableRawPointer?) -> TmeeCapture? {
        guard let h else { return nil }
        lock.lock()
        defer { lock.unlock() }
        return live[UInt(bitPattern: h)]
    }

    static func remove(_ h: UnsafeMutableRawPointer?) -> TmeeCapture? {
        guard let h else { return nil }
        lock.lock()
        defer { lock.unlock() }
        return live.removeValue(forKey: UInt(bitPattern: h))
    }
}

@_cdecl("tmee_capture_stop")
public func tmeeCaptureStop(_ handle: UnsafeMutableRawPointer?) {
    CaptureRegistry.remove(handle)?.stop()
}

// MARK: - Core Audio helpers

func globalAddress(_ selector: AudioObjectPropertySelector,
                   scope: AudioObjectPropertyScope = kAudioObjectPropertyScopeGlobal) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress(mSelector: selector, mScope: scope, mElement: kAudioObjectPropertyElementMain)
}

/// AudioObjectID of this process, or nil when Core Audio has no object for it yet.
private func ownProcessObject() -> AudioObjectID? {
    var pid = getpid()
    var obj = AudioObjectID(kAudioObjectUnknown)
    var size = UInt32(MemoryLayout<AudioObjectID>.size)
    var addr = globalAddress(kAudioHardwarePropertyTranslatePIDToProcessObject)
    let st = AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &addr,
                                        UInt32(MemoryLayout<pid_t>.size), &pid, &size, &obj)
    return st == noErr && obj != kAudioObjectUnknown ? obj : nil
}

private func readTapFormat(_ tap: AudioObjectID) -> AVAudioFormat? {
    var asbd = AudioStreamBasicDescription()
    var size = UInt32(MemoryLayout<AudioStreamBasicDescription>.size)
    var addr = globalAddress(kAudioTapPropertyFormat)
    guard AudioObjectGetPropertyData(tap, &addr, 0, nil, &size, &asbd) == noErr else { return nil }
    return AVAudioFormat(streamDescription: &asbd)
}

// MARK: - System audio

/// Global stereo process tap (excluding this process) read through a private tap-only aggregate.
final class SystemAudioCapture: TmeeCapture {
    private let sink: CallbackSink
    private let converter: FixedFormatConverter
    private let queue = DispatchQueue(label: "io.github.lokielse.tmee.system-audio")
    private var tapID = AudioObjectID(kAudioObjectUnknown)
    private var aggregateID = AudioObjectID(kAudioObjectUnknown)
    private var procID: AudioDeviceIOProcID?
    private var formatListener: AudioObjectPropertyListenerBlock?
    /// Current tap format; only touched on `queue` once started.
    private var tapFormat: AVAudioFormat?

    init(sink: CallbackSink) throws {
        self.sink = sink
        guard let conv = FixedFormatConverter(sampleRate: 48_000, channels: 2, downmix: true) else {
            throw CaptureFailure(code: tmeeErrOther, message: "output format")
        }
        converter = conv
    }

    func start() throws {
        let exclude = ownProcessObject().map { [$0] } ?? []
        let desc = CATapDescription(stereoGlobalTapButExcludeProcesses: exclude)
        desc.uuid = UUID()
        desc.isPrivate = true
        desc.muteBehavior = .unmuted
        var st = AudioHardwareCreateProcessTap(desc, &tapID)
        guard st == noErr else {
            throw CaptureFailure(code: tmeeErrOther, message: "AudioHardwareCreateProcessTap: \(st)")
        }
        guard let fmt = readTapFormat(tapID) else {
            throw CaptureFailure(code: tmeeErrOther, message: "tap format")
        }
        tapFormat = fmt

        // Tap-only aggregate: no sub-device list and no main sub-device (spike result 2).
        let agg: [String: Any] = [
            kAudioAggregateDeviceNameKey: "Tmee System Audio",
            kAudioAggregateDeviceUIDKey: "io.github.lokielse.tmee.tap.\(UUID().uuidString)",
            kAudioAggregateDeviceIsPrivateKey: true,
            kAudioAggregateDeviceTapAutoStartKey: true,
            kAudioAggregateDeviceTapListKey: [
                [kAudioSubTapDriftCompensationKey: true, kAudioSubTapUIDKey: desc.uuid.uuidString],
            ],
        ]
        st = AudioHardwareCreateAggregateDevice(agg as CFDictionary, &aggregateID)
        guard st == noErr else {
            throw CaptureFailure(code: tmeeErrOther, message: "AudioHardwareCreateAggregateDevice: \(st)")
        }

        // The tap format follows the output device (e.g. a Bluetooth headset switching to HFP).
        let listener: AudioObjectPropertyListenerBlock = { [weak self] _, _ in
            guard let self, let f = readTapFormat(self.tapID) else { return }
            self.tapFormat = f
        }
        var faddr = globalAddress(kAudioTapPropertyFormat)
        if AudioObjectAddPropertyListenerBlock(tapID, &faddr, queue, listener) == noErr {
            formatListener = listener
        }

        st = AudioDeviceCreateIOProcIDWithBlock(&procID, aggregateID, queue) { [weak self] _, inData, inTime, _, _ in
            self?.process(inData, inTime)
        }
        guard st == noErr else {
            throw CaptureFailure(code: tmeeErrOther, message: "AudioDeviceCreateIOProcIDWithBlock: \(st)")
        }
        st = AudioDeviceStart(aggregateID, procID)
        guard st == noErr else {
            throw CaptureFailure(code: tmeeErrOther, message: "AudioDeviceStart: \(st)")
        }
    }

    /// Runs on `queue` (not the realtime IO thread).
    private func process(_ inData: UnsafePointer<AudioBufferList>, _ inTime: UnsafePointer<AudioTimeStamp>) {
        guard let fmt = tapFormat,
              let buf = AVAudioPCMBuffer(pcmFormat: fmt, bufferListNoCopy: inData, deallocator: nil),
              let out = converter.convert(buf) else { return }
        let t = inTime.pointee
        let ticks = t.mFlags.contains(.hostTimeValid) ? t.mHostTime : mach_absolute_time()
        sink.deliver(out, hostTimeNs: hostTicksToNanos(ticks))
    }

    /// Safe on a partially started capture.
    func stop() {
        sink.close()
        if aggregateID != kAudioObjectUnknown {
            if let procID {
                AudioDeviceStop(aggregateID, procID)
                AudioDeviceDestroyIOProcID(aggregateID, procID)
            }
            AudioHardwareDestroyAggregateDevice(aggregateID)
        }
        if tapID != kAudioObjectUnknown {
            if let formatListener {
                var faddr = globalAddress(kAudioTapPropertyFormat)
                AudioObjectRemovePropertyListenerBlock(tapID, &faddr, queue, formatListener)
            }
            AudioHardwareDestroyProcessTap(tapID)
        }
        // Drain blocks already queued so nothing touches this object after stop returns.
        queue.sync {}
        procID = nil
        formatListener = nil
        aggregateID = AudioObjectID(kAudioObjectUnknown)
        tapID = AudioObjectID(kAudioObjectUnknown)
    }
}

@_cdecl("tmee_system_audio_start")
public func tmeeSystemAudioStart(_ cb: TmeeAudioCallback?, _ ctx: UnsafeMutableRawPointer?,
                                 _ err: UnsafeMutablePointer<Int32>?) -> UnsafeMutableRawPointer? {
    guard let cb else {
        err?.pointee = tmeeErrOther
        return nil
    }
    do {
        let cap = try SystemAudioCapture(sink: CallbackSink(cb: cb, ctx: ctx))
        do {
            try cap.start()
        } catch {
            cap.stop()
            throw error
        }
        err?.pointee = tmeeOK
        return CaptureRegistry.insert(cap)
    } catch let f as CaptureFailure {
        NSLog("TmeeKit system audio: %@", f.message)
        err?.pointee = f.code
    } catch {
        err?.pointee = tmeeErrOther
    }
    return nil
}
