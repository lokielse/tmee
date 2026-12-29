// Free disk space as the system reports it to apps.

import Foundation

/// Bytes available for important (user-initiated) writes on the volume holding `path`, purgeable
/// space included (`volumeAvailableCapacityForImportantUsage`); -1 on error. macOS answers 0 where
/// it cannot tell, so the caller asks the file system as well.
@_cdecl("tmee_volume_available_bytes")
public func tmeeVolumeAvailableBytes(_ path: UnsafePointer<CChar>?) -> Int64 {
    guard let path else { return -1 }
    let url = URL(fileURLWithPath: String(cString: path))
    guard let values = try? url.resourceValues(forKeys: [.volumeAvailableCapacityForImportantUsageKey]),
          let bytes = values.volumeAvailableCapacityForImportantUsage else { return -1 }
    return bytes
}
