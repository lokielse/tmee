// Microphone capture via AVAudioEngine's input node.

import AVFoundation
import CoreAudio
import Foundation

// Keep these values in sync with tmeekit.h. Checking access must never trigger a prompt.
@_cdecl("tmee_mic_permission")
public func micPermission() -> Int32 {
    switch AVCaptureDevice.authorizationStatus(for: .audio) {
    case .notDetermined: return 0
    case .authorized: return 1
    case .denied: return 2
    case .restricted: return 3
    @unknown default: return 3
    }
}

@_cdecl("tmee_request_mic_permission")
public func requestMicPermission(_ done: @escaping @convention(c) (UnsafeMutableRawPointer?) -> Void,
                                 _ context: UnsafeMutableRawPointer?) {
    AVCaptureDevice.requestAccess(for: .audio) { _ in done(context) }
}

/// Device UID to AudioObjectID, or nil when no such device exists.
func deviceID(forUID uid: String) -> AudioDeviceID? {
    var cfUID = uid as CFString
    var dev = AudioDeviceID(kAudioObjectUnknown)
    var size = UInt32(MemoryLayout<AudioDeviceID>.size)
    var addr = globalAddress(kAudioHardwarePropertyTranslateUIDToDevice)
    let st = withUnsafeMutablePointer(to: &cfUID) { uidPtr in
        AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &addr,
                                   UInt32(MemoryLayout<CFString>.size), uidPtr, &size, &dev)
    }
    return st == noErr && dev != kAudioObjectUnknown ? dev : nil
}

final class MicCapture: TmeeCapture {
    private let sink: CallbackSink
    private let converter: FixedFormatConverter
    /// Tap blocks of an old and a new engine can briefly overlap during a restart.
    private let convertLock = NSLock()
    private let deviceUID: String?
    private let voiceProcessing: Bool
    /// Serializes start, restart after a configuration change, and stop.
    private let control = DispatchQueue(label: "io.github.lokielse.tmee.mic")
    // Touched only on `control`.
    private var engine: AVAudioEngine?
    private var observer: NSObjectProtocol?
    private var stopped = false

    init(sink: CallbackSink, deviceUID: String?, voiceProcessing: Bool) throws {
        self.sink = sink
        self.deviceUID = deviceUID
        self.voiceProcessing = voiceProcessing
        // Voice processing puts the processed signal in channel 0; otherwise mix all channels.
        guard let conv = FixedFormatConverter(sampleRate: 48_000, channels: 1, downmix: !voiceProcessing) else {
            throw CaptureFailure(code: tmeeErrOther, message: "output format")
        }
        converter = conv
    }

    func start() throws {
        switch AVCaptureDevice.authorizationStatus(for: .audio) {
        case .denied, .restricted:
            throw CaptureFailure(code: tmeeErrPermission, message: "microphone access denied")
        default:
            break
        }
        try control.sync { try startEngine() }
    }

    /// On `control`. Builds a fresh engine: after a device reconfiguration (e.g. a Bluetooth
    /// headset switching to HFP when its mic opens, or another app enabling voice processing) the
    /// old engine's input chain can stay unusable, so it is never reused.
    private func startEngine() throws {
        let engine = AVAudioEngine()
        self.engine = engine
        let input = engine.inputNode
        if voiceProcessing {
            do {
                try input.setVoiceProcessingEnabled(true)
            } catch {
                throw CaptureFailure(code: tmeeErrOther, message: "setVoiceProcessingEnabled: \(error)")
            }
            input.voiceProcessingOtherAudioDuckingConfiguration =
                AVAudioVoiceProcessingOtherAudioDuckingConfiguration(enableAdvancedDucking: false, duckingLevel: .min)
        }
        if let uid = deviceUID {
            guard var dev = deviceID(forUID: uid) else {
                throw CaptureFailure(code: tmeeErrDevice, message: "no input device with UID \(uid)")
            }
            guard let au = input.audioUnit else {
                throw CaptureFailure(code: tmeeErrOther, message: "input node has no audio unit")
            }
            let st = AudioUnitSetProperty(au, kAudioOutputUnitProperty_CurrentDevice, kAudioUnitScope_Global, 0,
                                          &dev, UInt32(MemoryLayout<AudioDeviceID>.size))
            guard st == noErr else {
                throw CaptureFailure(code: tmeeErrDevice, message: "select input device \(uid): \(st)")
            }
        }
        let format = input.outputFormat(forBus: 0)
        guard format.channelCount > 0, format.sampleRate > 0 else {
            throw CaptureFailure(code: tmeeErrDevice, message: "no usable input device")
        }
        observer = NotificationCenter.default.addObserver(
            forName: .AVAudioEngineConfigurationChange, object: engine, queue: nil
        ) { [weak self] _ in
            guard let self else { return }
            NSLog("TmeeKit mic: audio configuration changed, restarting input")
            self.control.async { self.restart() }
        }
        // `format: nil` taps whatever the bus currently produces: an explicit format that no longer
        // matches (the device just reconfigured) raises an uncatchable Objective-C exception.
        // The converter adapts to each buffer's format. The block runs on an AVAudioEngine worker
        // thread, not the realtime render thread.
        input.installTap(onBus: 0, bufferSize: 4096, format: nil) { [weak self] buf, when in
            self?.handle(buf, when)
        }
        engine.prepare()
        do {
            try engine.start()
        } catch {
            throw CaptureFailure(code: tmeeErrDevice, message: "AVAudioEngine.start: \(error)")
        }
    }

    private func handle(_ buf: AVAudioPCMBuffer, _ when: AVAudioTime) {
        convertLock.lock()
        defer { convertLock.unlock() }
        guard let out = converter.convert(buf) else { return }
        let ticks = when.isHostTimeValid ? when.hostTime : mach_absolute_time()
        sink.deliver(out, hostTimeNs: hostTicksToNanos(ticks))
    }

    /// On `control`.
    private func teardownEngine() {
        if let observer {
            NotificationCenter.default.removeObserver(observer)
            self.observer = nil
        }
        if let engine {
            engine.stop()
            engine.inputNode.removeTap(onBus: 0)
            self.engine = nil
            // AVFAudio can still have a device property-listener block queued for this engine;
            // releasing the engine before it runs crashed in AVAudioIOUnit::_GetHWFormat (seen
            // during configuration-change restarts). Keep it alive a little longer.
            DispatchQueue.global().asyncAfter(deadline: .now() + 5) { withExtendedLifetime(engine) {} }
        }
    }

    /// On `control`, after a configuration change. The device may still be settling, so a failed
    /// restart is retried a few times.
    private func restart(attempt: Int = 1) {
        guard !stopped else { return }
        teardownEngine()
        do {
            try startEngine()
        } catch {
            teardownEngine()
            let message = (error as? CaptureFailure)?.message ?? "\(error)"
            NSLog("TmeeKit mic: restart %d after configuration change failed: %@", attempt, message)
            if attempt < 10 {
                control.asyncAfter(deadline: .now() + 0.3) { [weak self] in self?.restart(attempt: attempt + 1) }
            }
        }
    }

    /// Safe on a partially started capture.
    func stop() {
        sink.close()
        control.sync {
            stopped = true
            teardownEngine()
        }
    }
}

@_cdecl("tmee_mic_start")
public func tmeeMicStart(_ deviceUID: UnsafePointer<CChar>?, _ voiceProcessing: Bool, _ cb: TmeeAudioCallback?,
                         _ ctx: UnsafeMutableRawPointer?, _ err: UnsafeMutablePointer<Int32>?) -> UnsafeMutableRawPointer? {
    guard let cb else {
        err?.pointee = tmeeErrOther
        return nil
    }
    let uid = deviceUID.map { String(cString: $0) }
    do {
        let cap = try MicCapture(sink: CallbackSink(cb: cb, ctx: ctx), deviceUID: uid, voiceProcessing: voiceProcessing)
        do {
            try cap.start()
        } catch {
            cap.stop()
            throw error
        }
        err?.pointee = tmeeOK
        return CaptureRegistry.insert(cap)
    } catch let f as CaptureFailure {
        NSLog("TmeeKit mic: %@", f.message)
        err?.pointee = f.code
    } catch {
        err?.pointee = tmeeErrOther
    }
    return nil
}
