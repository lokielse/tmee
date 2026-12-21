// macOS notifications via UNUserNotificationCenter.
//
// UNUserNotificationCenter only works inside an app bundle (it raises otherwise), so every entry
// point checks `isAppBundle()` first and reports "unavailable" to the caller, which then logs.

import AppKit
import Foundation
import UserNotifications

public typealias NotifyActionCb = @convention(c) (UnsafeMutableRawPointer?, UnsafePointer<CChar>?, UnsafePointer<CChar>?) -> Void

private let urlKey = "tmee.url"

private final class NotifyDelegate: NSObject, UNUserNotificationCenterDelegate, @unchecked Sendable {
    private let lock = NSLock()
    private var cb: NotifyActionCb?
    private var ctx: UnsafeMutableRawPointer?
    private var categories: [String: UNNotificationCategory] = [:]

    func setHandler(_ cb: NotifyActionCb?, _ ctx: UnsafeMutableRawPointer?) {
        lock.lock(); defer { lock.unlock() }
        self.cb = cb
        self.ctx = ctx
    }

    /// Category id for a single-action notification, registered on first use.
    func category(actionId: String, actionTitle: String) -> String {
        let id = "tmee.action.\(actionId)"
        lock.lock()
        let isNew = categories[id] == nil
        if isNew {
            let action = UNNotificationAction(identifier: actionId, title: actionTitle, options: [.foreground])
            categories[id] = UNNotificationCategory(identifier: id, actions: [action], intentIdentifiers: [], options: [])
        }
        let all = Set(categories.values)
        lock.unlock()
        if isNew {
            UNUserNotificationCenter.current().setNotificationCategories(all)
        }
        return id
    }

    // Show banners even while Tmee is the active app.
    func userNotificationCenter(_ center: UNUserNotificationCenter, willPresent notification: UNNotification,
                                withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void) {
        completionHandler([.banner, .list, .sound])
    }

    func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse,
                                withCompletionHandler completionHandler: @escaping () -> Void) {
        let request = response.notification.request
        switch response.actionIdentifier {
        case UNNotificationDefaultActionIdentifier:
            if let s = request.content.userInfo[urlKey] as? String, let url = URL(string: s) {
                NSWorkspace.shared.open(url)
            } else {
                tell(request.identifier, "click")
            }
        case UNNotificationDismissActionIdentifier:
            break
        default:
            tell(request.identifier, response.actionIdentifier)
        }
        completionHandler()
    }

    private func tell(_ notification: String, _ action: String) {
        lock.lock()
        let (cb, ctx) = (self.cb, self.ctx)
        lock.unlock()
        if let cb {
            notification.withCString { id in
                action.withCString { action in cb(ctx, id, action) }
            }
        }
    }
}

private let delegate = NotifyDelegate()
private let setupOnce: Void = {
    let center = UNUserNotificationCenter.current()
    center.delegate = delegate
    center.requestAuthorization(options: [.alert, .sound]) { granted, error in
        if let error { NSLog("tmee: notification authorization failed: \(error)") }
        else if !granted { NSLog("tmee: notifications are not allowed") }
    }
}()

private func isAppBundle() -> Bool {
    return Bundle.main.bundleURL.pathExtension == "app" && Bundle.main.bundleIdentifier != nil
}

private func string(_ p: UnsafePointer<CChar>?) -> String? {
    guard let p else { return nil }
    return String(cString: p)
}

@_cdecl("tmee_notify_init")
public func tmeeNotifyInit(_ cb: NotifyActionCb?, _ ctx: UnsafeMutableRawPointer?) -> Int32 {
    guard isAppBundle() else { return 0 }
    delegate.setHandler(cb, ctx)
    _ = setupOnce
    return 1
}

@_cdecl("tmee_notify")
public func tmeeNotify(_ id: UnsafePointer<CChar>?, _ title: UnsafePointer<CChar>?, _ body: UnsafePointer<CChar>?,
                       _ openUrl: UnsafePointer<CChar>?, _ actionId: UnsafePointer<CChar>?,
                       _ actionTitle: UnsafePointer<CChar>?) -> Int32 {
    guard isAppBundle(), let id = string(id) else { return 0 }
    _ = setupOnce
    let content = UNMutableNotificationContent()
    content.title = string(title) ?? ""
    content.body = string(body) ?? ""
    if let url = string(openUrl) {
        content.userInfo = [urlKey: url]
    }
    if let actionId = string(actionId) {
        content.categoryIdentifier = delegate.category(actionId: actionId, actionTitle: string(actionTitle) ?? actionId)
    }
    let request = UNNotificationRequest(identifier: id, content: content, trigger: nil)
    UNUserNotificationCenter.current().add(request) { error in
        if let error { NSLog("tmee: cannot post notification \(id): \(error)") }
    }
    return 1
}
