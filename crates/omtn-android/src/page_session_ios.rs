//! Native iOS `WKWebView` host for embedded Page Sessions.
//!
//! Uses `objc2` + `objc2-foundation` + `objc2-ui-kit` + `block2` with dynamic
//! `class!(WKWebView)` messaging (WebKit.framework is already linked by Tauri
//! / wry, so no extra crates are required).

#![cfg(target_os = "ios")]

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use block2::Block;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObjectProtocol};
use objc2::{class, define_class, msg_send, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_foundation::{NSObject, NSPoint, NSRect, NSSize, NSString};
use tokio::sync::oneshot;

use crate::omtn_page_session_core::{validate_page_url, PageBounds};

const IOS_SAFARI_USER_AGENT: &str =
    "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1";

const SCRIPT_HANDLER_NAME: &str = "omtPageBridge";

struct BridgeIvars {
    page_id: String,
}

define_class!(
    // SAFETY:
    // - NSObject has no subclassing invariants beyond standard init.
    // - No Drop impl.
    // - MainThreadOnly matches WKScriptMessageHandler & WKNavigationDelegate
    //   which WebKit always invokes on the main thread.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = BridgeIvars]
    struct OmtIosPageBridgeHandler;

    impl OmtIosPageBridgeHandler {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn did_receive_script_message(
            &self,
            _controller: &AnyObject,
            message: &AnyObject,
        ) {
            unsafe {
                let body: Option<Retained<AnyObject>> = msg_send![message, body];
                let Some(body) = body else {
                    return;
                };
                let is_str: bool = msg_send![&*body, isKindOfClass: class!(NSString)];
                if !is_str {
                    return;
                }
                let ns_str = &*(Retained::as_ptr(&body) as *const NSString);
                let raw = ns_str.to_string();
                crate::page_session::handle_mobile_bridge_report(&self.ivars().page_id, &raw);
            }
        }

        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide_policy_for_navigation_action(
            &self,
            _web_view: &AnyObject,
            navigation_action: &AnyObject,
            decision_handler: &Block<dyn Fn(isize)>,
        ) {
            let allow = unsafe {
                let request: Option<Retained<AnyObject>> = msg_send![navigation_action, request];
                let url_obj: Option<Retained<AnyObject>> = match request {
                    Some(ref req) => msg_send![&**req, URL],
                    None => None,
                };
                let abs_str: Option<Retained<NSString>> = match url_obj {
                    Some(ref u) => msg_send![&**u, absoluteString],
                    None => None,
                };
                match abs_str {
                    Some(s) => validate_page_url(&s.to_string()).is_ok(),
                    None => false,
                }
            };
            // WKNavigationActionPolicyCancel = 0, WKNavigationActionPolicyAllow = 1.
            decision_handler.call((if allow { 1 } else { 0 },));
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn did_finish_navigation(
            &self,
            web_view: &AnyObject,
            _navigation: Option<&AnyObject>,
        ) {
            let current_url = unsafe {
                let url_obj: Option<Retained<AnyObject>> = msg_send![web_view, URL];
                let abs_str: Option<Retained<NSString>> = match url_obj {
                    Some(ref u) => msg_send![&**u, absoluteString],
                    None => None,
                };
                abs_str.map(|s| s.to_string()).unwrap_or_default()
            };
            let scripts = crate::page_session::persist_scripts_for_url(
                &self.ivars().page_id,
                &current_url,
            );
            for code in scripts {
                unsafe {
                    let ns_code = NSString::from_str(&code);
                    let nil: *const AnyObject = std::ptr::null();
                    let _: () = msg_send![
                        web_view,
                        evaluateJavaScript: &*ns_code,
                        completionHandler: nil
                    ];
                }
            }
        }
    }

    unsafe impl NSObjectProtocol for OmtIosPageBridgeHandler {}
);

struct IosPageEntry {
    /// Raw retained `WKWebView` pointer (only dereferenced on the main thread).
    webview: *mut AnyObject,
    /// Raw retained `WKUserContentController` pointer for removing script handler on close.
    user_content_controller: *mut AnyObject,
    /// Raw retained `OmtIosPageBridgeHandler` pointer (dropped on close).
    handler: *mut OmtIosPageBridgeHandler,
}

// SAFETY: Every pointer inside `IosPageEntry` is ONLY accessed inside
// `window.with_webview(...)` closures, which Tauri dispatches onto iOS's main thread.
unsafe impl Send for IosPageEntry {}
unsafe impl Sync for IosPageEntry {}

fn ios_entries() -> &'static Mutex<HashMap<String, IosPageEntry>> {
    static ENTRIES: OnceLock<Mutex<HashMap<String, IosPageEntry>>> = OnceLock::new();
    ENTRIES.get_or_init(|| Mutex::new(HashMap::new()))
}

async fn run_on_main<T, F>(window: &tauri::WebviewWindow, f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(*mut AnyObject) -> Result<T, String> + Send + 'static,
{
    let (tx, rx) = oneshot::channel::<Result<T, String>>();
    window
        .with_webview(move |wv| {
            let main_wk = wv.inner() as *mut AnyObject;
            let _ = tx.send(f(main_wk));
        })
        .map_err(|e| format!("iOS main-thread dispatch failed: {e}"))?;
    rx.await
        .map_err(|_| "iOS main-thread callback dropped".to_string())?
}

unsafe fn apply_frame_and_visibility(
    main_wk: *mut AnyObject,
    child_wk: *mut AnyObject,
    bounds: &PageBounds,
) {
    let main_frame: NSRect = msg_send![main_wk, frame];
    let show_now = bounds.visible && bounds.width >= 4.0 && bounds.height >= 4.0;
    if show_now {
        let rect = NSRect::new(
            NSPoint::new(main_frame.origin.x + bounds.x, main_frame.origin.y + bounds.y),
            NSSize::new(bounds.width.max(1.0), bounds.height.max(1.0)),
        );
        let _: () = msg_send![child_wk, setFrame: rect];
        let _: () = msg_send![child_wk, setHidden: Bool::NO];
        let _: () = msg_send![child_wk, setUserInteractionEnabled: Bool::YES];
        let superview: Option<Retained<AnyObject>> = msg_send![child_wk, superview];
        if let Some(ref sv) = superview {
            let _: () = msg_send![&**sv, bringSubviewToFront: child_wk];
        }
        if bounds.focus {
            let _: Bool = msg_send![child_wk, becomeFirstResponder];
        }
    } else {
        // Keep non-zero frame off-screen + interaction disabled so background
        // JS timers & page_eval remain responsive without intercepting touches.
        let offscreen = NSRect::new(
            NSPoint::new(-10_000.0, -10_000.0),
            NSSize::new(390.0, 700.0),
        );
        let _: () = msg_send![child_wk, setFrame: offscreen];
        let _: () = msg_send![child_wk, setUserInteractionEnabled: Bool::NO];
        let _: () = msg_send![child_wk, setHidden: Bool::YES];
    }
}

unsafe fn load_url_on_wk(child_wk: *mut AnyObject, url_str: &str) -> Result<(), String> {
    let ns_url_str = NSString::from_str(url_str);
    let ns_url: Option<Retained<AnyObject>> =
        msg_send![class!(NSURL), URLWithString: &*ns_url_str];
    let ns_url = ns_url.ok_or_else(|| format!("invalid NSURL: {url_str}"))?;
    let request: Retained<AnyObject> =
        msg_send![class!(NSURLRequest), requestWithURL: &*ns_url];
    let _nav: Option<Retained<AnyObject>> = msg_send![child_wk, loadRequest: &*request];
    Ok(())
}

pub async fn open(
    window: &tauri::WebviewWindow,
    page_id: String,
    url: String,
    init_script: String,
    bounds: PageBounds,
    ephemeral: bool,
) -> Result<(), String> {
    run_on_main(window, move |main_wk| unsafe {
        let Some(mtm) = MainThreadMarker::new() else {
            return Err("iOS page_session::open must run on main thread".to_string());
        };
        if let Some(existing_wk) = ios_entries()
            .lock()
            .unwrap()
            .get(&page_id)
            .map(|e| e.webview)
        {
            apply_frame_and_visibility(main_wk, existing_wk, &bounds);
            let cur_url: Option<Retained<NSString>> = {
                let u: Option<Retained<AnyObject>> = msg_send![existing_wk, URL];
                u.and_then(|u_ref| msg_send![&*u_ref, absoluteString])
            };
            if cur_url.map(|s| s.to_string()).as_deref() != Some(url.as_str()) {
                load_url_on_wk(existing_wk, &url)?;
            }
            return Ok(());
        }

        let superview: Option<Retained<AnyObject>> = msg_send![main_wk, superview];
        let Some(superview) = superview else {
            return Err("main WKWebView has no superview".to_string());
        };

        let config: Retained<AnyObject> = msg_send![class!(WKWebViewConfiguration), new];
        let _: () = msg_send![&*config, setAllowsInlineMediaPlayback: Bool::YES];
        let data_store: Retained<AnyObject> = if ephemeral {
            msg_send![class!(WKWebsiteDataStore), nonPersistentDataStore]
        } else {
            msg_send![class!(WKWebsiteDataStore), defaultDataStore]
        };
        let _: () = msg_send![&*config, setWebsiteDataStore: &*data_store];

        let ucc: Retained<AnyObject> = msg_send![&*config, userContentController];
        // Inject bridge at WKUserScriptInjectionTimeAtDocumentStart (0) for main frame.
        let ns_init = NSString::from_str(&init_script);
        let script_alloc: *mut AnyObject = msg_send![class!(WKUserScript), alloc];
        let user_script_raw: *mut AnyObject = msg_send![
            script_alloc,
            initWithSource: &*ns_init,
            injectionTime: 0isize,
            forMainFrameOnly: Bool::YES
        ];
        let user_script = Retained::from_raw(user_script_raw)
            .ok_or_else(|| "WKUserScript init returned null".to_string())?;
        let _: () = msg_send![&*ucc, addUserScript: &*user_script];

        let handler_this = OmtIosPageBridgeHandler::alloc(mtm)
            .set_ivars(BridgeIvars { page_id: page_id.clone() });
        let handler: Retained<OmtIosPageBridgeHandler> = msg_send![super(handler_this), init];
        let ns_handler_name = NSString::from_str(SCRIPT_HANDLER_NAME);
        let _: () = msg_send![
            &*ucc,
            addScriptMessageHandler: &*handler,
            name: &*ns_handler_name
        ];

        let initial_frame = NSRect::new(NSPoint::new(-10_000.0, -10_000.0), NSSize::new(390.0, 700.0));
        let wk_alloc: *mut AnyObject = msg_send![class!(WKWebView), alloc];
        let child_wk_raw: *mut AnyObject = msg_send![
            wk_alloc,
            initWithFrame: initial_frame,
            configuration: &*config
        ];
        let child_wk = Retained::from_raw(child_wk_raw)
            .ok_or_else(|| "WKWebView init returned null".to_string())?;
        let ns_ua = NSString::from_str(IOS_SAFARI_USER_AGENT);
        let _: () = msg_send![&*child_wk, setCustomUserAgent: &*ns_ua];
        let _: () = msg_send![&*child_wk, setAllowsBackForwardNavigationGestures: Bool::YES];
        let _: () = msg_send![&*child_wk, setNavigationDelegate: &*handler];

        let _: () = msg_send![&*superview, addSubview: &*child_wk];
        apply_frame_and_visibility(main_wk, Retained::as_ptr(&child_wk) as *mut AnyObject, &bounds);
        load_url_on_wk(Retained::as_ptr(&child_wk) as *mut AnyObject, &url)?;

        ios_entries().lock().unwrap().insert(
            page_id,
            IosPageEntry {
                webview: Retained::into_raw(child_wk),
                user_content_controller: Retained::into_raw(ucc),
                handler: Retained::into_raw(handler),
            },
        );
        Ok(())
    })
    .await
}

pub async fn set_bounds(
    window: &tauri::WebviewWindow,
    page_id: String,
    bounds: PageBounds,
) -> Result<(), String> {
    run_on_main(window, move |main_wk| unsafe {
        let Some(child_wk) = ios_entries()
            .lock()
            .unwrap()
            .get(&page_id)
            .map(|e| e.webview)
        else {
            return Err("page session not open on iOS".to_string());
        };
        apply_frame_and_visibility(main_wk, child_wk, &bounds);
        Ok(())
    })
    .await
}

pub async fn navigate(
    window: &tauri::WebviewWindow,
    page_id: String,
    url: String,
) -> Result<(), String> {
    run_on_main(window, move |_main_wk| unsafe {
        let Some(child_wk) = ios_entries()
            .lock()
            .unwrap()
            .get(&page_id)
            .map(|e| e.webview)
        else {
            return Err("page session not open on iOS".to_string());
        };
        load_url_on_wk(child_wk, &url)
    })
    .await
}

pub async fn reload(window: &tauri::WebviewWindow, page_id: String) -> Result<(), String> {
    run_on_main(window, move |_main_wk| unsafe {
        let Some(child_wk) = ios_entries()
            .lock()
            .unwrap()
            .get(&page_id)
            .map(|e| e.webview)
        else {
            return Err("page session not open on iOS".to_string());
        };
        let _nav: Option<Retained<AnyObject>> = msg_send![child_wk, reload];
        Ok(())
    })
    .await
}

pub async fn history(
    window: &tauri::WebviewWindow,
    page_id: String,
    direction: String,
) -> Result<(), String> {
    run_on_main(window, move |_main_wk| unsafe {
        let Some(child_wk) = ios_entries()
            .lock()
            .unwrap()
            .get(&page_id)
            .map(|e| e.webview)
        else {
            return Err("page session not open on iOS".to_string());
        };
        if direction == "back" {
            let can: bool = msg_send![child_wk, canGoBack];
            if can {
                let _nav: Option<Retained<AnyObject>> = msg_send![child_wk, goBack];
            }
        } else if direction == "forward" {
            let can: bool = msg_send![child_wk, canGoForward];
            if can {
                let _nav: Option<Retained<AnyObject>> = msg_send![child_wk, goForward];
            }
        }
        Ok(())
    })
    .await
}

pub async fn eval_js(
    window: &tauri::WebviewWindow,
    page_id: String,
    script: String,
) -> Result<(), String> {
    run_on_main(window, move |_main_wk| unsafe {
        let Some(child_wk) = ios_entries()
            .lock()
            .unwrap()
            .get(&page_id)
            .map(|e| e.webview)
        else {
            return Err("page session not open on iOS".to_string());
        };
        let ns_script = NSString::from_str(&script);
        let nil: *const AnyObject = std::ptr::null();
        let _: () = msg_send![
            child_wk,
            evaluateJavaScript: &*ns_script,
            completionHandler: nil
        ];
        Ok(())
    })
    .await
}

pub async fn close(window: &tauri::WebviewWindow, page_id: String) -> Result<(), String> {
    run_on_main(window, move |_main_wk| unsafe {
        let removed = ios_entries().lock().unwrap().remove(&page_id);
        let Some(entry) = removed else {
            return Ok(());
        };
        let ns_name = NSString::from_str(SCRIPT_HANDLER_NAME);
        let _: () = msg_send![
            entry.user_content_controller,
            removeScriptMessageHandlerForName: &*ns_name
        ];
        let nil: *const AnyObject = std::ptr::null();
        let _: () = msg_send![entry.webview, setNavigationDelegate: nil];
        let _: () = msg_send![entry.webview, stopLoading];
        let _: () = msg_send![entry.webview, removeFromSuperview];
        let _ = Retained::from_raw(entry.webview);
        let _ = Retained::from_raw(entry.user_content_controller);
        let _ = Retained::from_raw(entry.handler);
        Ok(())
    })
    .await
}
