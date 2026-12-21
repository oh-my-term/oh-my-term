//! `open_oauth_session` — OAuth consent surface with automatic return.
//!
//! The system-browser OAuth handoff (Google plan B / Feishu / GitHub) used to
//! ride `open_external_url`, which presents an SFSafariViewController on iOS.
//! SFVC has no dismissal API: after the provider finishes, the shell side
//! already holds the login (the omta poll claims the parked grant), but the
//! "Sign-in complete" page stays sheeted over the app until the user taps
//! Done (TestFlight 3.86.28 field report). ASWebAuthenticationSession is the
//! platform answer: the callback page navigates to `omt-oauth://done?...`
//! when the exchange lands and the OS collapses the sheet itself — the poll
//! design is untouched, no shell-side resume protocol.
//!
//! The scheme is pinned across all four sites (this module, the iOS
//! Info.plist URL type, the AndroidManifest intent-filter, the callback
//! page) by the release repo's shell platform contract test.
//!
//! issue #16 W1-01 step 2 adds a second link under the same scheme:
//! `omt-oauth://callback?code=…&state=…`. The callback page no longer
//! redeems a shell-exchange flow — it hands the code back, and the page
//! that started the flow (the only party holding the flow's poll token)
//! exchanges. This module's completion handler reads the link and emits
//! [`OAUTH_HANDOFF_EVENT`] to the page; the page only acts on a handback
//! whose `state` is the one it is waiting for. Android reads the same link
//! from the Activity intent (OAuthReturn.kt).

/// Custom URL scheme the callback page redirects to on success. ASWAS
/// auto-dismisses on this navigation; Android resolves it through the
/// manifest intent-filter and foregrounds the app over the browser tab.
pub const OAUTH_CALLBACK_SCHEME: &str = "omt-oauth";

/// Read the runtime application ID so Gradle debug and dev-signed release
/// variants agree with their manifest even when Cargo build flags differ.
#[tauri::command]
pub fn android_oauth_dev() -> Result<bool, String> {
    #[cfg(target_os = "android")]
    {
        android_oauth_dev_from_package()
    }
    #[cfg(not(target_os = "android"))]
    {
        Ok(false)
    }
}

#[cfg(target_os = "android")]
fn android_oauth_dev_from_package() -> Result<bool, String> {
    use jni::objects::{JObject, JString};
    use jni::vm::JavaVM;
    use jni::{jni_sig, jni_str};

    let ctx = tauri::tao::platform::android::prelude::main_android_context()
        .filter(|ctx| !ctx.java_vm.is_null() && !ctx.context_jobject.is_null())
        .ok_or_else(|| "Android application context unavailable".to_string())?;
    let vm = unsafe { JavaVM::from_raw(ctx.java_vm as *mut jni::sys::JavaVM) };
    vm.attach_current_thread(|env| -> jni::errors::Result<bool> {
        let activity = unsafe { JObject::from_raw(env, ctx.context_jobject as jni::sys::jobject) };
        let package = env
            .call_method(
                &activity,
                jni_str!("getPackageName"),
                jni_sig!("()Ljava/lang/String;"),
                &[],
            )?
            .l()?;
        let package = JString::cast_local(env, package)?.try_to_string(env)?;
        Ok(package.ends_with(".dev"))
    })
    .map_err(|error| error.to_string())
}

/// Tauri event the iOS shell sends the page with a handback
/// (`shell_bridge.js` `OAUTH_HANDOFF_EVENT`); payload `{ code, state }`.
#[cfg(target_os = "ios")]
const OAUTH_HANDOFF_EVENT: &str = "omt-oauth-handoff";

/// What an `omt-oauth://` link asks the shell to do (issue #16 W1-01 step 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OAuthReturn {
    /// `omt-oauth://callback?code=…&state=…`: hand the code back to the page
    /// waiting for exactly this `state`, which redeems the flow itself.
    Handoff { code: String, state: String },
    /// `omt-oauth://done?…`: the older "bring the app back" hop. Nothing to
    /// deliver; the sheet closing is the whole effect.
    Done,
    /// Anything else under the scheme, or malformed.
    Rejected,
}

#[cfg(any(target_os = "ios", test))]
const OAUTH_RETURN_SCHEME: &str = "omt-oauth://";
#[cfg(any(target_os = "ios", test))]
const OAUTH_RETURN_MAX_CHARS: usize = 16384;
/// Same bound as the exchange endpoint's `code` field.
#[cfg(any(target_os = "ios", test))]
const OAUTH_CODE_MAX_BYTES: usize = 4096;

/// Parse an `omt-oauth://` return link. Any app or web page can open the
/// scheme, so this is strict on purpose: exact parameter names, exactly one
/// `code` and one `state`, nothing else, and both values in the shape the
/// page and omts accept. Mirrors OAuthReturn.kt (Android); keep the two in
/// step.
#[cfg(any(target_os = "ios", test))]
pub fn parse_oauth_return(link: &str) -> OAuthReturn {
    // Shorter than the scheme is not the scheme: a bare "omt-oauth:" from a
    // page in the session must not reach the slice below (issue #16, review
    // oauth-sar-r1).
    if link.len() < OAUTH_RETURN_SCHEME.len() || link.len() > OAUTH_RETURN_MAX_CHARS {
        return OAuthReturn::Rejected;
    }
    // The whole link must be printable ASCII: browsers percent-encode
    // everything else, so raw non-ASCII, control characters or whitespace
    // mean the link was not built by the callback page.
    if !link.bytes().all(|b| (0x21..=0x7E).contains(&b)) {
        return OAuthReturn::Rejected;
    }
    if !link[..OAUTH_RETURN_SCHEME.len()].eq_ignore_ascii_case(OAUTH_RETURN_SCHEME) {
        return OAuthReturn::Rejected;
    }
    let rest = &link[OAUTH_RETURN_SCHEME.len()..];
    let host_end = rest.find(['?', '/', '#']).unwrap_or(rest.len());
    let (host, tail) = rest.split_at(host_end);
    if host.eq_ignore_ascii_case("done") {
        // The older hop never carried anything; keep accepting every shape.
        OAuthReturn::Done
    } else if host.eq_ignore_ascii_case("callback") {
        parse_callback_tail(tail)
    } else {
        OAuthReturn::Rejected
    }
}

#[cfg(any(target_os = "ios", test))]
fn parse_callback_tail(tail: &str) -> OAuthReturn {
    // Exactly "?query": a path, a fragment or a bare host is not the shape.
    let Some(query) = tail.strip_prefix('?') else {
        return OAuthReturn::Rejected;
    };
    if query.contains('#') {
        return OAuthReturn::Rejected;
    }
    let mut code: Option<&str> = None;
    let mut state: Option<&str> = None;
    for pair in query.split('&') {
        // A parameter needs a name and a '='; anything but our two names is
        // not ours to interpret.
        let Some((name, value)) = pair.split_once('=') else {
            return OAuthReturn::Rejected;
        };
        if name.is_empty() {
            return OAuthReturn::Rejected;
        }
        match name {
            "code" => {
                if code.replace(value).is_some() {
                    return OAuthReturn::Rejected;
                }
            }
            "state" => {
                if state.replace(value).is_some() {
                    return OAuthReturn::Rejected;
                }
            }
            _ => return OAuthReturn::Rejected,
        }
    }
    let (Some(raw_code), Some(raw_state)) = (code, state) else {
        return OAuthReturn::Rejected;
    };
    // The state is hex already; a percent-encoded one is not the page's.
    if raw_state.len() != 64 || !raw_state.bytes().all(|b| b.is_ascii_hexdigit()) {
        return OAuthReturn::Rejected;
    }
    let Some(decoded) = percent_decode_strict(raw_code) else {
        return OAuthReturn::Rejected;
    };
    // After decoding: RFC 3986 path/query characters minus the percent sign
    // (a value cannot hide a second encoding round), which also rules out
    // control characters and anything non-ASCII.
    if decoded.is_empty()
        || decoded.len() > OAUTH_CODE_MAX_BYTES
        || !decoded.iter().all(|&b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'-' | b'.' | b'_' | b'~' | b'!' | b'$' | b'&' | b'\'' | b'(' | b')' | b'*' | b'+'
                        | b',' | b';' | b'=' | b':' | b'@' | b'/' | b'?'
                )
        })
    {
        return OAuthReturn::Rejected;
    }
    let Ok(code) = String::from_utf8(decoded) else {
        return OAuthReturn::Rejected;
    };
    OAuthReturn::Handoff { code, state: raw_state.to_string() }
}

/// Strict UTF-8 percent-decoding; `+` stays a literal `+`. `None` = malformed.
#[cfg(any(target_os = "ios", test))]
fn percent_decode_strict(raw: &str) -> Option<Vec<u8>> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'%' {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        // Two hex digits must follow.
        let hi = bytes.get(i + 1).and_then(|b| (*b as char).to_digit(16))?;
        let lo = bytes.get(i + 2).and_then(|b| (*b as char).to_digit(16))?;
        out.push((hi as u8) << 4 | lo as u8);
        i += 3;
    }
    Some(out)
}

/// Validate the authorize URL before handing it to the OS surface.
pub fn validate_authorize_url(url: &str) -> Result<url::Url, String> {
    let parsed: url::Url = url.parse().map_err(|e: url::ParseError| e.to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("authorize URL must use http:// or https://".to_string());
    }
    Ok(parsed)
}

#[tauri::command]
pub async fn open_oauth_session(app: tauri::AppHandle, url: String) -> Result<(), String> {
    validate_authorize_url(&url)?;
    #[cfg(target_os = "ios")]
    {
        // UIKit plumbing (session construction + presentation anchor) must
        // run on the main thread. run_on_main_thread's closure cannot return
        // an error, so the outcome rides a channel back out; the wait is
        // bounded so a wedged main queue degrades to an error instead of
        // hanging the sign-in flow.
        let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
        // The completion handler below needs the handle to emit the handback.
        let session_app = app.clone();
        app.run_on_main_thread(move || {
            let _ = tx.send(open_via_aswebauthentication_session(&url, session_app));
        })
        .map_err(|e| e.to_string())?;
        match rx.recv_timeout(std::time::Duration::from_secs(2)) {
            Ok(res) => res,
            Err(_) => Err("OAuth session did not start (main thread busy)".to_string()),
        }
    }
    #[cfg(target_os = "android")]
    {
        // Same ACTION_VIEW handoff as open_external_url: the user signs in
        // in their browser, and the callback page's scheme hop resolves the
        // manifest intent-filter, foregrounding the app over the tab.
        let _ = &app;
        tokio::task::spawn_blocking(move || super::external_url::open_via_intent(&url))
            .await
            .map_err(|e| e.to_string())??;
        Ok(())
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    {
        let _ = &app;
        Err("open_oauth_session is a mobile-shell command".to_string())
    }
}

// define_class!'s `unsafe impl` matcher only accepts a bare protocol
// ident, so the protocol conformance is imported instead of path-qualified.
#[cfg(target_os = "ios")]
use objc2::define_class;
#[cfg(target_os = "ios")]
use objc2::runtime::NSObjectProtocol;
#[cfg(target_os = "ios")]
use objc2_authentication_services::ASWebAuthenticationPresentationContextProviding;

#[cfg(target_os = "ios")]
mod imp {
    pub use block2::RcBlock;
    pub use objc2::rc::Retained;
    pub use objc2::runtime::{NSObject, ProtocolObject};
    pub use objc2::{msg_send, AnyThread, ClassType, MainThreadMarker};
    pub use objc2_authentication_services::ASWebAuthenticationSession;
    pub use objc2_foundation::{NSArray, NSError, NSSet, NSString, NSURL};
    pub use objc2_ui_kit::UIApplication;
    pub use std::cell::RefCell;
}

#[cfg(target_os = "ios")]
fn open_via_aswebauthentication_session(url: &str, app: tauri::AppHandle) -> Result<(), String> {
    use imp::{
        ASWebAuthenticationSession, AnyThread, MainThreadMarker, NSError, NSString, ProtocolObject,
        RcBlock, RefCell, Retained, NSURL,
    };

    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;

    // Bail BEFORE constructing anything if there is nothing to sheet over —
    // presentationAnchorForWebAuthenticationSession must not return nil.
    if unsafe { foreground_window(mtm) }.is_none() {
        return Err("no foreground window to present the OAuth sheet".to_string());
    }

    // The session must be retained for as long as it is presented, or iOS
    // tears it down and the completion fires as a cancellation. The provider
    // is a WEAK property, so it is retained alongside. Everything here runs
    // on the main thread (run_on_main_thread caller + completion blocks), so
    // a plain thread_local is the whole store.
    thread_local! {
        static CURRENT: RefCell<Option<(Retained<ASWebAuthenticationSession>, Retained<PresentationAnchor>)>> =
            RefCell::new(None);
    }

    let ns_url = NSURL::URLWithString(&NSString::from_str(url))
        .ok_or_else(|| "authorize URL is not parseable by NSURL".to_string())?;

    // Fired when the page navigates to the callback scheme (success) or the
    // user/system cancels. Either way the session is done — drop the retain
    // so the next sign-in starts clean.
    let completion = RcBlock::new(move |callback_url: *mut NSURL, _error: *mut NSError| {
        CURRENT.with(|cell| *cell.borrow_mut() = None);
        // issue #16 W1-01 step 2: `omt-oauth://callback?code=…&state=…` —
        // the code goes to the page that started the flow (it alone holds
        // the poll token omts demands). The link proves nothing by itself:
        // the page only acts on the state it is waiting for.
        if callback_url.is_null() {
            return;
        }
        let link = unsafe { (&*callback_url).absoluteString() }
            .map(|s| s.to_string())
            .unwrap_or_default();
        if let OAuthReturn::Handoff { code, state } = parse_oauth_return(&link) {
            let _ = tauri::Emitter::emit(
                &app,
                OAUTH_HANDOFF_EVENT,
                serde_json::json!({ "code": code, "state": state }),
            );
        }
    });
    // Block ownership transfers to the session (it copies). Matches the
    // generated ASWebAuthenticationSessionCompletionHandler alias exactly.
    let completion: *mut block2::DynBlock<dyn Fn(*mut NSURL, *mut NSError)> =
        RcBlock::into_raw(completion) as *mut _;

    // Scheme-based init is "deprecated" upstream in favor of
    // ASWebAuthenticationSessionCallback — but that class needs iOS 17.4+,
    // while the scheme form covers every iOS we ship (min 15).
    #[allow(deprecated)]
    let session = unsafe {
        ASWebAuthenticationSession::initWithURL_callbackURLScheme_completionHandler(
            ASWebAuthenticationSession::alloc(),
            &ns_url,
            Some(&NSString::from_str(OAUTH_CALLBACK_SCHEME)),
            completion,
        )
    };

    let provider = PresentationAnchor::new(mtm);
    unsafe {
        session.setPresentationContextProvider(Some(ProtocolObject::from_ref(&*provider)));
        if !session.start() {
            return Err("ASWebAuthenticationSession failed to start".to_string());
        }
    }
    CURRENT.with(|cell| *cell.borrow_mut() = Some((session, provider)));
    Ok(())
}

/// The window to sheet over: the foreground-active scene's first window
/// (single-window tauri app — tao's UIWindow). Raw `msg_send!` on purpose:
/// the typed objc2-ui-kit route would drag in a long per-class feature list
/// for four messages.
#[cfg(target_os = "ios")]
unsafe fn foreground_window(
    _mtm: imp::MainThreadMarker,
) -> Option<imp::Retained<objc2_ui_kit::UIWindow>> {
    use imp::{msg_send, ClassType, NSArray, NSObject, NSSet, Retained, UIApplication};

    /// UISceneActivationStateForegroundActive.
    const FOREGROUND_ACTIVE: isize = 0;

    let app: Retained<NSObject> = unsafe { msg_send![UIApplication::class(), sharedApplication] };
    let scenes: Retained<NSSet> = unsafe { msg_send![&*app, connectedScenes] };
    let all: Retained<NSArray> = unsafe { msg_send![&*scenes, allObjects] };
    let count: usize = unsafe { msg_send![&*all, count] };
    for i in 0..count {
        let scene: Retained<NSObject> = unsafe { msg_send![&*all, objectAtIndex: i] };
        let state: isize = unsafe { msg_send![&*scene, activationState] };
        if state != FOREGROUND_ACTIVE {
            continue;
        }
        let windows: Retained<NSArray> = unsafe { msg_send![&*scene, windows] };
        let window: *mut objc2_ui_kit::UIWindow = unsafe { msg_send![&*windows, firstObject] };
        if window.is_null() {
            continue;
        }
        // firstObject returns a non-owning (autoreleased) reference —
        // retain_autoreleased turns it into an owned Retained (no-op retain
        // when the runtime didn't mark it autoreleased).
        return unsafe { Retained::retain_autoreleased(window) };
    }
    None
}

// `ASWebAuthenticationPresentationContextProviding` — hands the session the
// window to sheet over. The generated trait declares the anchor method
// macOS-only (upstream cfg artifact): on iOS the trait is a marker, and the
// required selector is declared as a plain method below — dropping it would
// make -start fail at runtime with an unrecognized-selector crash.
#[cfg(target_os = "ios")]
define_class!(
    #[unsafe(super(objc2::runtime::NSObject))]
    #[thread_kind = objc2::MainThreadOnly]
    #[name = "OMTOAuthPresentationAnchor"]
    struct PresentationAnchor;

    unsafe impl NSObjectProtocol for PresentationAnchor {}

    unsafe impl ASWebAuthenticationPresentationContextProviding for PresentationAnchor {}

    impl PresentationAnchor {
        // method_id (not method): object returns go through the Retained
        // return machinery, which the plain `method` attribute can't encode.
        // Selector-named method — the camelCase IS the ObjC contract.
        #[allow(non_snake_case)]
        #[unsafe(method_id(presentationAnchorForWebAuthenticationSession:))]
        unsafe fn presentationAnchorForWebAuthenticationSession(
            &self,
            _session: *mut objc2_authentication_services::ASWebAuthenticationSession,
        ) -> imp::Retained<objc2_ui_kit::UIWindow> {
            use imp::MainThreadMarker;

            let mtm = MainThreadMarker::new()
                .expect("presentation anchor queried off the main thread");
            unsafe { foreground_window(mtm) }.expect("OAuth sheet lost its presentation window")
        }
    }
);

#[cfg(target_os = "ios")]
impl PresentationAnchor {
    fn new(mtm: imp::MainThreadMarker) -> imp::Retained<Self> {
        use imp::msg_send;

        unsafe { msg_send![mtm.alloc::<Self>(), init] }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_scheme_is_stable() {
        assert_eq!(OAUTH_CALLBACK_SCHEME, "omt-oauth");
    }

    const STATE: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn handoff(code: &str) -> OAuthReturn {
        OAuthReturn::Handoff { code: code.to_string(), state: STATE.to_string() }
    }

    fn rejected(link: &str) {
        assert_eq!(parse_oauth_return(link), OAuthReturn::Rejected, "{link}");
    }

    #[test]
    fn oauth_return_hands_code_and_state_back() {
        let handback = |code: &str| format!("omt-oauth://callback?code={code}&state={STATE}");
        assert_eq!(parse_oauth_return(&handback("abc.DEF-_~")), handoff("abc.DEF-_~"));
        // Percent-decoded like the page encoded it; '+' is a literal plus.
        assert_eq!(
            parse_oauth_return(&handback("x%2Fy%3Fa%3Db%26c%3Dd%2Be")),
            handoff("x/y?a=b&c=d+e")
        );
        assert_eq!(parse_oauth_return(&handback("a+b")), handoff("a+b"));
        assert_eq!(parse_oauth_return(&handback("%2f")), handoff("/"));
        // Scheme and host are matched ignoring case.
        assert_eq!(
            parse_oauth_return(&format!("OMT-OAUTH://Callback?code=c&state={STATE}")),
            handoff("c")
        );
    }

    #[test]
    fn oauth_return_keeps_an_upper_case_hex_state_as_sent() {
        let upper = "ABCDEF0123456789".repeat(4);
        assert_eq!(
            parse_oauth_return(&format!("omt-oauth://callback?code=c&state={upper}")),
            OAuthReturn::Handoff { code: "c".to_string(), state: upper }
        );
    }

    #[test]
    fn oauth_return_code_bound_is_on_decoded_bytes() {
        let max = "a".repeat(4096);
        assert_eq!(parse_oauth_return(&format!("omt-oauth://callback?code={max}&state={STATE}")), handoff(&max));
        rejected(&format!("omt-oauth://callback?code={max}a&state={STATE}"));
        // One escaped byte counts once, and a fully escaped legal code is
        // not cut off by the whole-link bound.
        let mixed = format!("{}{}", "%2F".repeat(1024), "a".repeat(3072));
        assert_eq!(
            parse_oauth_return(&format!("omt-oauth://callback?code={mixed}&state={STATE}")),
            handoff(&format!("{}{}", "/".repeat(1024), "a".repeat(3072)))
        );
        let full = "%2F".repeat(4096);
        assert_eq!(
            parse_oauth_return(&format!("omt-oauth://callback?code={full}&state={STATE}")),
            handoff(&"/".repeat(4096))
        );
    }

    #[test]
    fn oauth_return_done_hop_is_recognised_and_carries_nothing() {
        assert_eq!(parse_oauth_return("omt-oauth://done?state=STATE"), OAuthReturn::Done);
        assert_eq!(parse_oauth_return("omt-oauth://done"), OAuthReturn::Done);
        assert_eq!(parse_oauth_return("OMT-OAUTH://DONE?x=1"), OAuthReturn::Done);
    }

    #[test]
    fn oauth_return_rejects_other_schemes_and_hosts() {
        for link in [
            format!("https://callback?code=c&state={STATE}"),
            format!("omt-oauths://callback?code=c&state={STATE}"),
            format!("xomt-oauth://callback?code=c&state={STATE}"),
            format!("omt-oauth://cb?code=c&state={STATE}"),
            String::from("omt-oauth://"),
            format!("omt-oauth://callback.evil?code=c&state={STATE}"),
            format!("omt-oauth://user@callback?code=c&state={STATE}"),
            format!("omt-oauth://callback:443?code=c&state={STATE}"),
            format!("omt-oauth://%63allback?code=c&state={STATE}"),
        ] {
            rejected(&link);
        }
    }

    #[test]
    fn oauth_return_links_shorter_than_the_scheme_are_rejected_without_panicking() {
        for link in ["", "x", "omt-oauth", "omt-oauth:", "OMT-OAUTH:", "omt-oauth:/"] {
            rejected(link);
        }
    }

    #[test]
    fn oauth_return_callback_needs_exactly_a_query() {
        for link in [
            String::from("omt-oauth://callback"),
            String::from("omt-oauth://callback?"),
            String::from("omt-oauth://callback/"),
            format!("omt-oauth://callback/x?code=c&state={STATE}"),
            format!("omt-oauth://callback?code=c&state={STATE}#frag"),
            format!("omt-oauth://callback?code=c&state={STATE}/"),
        ] {
            rejected(&link);
        }
    }

    #[test]
    fn oauth_return_parameter_names_are_exact_and_each_appears_once() {
        for link in [
            format!("omt-oauth://callback?state={STATE}"),
            String::from("omt-oauth://callback?code=c"),
            format!("omt-oauth://callback?code=c1&code=c2&state={STATE}"),
            format!("omt-oauth://callback?code=c&state={STATE}&state={STATE}"),
            format!("omt-oauth://callback?code=c&state={STATE}&x=1"),
            format!("omt-oauth://callback?code=c&state={STATE}&"),
            format!("omt-oauth://callback?code=c&state={STATE}&&"),
            format!("omt-oauth://callback?Code=c&state={STATE}"),
            format!("omt-oauth://callback?code=c&STATE={STATE}"),
            format!("omt-oauth://callback?authCode=c&state={STATE}"),
            format!("omt-oauth://callback?code&state={STATE}"),
            format!("omt-oauth://callback?=c&state={STATE}"),
            format!("omt-oauth://callback?====&state={STATE}"),
            String::from("omt-oauth://callback?&&&&"),
            format!("omt-oauth://callback?code=c&state={STATE}?"),
        ] {
            rejected(&link);
        }
    }

    #[test]
    fn oauth_return_state_must_be_plain_hex() {
        let states = [String::new(), "g".repeat(64), "z".repeat(64), "0".repeat(63), "0".repeat(65)];
        for state in &states {
            rejected(&format!("omt-oauth://callback?code=c&state={state}"));
        }
        rejected(&format!("omt-oauth://callback?code=c&state=%30{}", &STATE[1..]));
        rejected(&format!("omt-oauth://callback?code=c&state={STATE}%00"));
    }

    #[test]
    fn oauth_return_code_must_be_plain_path_query_text() {
        for code in [
            "", "a%25b", "a%zz", "a%2", "%", "%FF", "%C3", "a%0Ab", "a%00b", "a%3Cscript%3E",
            "a%22b", "a%5Cb", "a%20b", "%C3%A9", "a%23b", "a%5Bb",
        ] {
            rejected(&format!("omt-oauth://callback?code={code}&state={STATE}"));
        }
    }

    #[test]
    fn oauth_return_link_itself_must_be_printable_ascii() {
        for link in [
            format!(" omt-oauth://callback?code=c&state={STATE}"),
            format!("omt-oauth://callback?code=c&state={STATE} "),
            format!("omt-oauth://callback?code=c\n&state={STATE}"),
            format!("omt-oauth://callback?code=\u{e9}&state={STATE}"),
            format!("omt-oauth://callback?code=c&state={STATE}\0"),
            format!("omt-oauth://callback?code={}&state={STATE}", "a".repeat(16384)),
        ] {
            rejected(&link);
        }
    }

    #[test]
    fn rejects_non_web_authorize_urls() {
        assert!(validate_authorize_url("https://accounts.google.com/o/oauth2/auth?x=1").is_ok());
        assert!(validate_authorize_url("javascript:alert(1)").is_err());
        assert!(validate_authorize_url("omt-oauth://done").is_err());
        assert!(validate_authorize_url("").is_err());
    }
}
