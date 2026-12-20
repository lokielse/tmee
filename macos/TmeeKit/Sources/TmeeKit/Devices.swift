// Input device enumeration for the mic picker.

import CoreAudio
import Darwin
import Foundation

private func defaultInputDevice() -> AudioDeviceID? {
    var dev = AudioDeviceID(kAudioObjectUnknown)
    var size = UInt32(MemoryLayout<AudioDeviceID>.size)
    var addr = globalAddress(kAudioHardwarePropertyDefaultInputDevice)
    let st = AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &addr, 0, nil, &size, &dev)
    return st == noErr && dev != kAudioObjectUnknown ? dev : nil
}

private func stringProperty(_ dev: AudioDeviceID, _ selector: AudioObjectPropertySelector) -> String? {
    var value: Unmanaged<CFString>?
    var size = UInt32(MemoryLayout<Unmanaged<CFString>?>.size)
    var addr = globalAddress(selector)
    guard AudioObjectGetPropertyData(dev, &addr, 0, nil, &size, &value) == noErr, let value else { return nil }
    return value.takeRetainedValue() as String
}

private func hasInputStreams(_ dev: AudioDeviceID) -> Bool {
    var addr = globalAddress(kAudioDevicePropertyStreams, scope: kAudioObjectPropertyScopeInput)
    var size: UInt32 = 0
    return AudioObjectGetPropertyDataSize(dev, &addr, 0, nil, &size) == noErr && size > 0
}

private func isBluetooth(_ dev: AudioDeviceID) -> Bool {
    var transport: UInt32 = 0
    var size = UInt32(MemoryLayout<UInt32>.size)
    var addr = globalAddress(kAudioDevicePropertyTransportType)
    guard AudioObjectGetPropertyData(dev, &addr, 0, nil, &size, &transport) == noErr else { return false }
    return transport == kAudioDeviceTransportTypeBluetooth || transport == kAudioDeviceTransportTypeBluetoothLE
}

func listInputDevices() -> [[String: Any]] {
    var addr = globalAddress(kAudioHardwarePropertyDevices)
    var size: UInt32 = 0
    let system = AudioObjectID(kAudioObjectSystemObject)
    guard AudioObjectGetPropertyDataSize(system, &addr, 0, nil, &size) == noErr, size > 0 else { return [] }
    var ids = [AudioDeviceID](repeating: 0, count: Int(size) / MemoryLayout<AudioDeviceID>.size)
    guard AudioObjectGetPropertyData(system, &addr, 0, nil, &size, &ids) == noErr else { return [] }
    let defaultInput = defaultInputDevice()

    var out: [[String: Any]] = []
    for dev in ids where hasInputStreams(dev) {
        guard let uid = stringProperty(dev, kAudioDevicePropertyDeviceUID),
              !uid.hasPrefix("io.github.lokielse.tmee.") else { continue } // our own tap aggregates
        let name = stringProperty(dev, kAudioObjectPropertyName) ?? uid
        out.append([
            "uid": uid,
            "name": name,
            "is_bluetooth": isBluetooth(dev),
            "is_default": dev == defaultInput,
        ])
    }
    return out
}

@_cdecl("tmee_list_input_devices")
public func tmeeListInputDevices() -> UnsafeMutablePointer<CChar>? {
    let devices = listInputDevices()
    guard let data = try? JSONSerialization.data(withJSONObject: devices),
          let json = String(data: data, encoding: .utf8) else { return strdup("[]") }
    return strdup(json)
}

@_cdecl("tmee_string_free")
public func tmeeStringFree(_ s: UnsafeMutablePointer<CChar>?) {
    free(s)
}
