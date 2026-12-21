// Which speech locales are in use, and which reserved one to give up for a new one. Kept free of
// other TmeeKit code: tests/macos_speech.rs compiles this file on its own.

import Foundation

/// The reserved locale to release before `wanted` can be reserved: nil when it is reserved
/// already, when there is room, or when every reserved one is in use. All ids are BCP 47.
func localeToRelease(for wanted: String, reserved: [String], inUse: Set<String>, limit: Int) -> String? {
    if reserved.count < limit || reserved.contains(wanted) { return nil }
    return reserved.first { !inUse.contains($0) }
}

/// Counts the installs, live streams and file transcriptions using each locale.
final class LocalesInUse: @unchecked Sendable {
    private let lock = NSLock()
    private var counts: [String: Int] = [:]

    func begin(_ id: String) {
        lock.lock()
        defer { lock.unlock() }
        counts[id, default: 0] += 1
    }

    func end(_ id: String) {
        lock.lock()
        defer { lock.unlock() }
        guard let n = counts[id] else { return }
        counts[id] = n > 1 ? n - 1 : nil
    }

    var ids: Set<String> {
        lock.lock()
        defer { lock.unlock() }
        return Set(counts.keys)
    }
}
