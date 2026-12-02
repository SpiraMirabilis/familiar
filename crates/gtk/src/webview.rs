//! Embedded web views (WebKitGTK), with a JavaScript bridge to the client. See
//! `webview_bridge.js` for the page-side API.

use gtk::gio;
use familiar_engine::WebViewOpen;
use webkit6::prelude::*;

const BRIDGE_JS: &str = include_str!("webview_bridge.js");

/// A request from a page's script.
#[derive(Debug, Clone, PartialEq)]
pub enum BridgeMessage {
    Send { text: String, aliases: bool },
    Gmcp { package: String, data: Option<String> },
    Receive(String),
    Display(String),
    Close,
}

impl BridgeMessage {
    fn parse(json: &str) -> Option<Self> {
        let v: serde_json::Value = serde_json::from_str(json).ok()?;
        let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
        Some(match v.get("op")?.as_str()? {
            "send" => Self::Send { text: s("text")?, aliases: v.get("aliases").and_then(|a| a.as_bool()).unwrap_or(false) },
            "gmcp" => Self::Gmcp { package: s("package")?, data: s("data") },
            "receive" => Self::Receive(s("text")?),
            "display" => Self::Display(s("text")?),
            "close" => Self::Close,
            _ => return None,
        })
    }
}

/// An event for the page, delivered to its `SetOn...` callbacks.
pub enum PageEvent<'a> {
    Gmcp { package: &'a str, data: &'a str },
    Receive(&'a str),
    Send(&'a str),
    Display(&'a str),
}

/// The scheme, host and port of an http(s) URL, lower-cased; None for anything else.
fn origin(url: &str) -> Option<(String, String, Option<String>)> {
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    // Without any user:password@ part.
    let host_port = authority.rsplit('@').next()?;
    let (host, port) = match host_port.rsplit_once(':') {
        // Not the colons inside an IPv6 address.
        Some((host, port)) if !port.contains(']') && !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => (host, Some(port.to_string())),
        _ => (host_port, None),
    };
    if host.is_empty() {
        return None;
    }
    Some((scheme, host.to_ascii_lowercase(), port))
}

/// Whether the page at `current` may use the bridge of a pane that was opened for `allowed`
/// (None: HTML the world sent, which has no address). The same site, give or take a "www." and
/// a move from http to https: a page from anywhere else the pane has wandered to (a redirect, a
/// link, `location = ...`) is not what the user agreed to let send commands and read output.
fn may_use_bridge(allowed: Option<&str>, current: Option<&str>) -> bool {
    let Some(allowed) = allowed else {
        return current.is_none_or(|c| c.is_empty() || c == "about:blank");
    };
    let (Some((a_scheme, a_host, a_port)), Some((c_scheme, c_host, c_port))) = (origin(allowed), current.and_then(origin)) else { return false };
    let bare = |host: &str| host.strip_prefix("www.").unwrap_or(host).to_string();
    if bare(&a_host) != bare(&c_host) {
        return false;
    }
    if a_scheme == c_scheme {
        return a_port == c_port;
    }
    // Upgraded to https, which is on another port.
    a_scheme == "http" && c_scheme == "https"
}

/// A token a page can't guess, to tell the top frame's messages from an inner frame's.
fn new_token() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        // No randomness to be had: unique at least. (The token only guards against frames
        // inside a page the user already allowed.)
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
        bytes = nanos.to_le_bytes();
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub struct WebPane {
    pub id: String,
    pub view: webkit6::WebView,
    /// The address the pane was opened for (None for HTML the world sent). Only its pages use
    /// the bridge: see [`may_use_bridge`].
    allowed: std::rc::Rc<std::cell::RefCell<Option<String>>>,
    /// Set when the web view has its own window rather than a tab in the side dock.
    pub window: Option<adw::Window>,
}

impl WebPane {
    pub fn new(open: &WebViewOpen, on_message: impl Fn(BridgeMessage) + 'static) -> Self {
        let content = webkit6::UserContentManager::new();
        // Inject a per-pane secret token in the top frame BEFORE BRIDGE_JS so untrusted
        // cross-origin iframes cannot forge `window.webkit.messageHandlers.mu` calls.
        let token = new_token();
        let token_script = format!("window.__familiar_bridge_token = {token:?};");
        content.add_script(&webkit6::UserScript::new(
            &token_script,
            webkit6::UserContentInjectedFrames::TopFrame,
            webkit6::UserScriptInjectionTime::Start,
            &[],
            &[],
        ));
        content.add_script(&webkit6::UserScript::new(
            BRIDGE_JS,
            webkit6::UserContentInjectedFrames::TopFrame,
            webkit6::UserScriptInjectionTime::Start,
            &[],
            &[],
        ));
        content.register_script_message_handler("mu", None);
        let view = webkit6::WebView::builder().user_content_manager(&content).vexpand(true).hexpand(true).build();
        let allowed: std::rc::Rc<std::cell::RefCell<Option<String>>> = Default::default();
        {
            let (view, allowed) = (view.downgrade(), allowed.clone());
            content.connect_script_message_received(Some("mu"), move |_, value| {
                // Not from a page the pane has navigated to since it was opened.
                let Some(view) = view.upgrade() else { return };
                if !may_use_bridge(allowed.borrow().as_deref(), view.uri().as_deref()) {
                    return;
                }
                if let Some(json) = value.to_json(0)
                    && let Ok(v) = serde_json::from_str::<serde_json::Value>(&json)
                    && v.get("_token").and_then(|t| t.as_str()) == Some(token.as_str())
                    && let Some(message) = BridgeMessage::parse(&json)
                {
                    on_message(message);
                }
            });
        }
        let pane = Self { id: open.id.clone(), view, allowed, window: None };
        pane.load(open);
        pane
    }

    /// Loads the URL (with any extra HTTP headers) or HTML source.
    pub fn load(&self, open: &WebViewOpen) {
        if let Some(url) = &open.url {
            if !familiar_engine::media::is_http_url(url) {
                return;
            }
            *self.allowed.borrow_mut() = Some(url.clone());
            if open.headers.is_empty() {
                self.view.load_uri(url);
            } else {
                let request = webkit6::URIRequest::new(url);
                if let Some(headers) = request.http_headers() {
                    for (name, value) in &open.headers {
                        headers.append(name, value);
                    }
                }
                self.view.load_request(&request);
            }
        } else if let Some(source) = &open.source {
            *self.allowed.borrow_mut() = None;
            self.view.load_html(source, None);
        }
    }

    /// Sends an event to the page's callbacks.
    pub fn deliver(&self, event: PageEvent) {
        // The world's output isn't for a page from somewhere else.
        if !may_use_bridge(self.allowed.borrow().as_deref(), self.view.uri().as_deref()) {
            return;
        }
        let json = match event {
            PageEvent::Gmcp { package, data } => serde_json::json!({ "type": "gmcp", "package": package, "data": data }),
            PageEvent::Receive(text) => serde_json::json!({ "type": "receive", "text": text }),
            PageEvent::Send(text) => serde_json::json!({ "type": "send", "text": text }),
            PageEvent::Display(text) => serde_json::json!({ "type": "display", "text": text }),
        };
        let script = format!("window.mu && window.mu._dispatch({json});");
        self.view.evaluate_javascript(&script, None, None, None::<&gio::Cancellable>, |_| {});
    }
}

#[cfg(test)]
mod tests {
    use super::{BridgeMessage, may_use_bridge, new_token};

    #[test]
    fn only_the_allowed_site_uses_the_bridge() {
        let allowed = Some("http://game.example:8080/panel?x=1");
        assert!(may_use_bridge(allowed, Some("http://game.example:8080/other")));
        assert!(may_use_bridge(allowed, Some("HTTP://WWW.Game.Example:8080/")));
        assert!(may_use_bridge(allowed, Some("https://game.example/panel")), "upgraded to https");
        assert!(!may_use_bridge(allowed, Some("http://game.example:9090/")));
        assert!(!may_use_bridge(allowed, Some("http://evil.example/")));
        assert!(!may_use_bridge(allowed, Some("http://game.example.evil.example:8080/")));
        assert!(!may_use_bridge(allowed, Some("http://game.example:8080@evil.example/")));
        assert!(!may_use_bridge(allowed, Some("about:blank")));
        assert!(!may_use_bridge(allowed, None));
        assert!(!may_use_bridge(Some("https://game.example/"), Some("http://game.example/")), "not downgraded");
        // HTML the world sent has no address.
        assert!(may_use_bridge(None, Some("about:blank")));
        assert!(may_use_bridge(None, None));
        assert!(!may_use_bridge(None, Some("http://evil.example/")));
    }

    #[test]
    fn tokens_differ() {
        let (a, b) = (new_token(), new_token());
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
    }

    #[test]
    fn parses_bridge_messages() {
        assert_eq!(
            BridgeMessage::parse(r#"{"op":"send","text":"look","aliases":true}"#),
            Some(BridgeMessage::Send { text: "look".into(), aliases: true })
        );
        assert_eq!(
            BridgeMessage::parse(r#"{"op":"gmcp","package":"Core.Ping","data":null}"#),
            Some(BridgeMessage::Gmcp { package: "Core.Ping".into(), data: None })
        );
        assert_eq!(BridgeMessage::parse(r#"{"op":"close"}"#), Some(BridgeMessage::Close));
        assert_eq!(BridgeMessage::parse(r#"{"op":"rm -rf"}"#), None);
        assert_eq!(BridgeMessage::parse("not json"), None);
    }
}
