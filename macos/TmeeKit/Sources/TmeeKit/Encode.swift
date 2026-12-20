// AAC encoding of finished (or crash-recovered) 16-bit PCM CAF tracks into .m4a files.

import AVFoundation
import Foundation

/// Frames per read/write chunk (~0.7 s at 48 kHz).
private let chunkFrames: AVAudioFrameCount = 32768

private struct EncodeFailure: Error, CustomStringConvertible {
    let description: String
}

/// Reads `src` (any format AVAudioFile reads; a CAF whose data size is still -1 reads to EOF) and
/// writes AAC at `bitrate` bits/s with the same sample rate and channel count to `dst` (replaced).
private func encodeAac(_ src: URL, _ dst: URL, _ bitrate: Int) throws {
    let input = try AVAudioFile(forReading: src)
    let format = input.processingFormat
    let settings: [String: Any] = [
        AVFormatIDKey: kAudioFormatMPEG4AAC,
        AVSampleRateKey: format.sampleRate,
        AVNumberOfChannelsKey: format.channelCount,
        AVEncoderBitRateKey: bitrate,
    ]
    try? FileManager.default.removeItem(at: dst)
    // The container (M4A) follows the `.m4a` extension.
    let output = try AVAudioFile(forWriting: dst, settings: settings, commonFormat: format.commonFormat, interleaved: format.isInterleaved)
    // Writes the trailer (without it the file is not playable) and, on a throw, closes the file
    // before the caller deletes it.
    defer { output.close() }
    guard let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: chunkFrames) else {
        throw EncodeFailure(description: "cannot allocate a PCM buffer")
    }
    while input.framePosition < input.length {
        try input.read(into: buffer, frameCount: chunkFrames)
        if buffer.frameLength == 0 { break }
        try output.write(from: buffer)
    }
}

/// Synchronous; call it off the main thread. Returns TMEE_OK, or TMEE_ERR_OTHER with no file left at `dst`.
@_cdecl("tmee_encode_aac")
public func tmeeEncodeAac(_ src: UnsafePointer<CChar>?, _ dst: UnsafePointer<CChar>?, _ bitrate: UInt32) -> Int32 {
    guard let src, let dst, bitrate > 0 else { return tmeeErrOther }
    let srcURL = URL(fileURLWithPath: String(cString: src))
    let dstURL = URL(fileURLWithPath: String(cString: dst))
    do {
        try encodeAac(srcURL, dstURL, Int(bitrate))
        return tmeeOK
    } catch {
        try? FileManager.default.removeItem(at: dstURL)
        FileHandle.standardError.write(Data("TmeeKit: AAC encode of \(srcURL.lastPathComponent) failed: \(error)\n".utf8))
        return tmeeErrOther
    }
}
