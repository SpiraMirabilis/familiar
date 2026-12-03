import AppKit
import SwiftUI
import WebKit

/// A web view the server or the user opened (GMCP WebView, `/webview`), docked beside the
/// output or in a window of its own. Pages talk to the client through `window.mu` (see
/// crates/gtk/src/webview_bridge.js, which both clients inject).
final class WebPane: NSObject, WKScriptMessageHandler, WKUIDelegate, NSWindowDelegate {
    let view: WKWebView
    let docked: Bool
    private var window: NSWindow?
    private let onMessage: (JSON) -> Void
    private var onWindowClosed: (() -> Void)?
    private let size: NSSize
    /// The URL this pane was opened for (`nil` for HTML source); only matching pages may use the bridge.
    private var allowedUrl: String?

    init(open: JSON, onMessage: @escaping (JSON) -> Void) {
        self.onMessage = onMessage
        docked = !open["dock"].isNull
        size = NSSize(width: open["width"].optionalInt ?? 900, height: open["height"].optionalInt ?? 700)
        let configuration = WKWebViewConfiguration()
        let script = AppState.shared.start["webview_bridge_js"].string
        configuration.userContentController.addUserScript(WKUserScript(source: script, injectionTime: .atDocumentStart, forMainFrameOnly: true))
        view = WKWebView(frame: NSRect(origin: .zero, size: size), configuration: configuration)
        super.init()
        // Held weakly, so the pane can go away while the page still exists.
        configuration.userContentController.add(WeakHandler(self), name: "mu")
        view.uiDelegate = self
        load(open)
    }

    /// Loads the URL (with any extra HTTP headers) or the HTML the server sent.
    func load(_ open: JSON) {
        if let address = open["url"].optionalString,
           let url = URL(string: address),
           let scheme = url.scheme?.lowercased(),
           ["http", "https"].contains(scheme)
        {
            allowedUrl = address
            var request = URLRequest(url: url)
            for header in open["headers"].array {
                let name = header[0].string.replacingOccurrences(of: "\r", with: "").replacingOccurrences(of: "\n", with: "")
                let val = header[1].string.replacingOccurrences(of: "\r", with: "").replacingOccurrences(of: "\n", with: "")
                if !name.isEmpty { request.setValue(val, forHTTPHeaderField: name) }
            }
            view.load(request)
        } else if let source = open["source"].optionalString {
            allowedUrl = nil
            view.loadHTMLString(source, baseURL: nil)
        }
    }

    /// Sends an event (gmcp, receive, send, display) to the page's callbacks.
    func deliver(_ event: JSON) {
        guard WebPane.mayUseBridge(allowed: allowedUrl, current: view.url?.absoluteString) else { return }
        view.evaluateJavaScript("window.mu && window.mu._dispatch(\(event.text));", completionHandler: nil)
    }

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
        // Not everything a page can post is JSON (NaN, a Date), and JSONSerialization raises an
        // exception for those rather than throwing.
        let currentUrl = message.frameInfo.request.url?.absoluteString ?? view.url?.absoluteString
        guard message.frameInfo.isMainFrame,
              WebPane.mayUseBridge(allowed: allowedUrl, current: currentUrl),
              JSONSerialization.isValidJSONObject([message.body]),
              let data = try? JSONSerialization.data(withJSONObject: message.body, options: [.fragmentsAllowed]),
              let json = try? JSON(text: String(decoding: data, as: UTF8.self))
        else { return }
        onMessage(json)
    }

    private static func origin(_ address: String) -> (scheme: String, host: String, port: Int?)? {
        guard let url = URL(string: address),
              let scheme = url.scheme?.lowercased(),
              scheme == "http" || scheme == "https",
              let host = url.host?.lowercased(), !host.isEmpty
        else { return nil }
        return (scheme, host, url.port)
    }

    /// Matches GTK's `may_use_bridge`: same site (ignoring leading `www.` and http->https upgrade),
    /// or `about:blank` when the pane holds inline HTML source.
    private static func mayUseBridge(allowed: String?, current: String?) -> Bool {
        guard let allowed else {
            return current == nil || current!.isEmpty || current == "about:blank"
        }
        guard let a = origin(allowed), let c = current.flatMap(origin) else { return false }
        let bare: (String) -> String = { $0.hasPrefix("www.") ? String($0.dropFirst(4)) : $0 }
        guard bare(a.host) == bare(c.host) else { return false }
        if a.scheme == c.scheme { return a.port == c.port }
        return a.scheme == "http" && c.scheme == "https"
    }

    // Links that ask for a new window open in the browser.
    func webView(_ webView: WKWebView, createWebViewWith configuration: WKWebViewConfiguration, for action: WKNavigationAction, windowFeatures: WKWindowFeatures) -> WKWebView? {
        if let url = action.request.url,
           let scheme = url.scheme?.lowercased(),
           ["http", "https", "mailto"].contains(scheme)
        {
            NSWorkspace.shared.open(url)
        }
        return nil
    }

    func openWindow(title: String, beside parent: NSWindow?, onClose: @escaping () -> Void) {
        let window = NSWindow(contentRect: NSRect(origin: .zero, size: size), styleMask: [.titled, .closable, .resizable, .miniaturizable], backing: .buffered, defer: false)
        window.title = title
        window.contentView = view
        window.isReleasedWhenClosed = false
        window.tabbingMode = .disallowed
        window.delegate = self
        window.center()
        onWindowClosed = onClose
        self.window = window
        window.makeKeyAndOrderFront(nil)
    }

    func present() { window?.makeKeyAndOrderFront(nil) }

    func closeWindow() {
        onWindowClosed = nil
        window?.close()
        window = nil
    }

    func windowWillClose(_ notification: Notification) {
        onWindowClosed?()
        onWindowClosed = nil
    }
}

private final class WeakHandler: NSObject, WKScriptMessageHandler {
    weak var target: WKScriptMessageHandler?
    init(_ target: WKScriptMessageHandler) { self.target = target }

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
        target?.userContentController(controller, didReceive: message)
    }
}

/// A docked web view in the side dock.
struct WebPaneView: NSViewRepresentable {
    let pane: WebPane

    func makeNSView(context: Context) -> WKWebView { pane.view }
    func updateNSView(_ view: WKWebView, context: Context) {}
}
