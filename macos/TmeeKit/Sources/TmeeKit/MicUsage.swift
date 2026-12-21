// Which processes are capturing audio input right now (meeting reminder).

import CoreAudio
import Darwin
import Foundation

private func processObjects() -> [AudioObjectID] {
    var addr = globalAddress(kAudioHardwarePropertyProcessObjectList)
    var size: UInt32 = 0
    let system = AudioObjectID(kAudioObjectSystemObject)
    guard AudioObjectGetPropertyDataSize(system, &addr, 0, nil, &size) == noErr, size > 0 else { return [] }
    var ids = [AudioObjectID](repeating: 0, count: Int(size) / MemoryLayout<AudioObjectID>.size)
    guard AudioObjectGetPropertyData(system, &addr, 0, nil, &size, &ids) == noErr else { return [] }
    return ids
}

private func uint32Property(_ obj: AudioObjectID, _ selector: AudioObjectPropertySelector) -> UInt32? {
    var value: UInt32 = 0
    var size = UInt32(MemoryLayout<UInt32>.size)
    var addr = globalAddress(selector)
    guard AudioObjectGetPropertyData(obj, &addr, 0, nil, &size, &value) == noErr else { return nil }
    return value
}

private func bundleID(_ obj: AudioObjectID) -> String? {
    var value: Unmanaged<CFString>?
    var size = UInt32(MemoryLayout<Unmanaged<CFString>?>.size)
    var addr = globalAddress(kAudioProcessPropertyBundleID)
    guard AudioObjectGetPropertyData(obj, &addr, 0, nil, &size, &value) == noErr, let value else { return nil }
    let s = value.takeRetainedValue() as String
    return s.isEmpty ? nil : s
}

/// Bundle IDs (deduplicated, sorted) of the other processes that are recording audio input.
func processesUsingMic() -> [String] {
    let me = UInt32(bitPattern: getpid())
    var out = Set<String>()
    for obj in processObjects() {
        guard uint32Property(obj, kAudioProcessPropertyIsRunningInput) == 1,
              uint32Property(obj, kAudioProcessPropertyPID) != me,
              let id = bundleID(obj) else { continue }
        out.insert(id)
    }
    return out.sorted()
}

@_cdecl("tmee_processes_using_mic")
public func tmeeProcessesUsingMic() -> UnsafeMutablePointer<CChar>? {
    guard let data = try? JSONSerialization.data(withJSONObject: processesUsingMic()),
          let json = String(data: data, encoding: .utf8) else { return strdup("[]") }
    return strdup(json)
}
