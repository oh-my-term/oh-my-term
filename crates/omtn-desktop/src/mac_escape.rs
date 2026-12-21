use block2::RcBlock;
use objc2::{runtime::NSObjectProtocol, MainThreadMarker};
use objc2_app_kit::{
    NSApplication, NSEvent, NSEventMask, NSEventModifierFlags, NSView, NSWindow, NSWindowStyleMask,
};
use std::ptr::NonNull;

// Focus can be on the window or a WebKit child instead of WKWebView.
// Each terminal window hosts a single web view. Never replay the event
// through NSWindow, which would interpret Escape as leaving full screen.
fn deliver_to_webview(view: &NSView, event: &NSEvent) -> bool {
    if view.isKindOfClass(objc2::class!(WKWebView)) {
        view.keyDown(event);
        return true;
    }
    let children = view.subviews();
    (0..children.count()).any(|i| deliver_to_webview(&children.objectAtIndex(i), event))
}

// AppKit normally consumes Escape before WKWebView can deliver it to xterm.
pub(super) fn install(is_terminal: impl Fn(&NSWindow) -> bool + 'static) {
    let handler = RcBlock::new(move |ptr: NonNull<NSEvent>| {
        // AppKit guarantees the event lives for the duration of this callback.
        let event = unsafe { ptr.as_ref() };
        let modified = NSEventModifierFlags::Command
            | NSEventModifierFlags::Control
            | NSEventModifierFlags::Shift
            | NSEventModifierFlags::Option;
        if event.keyCode() != 53 || event.modifierFlags().intersects(modified) {
            return ptr.as_ptr();
        }
        let Some(window) = MainThreadMarker::new().and_then(|main| {
            event
                .window(main)
                .or_else(|| NSApplication::sharedApplication(main).keyWindow())
        }) else {
            return ptr.as_ptr();
        };
        if window.styleMask().contains(NSWindowStyleMask::FullScreen)
            && window.attachedSheet().is_none()
            && is_terminal(&window)
        {
            if let Some(view) = window.contentView() {
                deliver_to_webview(&view, event);
            }
            return std::ptr::null_mut();
        }
        ptr.as_ptr()
    });
    // AppKit copies the block. The monitor stays installed for the app lifetime.
    unsafe {
        let _ =
            NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &handler);
    }
}
