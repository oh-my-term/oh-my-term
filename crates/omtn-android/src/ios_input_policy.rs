//! Root-pinch guard for the iOS shell (codex pinch hard-truth, first-choice
//! fix; 4.3.36 candidate).
//!
//! 4.3.34 disabled `scrollView.pinchGestureRecognizer` at policy time — a
//! one-shot setter that raced WebKit's own zoom management (the recognizer
//! can be nil then, and re-enabled later). 4.3.35 additionally locked
//! min=max=1 zoom scale — but WebKit's `_updateScrollViewForTransaction`
//! unconditionally rewrites min/max from the viewport configuration on
//! every rendering commit (WKWebViewIOS.mm `setMinimumZoomScale:` /
//! `setMaximumZoomScale:` / `_setZoomEnabledInternal:`; verified on the
//! 26.5 simulator by the PinchProof `range` experiment). Neither approach
//! holds.
//!
//! This guard works at the ARBITRATION layer instead: an app-owned
//! `UIPinchGestureRecognizer` that recognizes pinches itself and, through
//! the dynamic failure dependency (`shouldBeRequiredToFailBy...` returning
//! true for the CURRENT root pinch on every attempt), keeps the WKWebView
//! root pinch from ever recognizing — no matter when or how often WebKit
//! (re)creates or re-enables it. The dependency is re-evaluated by UIKit on
//! every recognition attempt, so it cannot go stale the way one-shot
//! setters do.

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_foundation::NSObject;
use objc2_ui_kit::{
    UIGestureRecognizer, UIGestureRecognizerDelegate, UIPinchGestureRecognizer,
};

#[derive(Debug)]
struct Ivars {
    /// The guarded root scroll view (WKWebView.scrollView). Kept alive and
    /// queried on EVERY arbitration attempt so the identity comparison
    /// always sees the recognizer WebKit has right now — never a cached
    /// object from install time.
    scroll_view: Retained<AnyObject>,
}

define_class!(
    // SAFETY:
    // - The superclass NSObject does not have any subclassing requirements.
    // - `PinchGuardDelegate` does not implement Drop.
    // - MainThreadOnly matches UIGestureRecognizerDelegate, which UIKit
    //   only calls on the main thread.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    struct PinchGuardDelegate;

    impl PinchGuardDelegate {
        // No-op target for the guard recognizer: UIKit requires a working
        // target/action pair for the recognizer to operate, but the guard
        // never scrolls or zooms — recognizing IS the whole job.
        #[unsafe(method(omtPinchGuardNoop:))]
        fn omt_pinch_guard_noop(&self, _recognizer: &UIGestureRecognizer) {}
    }

    unsafe impl NSObjectProtocol for PinchGuardDelegate {}

    unsafe impl UIGestureRecognizerDelegate for PinchGuardDelegate {
        // Dynamic failure dependency: "root pinch must wait for the guard to
        // fail". While the guard is recognizing a pinch (it began, i.e. it
        // did not fail), the root pinch cannot start. UIKit re-asks this on
        // every recognition attempt, so WebKit swapping its recognizer is
        // automatically covered.
        #[unsafe(method(gestureRecognizer:shouldBeRequiredToFailByGestureRecognizer:))]
        fn gestureRecognizer_shouldBeRequiredToFailByGestureRecognizer(
            &self,
            _guard_recognizer: &UIGestureRecognizer,
            other_recognizer: &UIGestureRecognizer,
        ) -> bool {
            let root: Option<Retained<AnyObject>> =
                unsafe { msg_send![&*self.ivars().scroll_view, pinchGestureRecognizer] };
            root.is_some_and(|r| {
                std::ptr::eq(
                    other_recognizer as *const UIGestureRecognizer as *const AnyObject,
                    Retained::as_ptr(&r),
                )
            })
        }

        // The guard must coexist with every other gesture (DOM touches,
        // WebKit's recognizers, local image/terminal pinches) — only the
        // root pinch is made to wait for it.
        #[unsafe(method(gestureRecognizer:shouldRecognizeSimultaneouslyWithGestureRecognizer:))]
        fn gestureRecognizer_shouldRecognizeSimultaneouslyWithGestureRecognizer(
            &self,
            _guard_recognizer: &UIGestureRecognizer,
            _other_recognizer: &UIGestureRecognizer,
        ) -> bool {
            true
        }
    }
);

/// Install the root-pinch guard on the main webview's scroll view. Idempotent:
/// the guard lives for the webview's lifetime (addGestureRecognizer retains
/// it), so repeat calls only refresh the delegate's scroll-view reference —
/// in practice it is installed once from app setup, right after the main
/// window exists.
///
/// MUST be called on the main thread (with_webview provides that).
pub(crate) fn install_root_pinch_guard(scroll_view: &Retained<AnyObject>) {
    use std::ptr;
    use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

    // MainThreadOnly Retained is not Send/Sync, so the process-wide delegate
    // is held as a raw pointer: written once on the main thread, read only
    // from the main thread (UIKit calls delegate methods there). The
    // recognizer itself is retained by the scroll view.
    static DELEGATE_PTR: AtomicPtr<PinchGuardDelegate> = AtomicPtr::new(ptr::null_mut());
    static INSTALLED: AtomicBool = AtomicBool::new(false);

    let Some(mtm) = MainThreadMarker::new() else {
        tracing::warn!("ios_input_policy: pinch guard install off main thread — skipped");
        return;
    };

    let delegate: &PinchGuardDelegate = {
        let existing = DELEGATE_PTR.load(Ordering::SeqCst);
        if existing.is_null() {
            let this = PinchGuardDelegate::alloc(mtm)
                .set_ivars(Ivars { scroll_view: scroll_view.clone() });
            // `init` on NSObject is the conventional completion of alloc.
            let delegate: Retained<PinchGuardDelegate> =
                unsafe { msg_send![super(this), init] };
            let raw = Retained::into_raw(delegate);
            DELEGATE_PTR.store(raw, Ordering::SeqCst);
            // SAFETY: stored above; alive for the process lifetime.
            unsafe { &*raw }
        } else {
            // SAFETY: stored by the single main-thread installer above.
            unsafe { &*existing }
        }
    };

    // Install the guard exactly once per process (app setup runs once, but
    // stay idempotent): a second recognizer would be redundant.
    if INSTALLED.swap(true, Ordering::SeqCst) {
        return;
    }

    let guard: Retained<UIPinchGestureRecognizer> = unsafe {
        UIPinchGestureRecognizer::initWithTarget_action(
            UIPinchGestureRecognizer::alloc(mtm),
            Some(delegate as &AnyObject),
            Some(sel!(omtPinchGuardNoop:)),
        )
    };
    unsafe {
        let _: () = msg_send![&*guard, setCancelsTouchesInView: false];
        let _: () = msg_send![&*guard, setDelaysTouchesBegan: false];
        let _: () = msg_send![&*guard, setDelaysTouchesEnded: false];
        let _: () = msg_send![&*guard, setDelegate: delegate];
        let _: () = msg_send![&*scroll_view, addGestureRecognizer: &*guard];
    }
    tracing::info!("ios_input_policy: root pinch guard installed");
}
