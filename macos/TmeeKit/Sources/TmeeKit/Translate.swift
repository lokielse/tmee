// On-device translation with the Translation framework: the user's preferred language, the
// translation languages with their download status, and sessions for installed language pairs.
// The Translation framework answers through the main queue, so the blocking entry points need the
// main thread to be running its run loop and must never run on it (or inside Swift concurrency);
// they give up after a timeout instead of waiting forever.

import Foundation
import Translation

/// Longest the language list and translator creation wait for the framework.
private let queryTimeout: DispatchTimeInterval = .seconds(15)

/// Longest one `tmee_translate` waits.
private let translateTimeout: DispatchTimeInterval = .seconds(30)

// MARK: - Language ids

/// `Locale.preferredLanguages[0]` reduced to language[-script] ("zh-Hans-CN" → "zh-Hans",
/// "en-US" → "en"). Parsed as text: `Locale.Language.script` reports the likely script even when
/// the identifier has none.
@_cdecl("tmee_preferred_language")
public func tmeePreferredLanguage() -> UnsafeMutablePointer<CChar>? {
    let parts = (Locale.preferredLanguages.first ?? "en").split(whereSeparator: { $0 == "-" || $0 == "_" })
    guard let language = parts.first, !language.isEmpty else { return strdup("en") }
    var id = language.lowercased()
    if parts.count > 1, parts[1].count == 4, parts[1].allSatisfy(\.isLetter) {
        id += "-" + parts[1].capitalized
    }
    return strdup(id)
}

/// The id Tmee uses for a translation language: language, plus the script when the list has the
/// language in several scripts ("zh-Hans", "zh-Hant"), plus the region unless it is the default
/// one for that language and script ("en-GB", "zh-Hant-HK"; "en", "pt").
private func languageId(_ lang: Locale.Language, multiScript: Set<String>) -> String {
    guard let code = lang.languageCode?.identifier else { return lang.minimalIdentifier }
    var id = code
    var base = code
    if let script = lang.script?.identifier {
        base += "-" + script
        if multiScript.contains(code) { id = base }
    }
    // `Locale.Language(identifier:).region` is nil without an explicit region; compare maximal forms.
    if let region = lang.region?.identifier, Locale.Language(identifier: base).maximalIdentifier != lang.maximalIdentifier {
        id += "-" + region
    }
    return id
}

// MARK: - Languages

@_cdecl("tmee_translation_languages")
public func tmeeTranslationLanguages(_ source: UnsafePointer<CChar>?) -> UnsafeMutablePointer<CChar>? {
    guard let source else { return strdup("[]") }
    let from = Locale.Language(identifier: String(cString: source))
    let list = blocking(timeout: .now() + queryTimeout) { () async -> [[String: String]] in
        let availability = LanguageAvailability()
        let languages = await availability.supportedLanguages
        var scripts: [String: Set<String>] = [:]
        for lang in languages {
            if let code = lang.languageCode?.identifier, let script = lang.script?.identifier {
                scripts[code, default: []].insert(script)
            }
        }
        let multiScript = Set(scripts.filter { $0.value.count > 1 }.keys)
        let english = Locale(identifier: "en")
        var list: [[String: String]] = []
        for lang in languages {
            let id = languageId(lang, multiScript: multiScript)
            let status: String
            switch await availability.status(from: from, to: lang) {
            case .installed: status = "installed"
            case .supported: status = "downloadable"
            case .unsupported: status = "unsupported"
            @unknown default: status = "unsupported"
            }
            list.append(["id": id, "name": english.localizedString(forIdentifier: id) ?? id, "status": status])
        }
        return list.sorted { $0["id"]! < $1["id"]! }
    } ?? []
    guard let data = try? JSONSerialization.data(withJSONObject: list),
          let json = String(data: data, encoding: .utf8) else { return strdup("[]") }
    return strdup(json)
}

// MARK: - Translator

/// One installed language pair. `TranslationSession` is not Sendable: `lock` lets one translation
/// run at a time, and after a timeout, when the abandoned one may still be running, the session is
/// cancelled and never used again.
private final class Translator: @unchecked Sendable {
    let session: TranslationSession
    let lock = NSLock()
    /// A translation timed out. Guarded by `lock`.
    private var dead = false

    init(_ session: TranslationSession) { self.session = session }

    /// The translation, or nil and the error code.
    func translate(_ text: String) -> (String?, Int32) {
        if text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { return (text, tmeeOK) }
        lock.lock()
        defer { lock.unlock() }
        if dead { return (nil, tmeeErrUnavailable) }
        let session = self.session
        let result = blocking(timeout: .now() + translateTimeout) { () async -> (String?, Int32) in
            do {
                return (try await session.translate(text).targetText, tmeeOK)
            } catch {
                return (nil, translationFailure(error))
            }
        }
        guard let result else {
            NSLog("TmeeKit translate: no answer within the timeout, giving up on this translator")
            dead = true
            session.cancel()
            return (nil, tmeeErrUnavailable)
        }
        return result
    }
}

private func translationFailure(_ error: Error) -> Int32 {
    NSLog("TmeeKit translate: %@", "\(error)")
    switch error {
    case TranslationError.notInstalled: return tmeeErrNotInstalled
    case TranslationError.unsupportedSourceLanguage, TranslationError.unsupportedTargetLanguage,
         TranslationError.unsupportedLanguagePairing: return tmeeErrUnsupported
    default: return tmeeErrOther
    }
}

/// Translators by handle; like SpeechRegistry, ids are never reused.
private enum TranslatorRegistry {
    private static let lock = NSLock()
    nonisolated(unsafe) private static var next: UInt = 1
    nonisolated(unsafe) private static var live: [UInt: Translator] = [:]

    static func insert(_ t: Translator) -> UnsafeMutableRawPointer? {
        lock.lock()
        defer { lock.unlock() }
        let id = next
        next += 1
        live[id] = t
        return UnsafeMutableRawPointer(bitPattern: id)
    }

    static func get(_ h: UnsafeMutableRawPointer?) -> Translator? {
        guard let h else { return nil }
        lock.lock()
        defer { lock.unlock() }
        return live[UInt(bitPattern: h)]
    }

    static func remove(_ h: UnsafeMutableRawPointer?) {
        guard let h else { return }
        lock.lock()
        defer { lock.unlock() }
        live.removeValue(forKey: UInt(bitPattern: h))
    }
}

@_cdecl("tmee_translator_new")
public func tmeeTranslatorNew(_ source: UnsafePointer<CChar>?, _ target: UnsafePointer<CChar>?,
                              _ err: UnsafeMutablePointer<Int32>?) -> UnsafeMutableRawPointer? {
    guard let source, let target else {
        err?.pointee = tmeeErrOther
        return nil
    }
    let from = Locale.Language(identifier: String(cString: source))
    let to = Locale.Language(identifier: String(cString: target))
    let status = blocking(timeout: .now() + queryTimeout) { () async -> LanguageAvailability.Status in
        await LanguageAvailability().status(from: from, to: to)
    }
    switch status {
    case .installed:
        err?.pointee = tmeeOK
        return TranslatorRegistry.insert(Translator(TranslationSession(installedSource: from, target: to)))
    case .supported:
        err?.pointee = tmeeErrNotInstalled
    case .unsupported:
        err?.pointee = tmeeErrUnsupported
    case nil:
        NSLog("TmeeKit translate: no language status within the timeout")
        err?.pointee = tmeeErrOther
    @unknown default:
        err?.pointee = tmeeErrUnsupported
    }
    return nil
}

@_cdecl("tmee_translate")
public func tmeeTranslate(_ handle: UnsafeMutableRawPointer?, _ text: UnsafePointer<CChar>?,
                          _ err: UnsafeMutablePointer<Int32>?) -> UnsafeMutablePointer<CChar>? {
    guard let translator = TranslatorRegistry.get(handle), let text else {
        err?.pointee = tmeeErrOther
        return nil
    }
    let (out, code) = translator.translate(String(cString: text))
    err?.pointee = code
    return out.map { strdup($0) } ?? nil
}

@_cdecl("tmee_translator_free")
public func tmeeTranslatorFree(_ handle: UnsafeMutableRawPointer?) {
    TranslatorRegistry.remove(handle)
}
