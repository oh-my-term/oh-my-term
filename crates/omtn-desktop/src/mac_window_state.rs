#[cfg(target_os = "macos")]
#[path = "mac_escape.rs"]
mod escape;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub(crate) struct Frame {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl Frame {
    fn valid(self) -> bool {
        [self.x, self.y, self.width, self.height]
            .into_iter()
            .all(f64::is_finite)
            && (1.0..=10_000.0).contains(&self.width)
            && (1.0..=10_000.0).contains(&self.height)
    }

    /// Keep a window on its display, or move it into the current primary
    /// display's work area when the original display has been disconnected.
    fn fit(self, work_areas: &[Frame]) -> Self {
        if !self.valid() {
            return self;
        }
        let overlap = |area: Frame| {
            let width = (self.x + self.width).min(area.x + area.width) - self.x.max(area.x);
            let height = (self.y + self.height).min(area.y + area.height) - self.y.max(area.y);
            width.max(0.0) * height.max(0.0)
        };
        let valid = work_areas.iter().copied().filter(|area| area.valid());
        let title_visible = valid.clone().any(|area| {
            self.x + self.width.min(64.0) >= area.x
                && self.x < area.x + area.width
                && self.y + 44.0 > area.y
                && self.y < area.y + area.height
        });
        // Preserve intentional multi-display placement when the monitors are
        // still present. Clamp only when the saved frame is mostly offscreen.
        if title_visible
            && valid.clone().map(overlap).sum::<f64>() >= self.width * self.height * 0.85
        {
            return self;
        }
        let Some(area) = valid.reduce(|best, area| {
            if overlap(area) > overlap(best) {
                area
            } else {
                best
            }
        }) else {
            return self;
        };
        let width = self.width.min(area.width);
        let height = self.height.min(area.height);
        Self {
            x: self
                .x
                .clamp(area.x, (area.x + area.width - width).max(area.x)),
            y: self
                .y
                .clamp(area.y, (area.y + area.height - height).max(area.y)),
            width,
            height,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(crate) struct SavedWindow {
    pub(crate) label: String,
    pub(crate) profile_id: String,
    pub(crate) split_layout: Option<String>,
    frame: Option<Frame>,
    fullscreen: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fullscreen_display: Option<String>,
}

fn normal_window_number(label: &str) -> Option<u64> {
    let suffix = label.strip_prefix("terminal-")?;
    if suffix.is_empty() || !suffix.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let number = suffix.parse::<u64>().ok()?;
    (number >= 2 && number <= i32::MAX as u64 && suffix == number.to_string()).then_some(number)
}

/// True when a saved window entry from `mac-window-layout.json` is valid to
/// restore on startup. Includes `main`, numbered normal windows (`terminal-N`),
/// Split View windows (`terminal-split-*` with a valid layout ID), and
/// standalone Osan windows (`terminal-agent-<profile_id>`).
fn retain_saved_window(entry: &SavedWindow) -> bool {
    let layout_valid = entry
        .split_layout
        .as_deref()
        .is_none_or(crate::valid_split_layout_id);
    let is_agent = entry
        .label
        .strip_prefix("terminal-agent-")
        .is_some_and(|rest| !rest.is_empty());
    layout_valid
        && (entry.label == "main"
            || normal_window_number(&entry.label).is_some()
            || (is_agent && entry.split_layout.is_none())
            || (crate::split_window_layout(&entry.label).is_some()
                && entry.split_layout.is_some()))
}

/// True when the saved Mac window layout contains at least one window and
/// `"main"` is NOT among them (for example the user manually closed `"main"`
/// and kept only Split View windows or another terminal window open at quit).
/// Startup should reopen ONLY those saved windows without resurrecting `"main"`.
fn saved_without_main(saved: &[SavedWindow]) -> bool {
    !saved.is_empty() && saved.iter().all(|entry| entry.label != "main")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuitPressAction {
    Arm,
    Quit,
}

#[derive(Default)]
pub(crate) struct MacQuitGuard {
    armed_at: Option<std::time::Instant>,
}

impl MacQuitGuard {
    pub(crate) const CONFIRM_WINDOW: std::time::Duration = std::time::Duration::from_millis(1500);

    pub(crate) fn on_press(&mut self, now: std::time::Instant) -> QuitPressAction {
        if self
            .armed_at
            .is_some_and(|prev| now.saturating_duration_since(prev) <= Self::CONFIRM_WINDOW)
        {
            self.armed_at = None;
            QuitPressAction::Quit
        } else {
            self.armed_at = Some(now);
            QuitPressAction::Arm
        }
    }
}

/// Filter collected terminal windows before writing `mac-window-layout.json`.
/// When at least one non-hidden terminal window is open (for example two
/// dedicated Split View windows while `"main"` was hidden to the tray), drop
/// hidden-to-tray windows so restarting does not resurrect a hidden normal
/// window alongside the Split View windows. If EVERY window was hidden to the
/// tray (e.g. closing the last window and then quitting from the tray), keep
/// them so the next launch still restores a window.
fn filter_windows_for_save(entries: Vec<(SavedWindow, bool)>) -> Vec<SavedWindow> {
    let has_non_hidden = entries.iter().any(|(_, hidden)| !*hidden);
    let mut saved: Vec<SavedWindow> = entries
        .into_iter()
        .filter(|(_, hidden)| !has_non_hidden || !*hidden)
        .map(|(entry, _)| entry)
        .collect();
    saved.sort_by(|left, right| left.label.cmp(&right.label));
    saved
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use block2::RcBlock;
    use dispatch2::{DispatchQueue, DispatchTime};
    use objc2::rc::Retained;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{
        NSApplicationWillTerminateNotification, NSScreen, NSWindow,
        NSWindowDidChangeScreenNotification, NSWindowDidEnterFullScreenNotification,
        NSWindowDidExitFullScreenNotification, NSWindowStyleMask, NSWindowTabbingMode,
    };
    use objc2_core_foundation::{CFRetained, CFUUID};
    use objc2_foundation::{
        NSNotification, NSNotificationCenter, NSNumber, NSOperationQueue, NSPoint, NSRect, NSSize,
        NSString,
    };
    use std::collections::{HashMap, HashSet, VecDeque};
    use std::path::PathBuf;
    use std::ptr::NonNull;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::Mutex;
    use std::time::Duration;
    use tauri::{AppHandle, LogicalPosition, LogicalSize, Manager, Runtime, WebviewWindow, Window};

    pub(crate) struct Placement {
        frame: Option<Frame>,
        fullscreen: bool,
        fullscreen_display: Option<String>,
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn CGDisplayCreateUUIDFromDisplayID(display: u32) -> Option<NonNull<CFUUID>>;
    }

    fn display_uuid(screen: &NSScreen) -> Option<String> {
        let number = screen
            .deviceDescription()
            .objectForKey(&NSString::from_str("NSScreenNumber"))?
            .downcast::<NSNumber>()
            .ok()?;
        // The Create API transfers ownership of the returned CFUUID.
        let uuid = unsafe {
            CFRetained::from_raw(CGDisplayCreateUUIDFromDisplayID(number.unsignedIntValue())?)
        };
        Some(CFUUID::new_string(None, Some(&uuid))?.to_string())
    }

    fn native_window(window: &WebviewWindow, _main: MainThreadMarker) -> Option<&NSWindow> {
        // The Tauri window handle keeps the NSWindow alive while we read its screen.
        unsafe { window.ns_window().ok()?.cast::<NSWindow>().as_ref() }
    }

    fn current_display(window: &WebviewWindow) -> Option<String> {
        let screen = native_window(window, MainThreadMarker::new()?)?.screen()?;
        display_uuid(&screen)
    }

    fn show_cmd_q_confirm_toast(window: &WebviewWindow) {
        let script = r#"(function(){
            try {
                var id = '__omtCmdQToast';
                var el = document.getElementById(id);
                if (!el) {
                    el = document.createElement('div');
                    el.id = id;
                    el.setAttribute('role', 'status');
                    el.setAttribute('aria-live', 'polite');
                    Object.assign(el.style, {
                        position: 'fixed',
                        top: '42px',
                        left: '50%',
                        transform: 'translateX(-50%)',
                        zIndex: '2147483647',
                        padding: '10px 18px',
                        borderRadius: '10px',
                        background: 'rgba(24, 24, 28, 0.92)',
                        color: '#f5f5f7',
                        border: '1px solid rgba(255, 255, 255, 0.14)',
                        boxShadow: '0 10px 28px rgba(0, 0, 0, 0.38)',
                        fontFamily: '-apple-system, BlinkMacSystemFont, "SF Pro Text", sans-serif',
                        fontSize: '13px',
                        fontWeight: '500',
                        letterSpacing: '0.01em',
                        pointerEvents: 'none',
                        opacity: '0',
                        transition: 'opacity 140ms ease',
                        backdropFilter: 'blur(12px)',
                        webkitBackdropFilter: 'blur(12px)',
                    });
                    document.body.appendChild(el);
                }
                var lang = (document.documentElement.lang || navigator.language || '').toLowerCase();
                el.textContent = lang.startsWith('zh')
                    ? '再按一次 ⌘Q 退出 Oh My Term'
                    : 'Press ⌘Q again to quit Oh My Term';
                requestAnimationFrame(function(){ el.style.opacity = '1'; });
                clearTimeout(window.__omtCmdQToastTimer);
                window.__omtCmdQToastTimer = setTimeout(function(){
                    var node = document.getElementById(id);
                    if (!node) return;
                    node.style.opacity = '0';
                    setTimeout(function(){
                        if (node.style.opacity === '0' && node.parentNode) node.parentNode.removeChild(node);
                    }, 180);
                }, 1500);
            } catch (_) {}
        })();"#;
        let _ = window.eval(script);
    }

    fn handle_cmd_q(app: &AppHandle) {
        let visible_target = app
            .webview_windows()
            .into_iter()
            .filter(|(_, w)| w.is_visible().unwrap_or(false))
            .collect::<Vec<_>>();
        let target_window = visible_target
            .iter()
            .find(|(_, w)| w.is_focused().unwrap_or(false))
            .or_else(|| visible_target.first())
            .map(|(_, w)| w.clone());
        let Some(window) = target_window else {
            save(app);
            app.exit(0);
            return;
        };
        let action = app
            .state::<WindowState>()
            .quit_guard
            .lock()
            .unwrap()
            .on_press(std::time::Instant::now());
        match action {
            QuitPressAction::Arm => show_cmd_q_confirm_toast(&window),
            QuitPressAction::Quit => {
                save(app);
                app.exit(0);
            }
        }
    }

    pub(crate) fn observe_screen_transitions(app: &AppHandle) {
        let windows = app.clone();
        let quit_app = app.clone();
        super::escape::install(
            move |native| {
                windows.webview_windows().into_iter().any(|(label, window)| {
                    crate::is_terminal_window(&label)
                        && window.ns_window().is_ok_and(|ptr| std::ptr::eq(ptr.cast(), native))
                })
            },
            move || handle_cmd_q(&quit_app),
        );
        let screen_app = app.clone();
        let terminate_app = app.clone();
        let handler = RcBlock::new(move |notification: NonNull<NSNotification>| {
            let Some(native) = (unsafe { notification.as_ref() }).object() else {
                return;
            };
            let entered_fullscreen =
                unsafe { &*notification.as_ref().name() == NSWindowDidEnterFullScreenNotification };
            let native = Retained::as_ptr(&native) as usize;
            let app = screen_app.clone();
            // AppKit can post this while Tauri is still creating the window.
            DispatchQueue::main().exec_async(move || {
                if let Some((_, window)) =
                    app.webview_windows().into_iter().find(|(label, window)| {
                        crate::is_terminal_window(label)
                            && window
                                .ns_window()
                                .is_ok_and(|handle| handle as usize == native)
                    })
                {
                    if entered_fullscreen {
                        finish_fullscreen_restore(&app, window.label());
                    }
                    if let Ok(fullscreen) = window.is_fullscreen() {
                        let _ = window.eval(format!("window.__omtMacFullscreen = {fullscreen}"));
                    }
                    let _ =
                        window.eval("window.dispatchEvent(new Event('omt:mac-screen-transition'))");
                    schedule_persist(&app);
                }
            });
        });
        let terminate_handler = RcBlock::new(move |_notification: NonNull<NSNotification>| {
            // AppKit posts NSApplicationWillTerminateNotification on Cmd+Q
            // before process teardown; save synchronously while handles are
            // still reachable and freeze further live writes.
            save(&terminate_app);
        });
        let center = NSNotificationCenter::defaultCenter();
        let queue = NSOperationQueue::mainQueue();
        // These observers live for the application lifetime. AppKit retains the
        // registrations and calls the block on the main queue.
        unsafe {
            for name in [
                NSWindowDidChangeScreenNotification,
                NSWindowDidEnterFullScreenNotification,
                NSWindowDidExitFullScreenNotification,
            ] {
                center.addObserverForName_object_queue_usingBlock(
                    Some(name),
                    None,
                    Some(&queue),
                    &handler,
                );
            }
            // Pass `None` for queue so AppKit invokes terminate_handler
            // synchronously on the posting thread before process teardown.
            center.addObserverForName_object_queue_usingBlock(
                Some(NSApplicationWillTerminateNotification),
                None,
                None,
                &terminate_handler,
            );
        }
    }

    #[derive(Clone, Copy)]
    struct NormalFrame {
        frame: Frame,
        // The staging frame fills the screen before entering fullscreen.
        restore_after_fullscreen: bool,
    }

    #[derive(Clone)]
    struct FullscreenRestore {
        label: String,
        display: Option<String>,
    }

    #[derive(Default)]
    struct FullscreenQueue {
        active: Option<FullscreenRestore>,
        pending: VecDeque<FullscreenRestore>,
    }

    impl FullscreenQueue {
        fn for_window(&self, label: &str) -> Option<&FullscreenRestore> {
            self.active
                .iter()
                .chain(&self.pending)
                .find(|restore| restore.label == label)
        }
    }

    pub(crate) struct WindowState {
        saved: Mutex<Vec<SavedWindow>>,
        normal_frames: Mutex<HashMap<String, NormalFrame>>,
        fullscreen_queue: Mutex<FullscreenQueue>,
        hidden_to_tray: Mutex<HashSet<String>>,
        closing_windows: Mutex<HashSet<String>>,
        quit_guard: Mutex<MacQuitGuard>,
        startup_ready: AtomicBool,
        quitting: AtomicBool,
        persist_seq: AtomicU64,
    }

    fn state_path() -> Option<PathBuf> {
        crate::config_root_dir().map(|dir| dir.join("mac-window-layout.json"))
    }

    impl WindowState {
        pub(crate) fn load() -> Self {
            let value = crate::read_config_at(state_path().as_deref());
            let mut saved = serde_json::from_value::<Vec<SavedWindow>>(value["windows"].clone())
                .unwrap_or_default();
            saved.retain(retain_saved_window);
            Self {
                saved: Mutex::new(saved),
                normal_frames: Mutex::default(),
                fullscreen_queue: Mutex::default(),
                hidden_to_tray: Mutex::default(),
                closing_windows: Mutex::default(),
                quit_guard: Mutex::default(),
                startup_ready: AtomicBool::new(false),
                quitting: AtomicBool::new(false),
                persist_seq: AtomicU64::new(0),
            }
        }

        pub(crate) fn main_for_profile(&self, profile_id: &str) -> Option<SavedWindow> {
            self.saved
                .lock()
                .unwrap()
                .iter()
                .find(|entry| entry.label == "main" && entry.profile_id == profile_id)
                .cloned()
        }
    }

    fn logical_frame(
        position: tauri::PhysicalPosition<i32>,
        size: tauri::PhysicalSize<u32>,
        scale: f64,
    ) -> Option<Frame> {
        if !scale.is_finite() || scale <= 0.0 {
            return None;
        }
        let frame = Frame {
            x: f64::from(position.x) / scale,
            y: f64::from(position.y) / scale,
            width: f64::from(size.width) / scale,
            height: f64::from(size.height) / scale,
        };
        frame.valid().then_some(frame)
    }

    pub(crate) fn placement(
        app: &AppHandle,
        label: &str,
        profile_id: &str,
        split_layout: Option<&str>,
    ) -> Option<Placement> {
        let state = app.state::<WindowState>();
        let saved = state
            .saved
            .lock()
            .unwrap()
            .iter()
            .find(|entry| {
                if label == "main" {
                    entry.label == "main"
                } else if let Some(layout) = split_layout {
                    entry.label != "main"
                        && entry.profile_id == profile_id
                        && entry.split_layout.as_deref() == Some(layout)
                } else {
                    entry.label == label
                        && entry.profile_id == profile_id
                        && entry.split_layout.is_none()
                }
            })
            .cloned()?;
        let monitors = app
            .primary_monitor()
            .ok()
            .flatten()
            .into_iter()
            .chain(app.available_monitors().unwrap_or_default());
        let mut work_areas = Vec::new();
        for area in monitors.filter_map(|monitor| {
            let area = monitor.work_area();
            logical_frame(area.position, area.size, monitor.scale_factor())
        }) {
            if !work_areas.contains(&area) {
                work_areas.push(area);
            }
        }
        Some(Placement {
            frame: saved
                .frame
                .filter(|frame| frame.valid())
                .map(|frame| frame.fit(&work_areas)),
            fullscreen: saved.fullscreen,
            fullscreen_display: saved.fullscreen_display.clone(),
        })
    }

    pub(crate) fn apply_placement<'a, R: Runtime, M: Manager<R>>(
        mut builder: tauri::WebviewWindowBuilder<'a, R, M>,
        saved: Option<&Placement>,
    ) -> tauri::WebviewWindowBuilder<'a, R, M> {
        if let Some(saved) = saved {
            if let Some(frame) = saved.frame {
                builder = builder
                    .position(frame.x, frame.y)
                    .inner_size(frame.width, frame.height);
            }
            if saved.fullscreen {
                // With builder fullscreen, Tao queues its toggle while the
                // launcher is still activating the app's windows and Spaces.
                builder = builder.visible(false).focused(false);
            }
        }
        builder
    }

    fn apply_native_frame(window: &WebviewWindow, frame: Frame) -> bool {
        let Some(main) = MainThreadMarker::new() else {
            return false;
        };
        let Some(native) = native_window(window, main) else {
            return false;
        };
        let Some(primary) = NSScreen::screens(main).firstObject() else {
            return false;
        };
        let primary_height = primary.frame().size.height;
        let content = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(frame.width, frame.height));
        let outer_size = native.frameRectForContentRect(content).size;
        let cocoa_y = primary_height - frame.y - outer_size.height;
        let rect = NSRect::new(NSPoint::new(frame.x, cocoa_y), outer_size);
        native.setFrame_display(rect, true);
        true
    }

    pub(crate) fn track_new_window(window: &WebviewWindow, saved: Option<&Placement>) {
        let state = window.app_handle().state::<WindowState>();
        state.closing_windows.lock().unwrap().remove(window.label());
        state.hidden_to_tray.lock().unwrap().remove(window.label());
        let normal = match saved.and_then(|saved| saved.frame) {
            Some(frame) => {
                let fullscreen = saved.is_some_and(|saved| saved.fullscreen);
                if !fullscreen && !apply_native_frame(window, frame) {
                    let _ = window.set_position(LogicalPosition::new(frame.x, frame.y));
                    let _ = window.set_size(LogicalSize::new(frame.width, frame.height));
                }
                Some(NormalFrame {
                    frame,
                    restore_after_fullscreen: fullscreen,
                })
            }
            None if window.is_fullscreen().ok() == Some(false) => window
                .outer_position()
                .ok()
                .zip(window.inner_size().ok())
                .and_then(|(position, size)| {
                    logical_frame(position, size, window.scale_factor().ok()?)
                })
                .map(|frame| NormalFrame {
                    frame,
                    restore_after_fullscreen: false,
                }),
            None => None,
        };
        if let Some(normal) = normal {
            state
                .normal_frames
                .lock()
                .unwrap()
                .insert(window.label().to_owned(), normal);
        }
        if let Some(saved) = saved.filter(|saved| saved.fullscreen) {
            state
                .fullscreen_queue
                .lock()
                .unwrap()
                .pending
                .push_back(FullscreenRestore {
                    label: window.label().to_owned(),
                    display: saved.fullscreen_display.clone(),
                });
            let app = window.app_handle().clone();
            DispatchQueue::main().exec_async(move || start_next_fullscreen_restore(&app));
        }
    }

    fn start_next_fullscreen_restore(app: &AppHandle) {
        let state = app.state::<WindowState>();
        let restore = {
            let mut queue = state.fullscreen_queue.lock().unwrap();
            if queue.active.is_some() {
                return;
            }
            let Some(restore) = queue.pending.pop_front() else {
                return;
            };
            queue.active = Some(restore.clone());
            restore
        };
        enter_saved_fullscreen(app, restore, false);
    }

    fn enter_saved_fullscreen(app: &AppHandle, restore: FullscreenRestore, retry: bool) {
        let Some(window) = app.get_webview_window(&restore.label) else {
            finish_fullscreen_restore(app, &restore.label);
            return;
        };
        let Some(main) = MainThreadMarker::new() else {
            return;
        };
        let Some(native) = native_window(&window, main) else {
            finish_fullscreen_restore(app, &restore.label);
            return;
        };
        if native.styleMask().contains(NSWindowStyleMask::FullScreen) {
            finish_fullscreen_restore(app, &restore.label);
            return;
        }
        let target = restore
            .display
            .as_deref()
            .and_then(|uuid| {
                NSScreen::screens(main)
                    .iter()
                    .find(|screen| display_uuid(screen).as_deref() == Some(uuid))
            })
            .or_else(|| native.screen())
            .or_else(|| NSScreen::mainScreen(main));
        // Ordering a window first can tab it into the application's active
        // fullscreen Space, before we can move it to the saved display.
        native.setTabbingMode(NSWindowTabbingMode::Disallowed);
        if let Some(screen) = &target {
            native.setFrame_display(screen.visibleFrame(), false);
        }
        native.orderFront(None);
        if let Some(screen) = &target {
            // AppKit can adjust the position while ordering a new window.
            native.setFrame_display(screen.visibleFrame(), false);
        }
        if !native.styleMask().contains(NSWindowStyleMask::FullScreen) {
            native.toggleFullScreen(None);
        }

        // AppKit can reject a toggle while a different Space is animating.
        // A successful transition advances from its notification. Bound the
        // retry so a refused transition never holds other windows hostage.
        let app = app.clone();
        let deadline = DispatchTime::try_from(Duration::from_millis(1800)).unwrap();
        let _ = DispatchQueue::main().after(deadline, move || {
            let state = app.state::<WindowState>();
            let pending = state
                .fullscreen_queue
                .lock()
                .unwrap()
                .active
                .as_ref()
                .is_some_and(|active| active.label == restore.label);
            if !pending {
                return;
            }
            if !retry {
                enter_saved_fullscreen(&app, restore, true);
                return;
            }
            let label = &restore.label;
            if let Some(window) = app.get_webview_window(label) {
                let normal = state
                    .normal_frames
                    .lock()
                    .unwrap()
                    .get_mut(label)
                    .map(|normal| {
                        normal.restore_after_fullscreen = false;
                        normal.frame
                    });
                if let Some(frame) = normal {
                    let _ = window.set_size(LogicalSize::new(frame.width, frame.height));
                    let _ = window.set_position(LogicalPosition::new(frame.x, frame.y));
                }
                tracing::warn!(%label, "could not restore native fullscreen");
            }
            finish_fullscreen_restore(&app, label);
        });
    }

    fn finish_fullscreen_restore(app: &AppHandle, label: &str) {
        let state = app.state::<WindowState>();
        let mut queue = state.fullscreen_queue.lock().unwrap();
        if queue
            .active
            .as_ref()
            .is_some_and(|active| active.label == label)
        {
            queue.active = None;
            let app = app.clone();
            DispatchQueue::main().exec_async(move || start_next_fullscreen_restore(&app));
        }
    }

    pub(crate) fn is_restoring(app: &AppHandle, label: &str) -> bool {
        app.state::<WindowState>()
            .fullscreen_queue
            .lock()
            .unwrap()
            .for_window(label)
            .is_some()
    }

    pub(crate) fn window_moved_or_resized(window: &Window) {
        if !crate::is_terminal_window(window.label())
            || window.is_fullscreen().ok() != Some(false)
            || window.is_minimized().unwrap_or(true)
        {
            return;
        }
        let Some(state) = window.app_handle().try_state::<WindowState>() else {
            return;
        };
        if state
            .fullscreen_queue
            .lock()
            .unwrap()
            .for_window(window.label())
            .is_some()
        {
            return;
        }
        let restore = state
            .normal_frames
            .lock()
            .unwrap()
            .get_mut(window.label())
            .filter(|normal| normal.restore_after_fullscreen)
            .map(|normal| {
                normal.restore_after_fullscreen = false;
                normal.frame
            });
        if let Some(frame) = restore {
            let _ = window.set_size(LogicalSize::new(frame.width, frame.height));
            let _ = window.set_position(LogicalPosition::new(frame.x, frame.y));
        } else if let Some(frame) = window
            .outer_position()
            .ok()
            .zip(window.inner_size().ok())
            .and_then(|(position, size)| logical_frame(position, size, window.scale_factor().ok()?))
        {
            state.normal_frames.lock().unwrap().insert(
                window.label().to_owned(),
                NormalFrame {
                    frame,
                    restore_after_fullscreen: false,
                },
            );
            schedule_persist(window.app_handle());
        }
    }

    pub(crate) fn finish_startup(app: &AppHandle) {
        if let Some(state) = app.try_state::<WindowState>() {
            state.startup_ready.store(true, Ordering::Release);
        }
    }

    pub(crate) fn mark_hidden(app: &AppHandle, label: &str) {
        if let Some(state) = app.try_state::<WindowState>() {
            state.hidden_to_tray.lock().unwrap().insert(label.to_owned());
            persist_live(app);
        }
    }

    pub(crate) fn mark_shown(app: &AppHandle, label: &str) {
        if let Some(state) = app.try_state::<WindowState>() {
            if state.hidden_to_tray.lock().unwrap().remove(label) {
                persist_live(app);
            }
        }
    }

    pub(crate) fn mark_closing(app: &AppHandle, label: &str) {
        if let Some(state) = app.try_state::<WindowState>() {
            state.closing_windows.lock().unwrap().insert(label.to_owned());
            forget(app, label);
            persist_live(app);
        }
    }

    pub(crate) fn forget(app: &AppHandle, label: &str) {
        if let Some(state) = app.try_state::<WindowState>() {
            state.normal_frames.lock().unwrap().remove(label);
            state.hidden_to_tray.lock().unwrap().remove(label);
            state
                .fullscreen_queue
                .lock()
                .unwrap()
                .pending
                .retain(|restore| restore.label != label);
            finish_fullscreen_restore(app, label);
        }
    }

    fn collect_saved_windows(app: &AppHandle, state: &WindowState) -> Vec<SavedWindow> {
        let profiles = app.state::<crate::ProfilesState>();
        let windows = app.webview_windows();
        if windows.is_empty() {
            return Vec::new();
        }
        let hidden_set = state.hidden_to_tray.lock().unwrap().clone();
        let closing_set = state.closing_windows.lock().unwrap().clone();
        let mut collected = Vec::new();
        for (label, window) in windows {
            if !crate::is_terminal_window(&label) || closing_set.contains(&label) {
                continue;
            }
            let Some(binding) = profiles.binding(&label) else {
                continue;
            };
            let Ok(native_fullscreen) = window.is_fullscreen() else {
                continue;
            };
            let restoring = state
                .fullscreen_queue
                .lock()
                .unwrap()
                .for_window(&label)
                .cloned();
            let fullscreen = native_fullscreen || restoring.is_some();
            let fullscreen_display = match restoring {
                Some(restore) => restore.display,
                None if fullscreen => current_display(&window),
                None => None,
            };
            let cached = state.normal_frames.lock().unwrap().get(&label).copied();
            let frame = if fullscreen
                || window.is_minimized().unwrap_or(true)
                || cached.is_some_and(|frame| frame.restore_after_fullscreen)
            {
                cached.map(|entry| entry.frame)
            } else {
                window
                    .outer_position()
                    .ok()
                    .zip(window.inner_size().ok())
                    .and_then(|(position, size)| {
                        logical_frame(position, size, window.scale_factor().ok()?)
                    })
                    .or_else(|| cached.map(|entry| entry.frame))
            };
            let split_layout = profiles
                .split_windows
                .lock()
                .unwrap()
                .get(&binding.profile_id)
                .and_then(|history| history.layout(&label).map(str::to_owned))
                .or_else(|| crate::split_window_layout(&label).map(str::to_owned));
            let is_hidden = hidden_set.contains(&label)
                || (!fullscreen && !window.is_visible().unwrap_or(true));
            collected.push((
                SavedWindow {
                    label,
                    profile_id: binding.profile_id,
                    split_layout,
                    frame,
                    fullscreen,
                    fullscreen_display,
                },
                is_hidden,
            ));
        }
        filter_windows_for_save(collected)
    }

    fn write_snapshot(state: &WindowState, saved: Vec<SavedWindow>) -> bool {
        if saved.is_empty() {
            return false;
        }
        if let Some(frame) = saved
            .iter()
            .find(|w| w.label == "main")
            .and_then(|w| w.frame)
            .or_else(|| saved.iter().find_map(|w| w.frame))
        {
            crate::save_terminal_size(frame.width, frame.height);
        }
        if let Err(error) = crate::write_config_at(
            state_path().as_deref(),
            &serde_json::json!({ "windows": &saved }),
        ) {
            tracing::warn!(%error, "could not save Mac terminal windows");
            false
        } else {
            *state.saved.lock().unwrap() = saved;
            true
        }
    }

    pub(crate) fn persist_live(app: &AppHandle) {
        let Some(state) = app.try_state::<WindowState>() else {
            return;
        };
        if !state.startup_ready.load(Ordering::Acquire)
            || state.quitting.load(Ordering::Acquire)
        {
            return;
        }
        let saved = collect_saved_windows(app, &state);
        if !saved.is_empty() {
            let _ = write_snapshot(&state, saved);
        }
    }

    fn schedule_persist(app: &AppHandle) {
        let Some(state) = app.try_state::<WindowState>() else {
            return;
        };
        if !state.startup_ready.load(Ordering::Acquire)
            || state.quitting.load(Ordering::Acquire)
        {
            return;
        }
        let seq = state.persist_seq.fetch_add(1, Ordering::AcqRel) + 1;
        let app = app.clone();
        let deadline = DispatchTime::try_from(Duration::from_millis(250)).unwrap();
        let _ = DispatchQueue::main().after(deadline, move || {
            let Some(state) = app.try_state::<WindowState>() else {
                return;
            };
            if state.persist_seq.load(Ordering::Acquire) == seq {
                persist_live(&app);
            }
        });
    }

    pub(crate) fn save(app: &AppHandle) {
        let Some(state) = app.try_state::<WindowState>() else {
            return;
        };
        // Freeze live writes as soon as quit starts so teardown Destroyed
        // events cannot overwrite the multi-window snapshot with fewer windows.
        if state.quitting.swap(true, Ordering::AcqRel) {
            return;
        }
        // Exit can race an already-closed window. Preserve the live-persisted
        // snapshot when the native dispatcher no longer has any handles.
        let saved = collect_saved_windows(app, &state);
        if !saved.is_empty() {
            let _ = write_snapshot(&state, saved);
        }
    }

    pub(crate) fn has_saved_windows_without_main(app: &AppHandle) -> bool {
        let state = app.state::<WindowState>();
        let saved = state.saved.lock().unwrap();
        saved_without_main(&saved)
    }

    pub(crate) fn restore_secondary_windows(app: &AppHandle) -> usize {
        let saved_snapshot = {
            let state = app.state::<WindowState>();
            let snapshot = state.saved.lock().unwrap().clone();
            snapshot
        };
        let profiles = app.state::<crate::ProfilesState>();
        if let Some(next) = saved_snapshot
            .iter()
            .filter_map(|entry| normal_window_number(&entry.label))
            .max()
        {
            profiles
                .next_terminal_seq
                .fetch_max(next + 1, Ordering::Relaxed);
        }
        let mut restored = 0;
        for entry in saved_snapshot.iter().filter(|entry| entry.label != "main") {
            let agent = entry.label.starts_with("terminal-agent-");
            let split = !agent && entry.split_layout.is_some();
            let label = if split || agent {
                None
            } else {
                Some(entry.label.as_str())
            };
            if let Err(error) = crate::create_terminal_window(
                app,
                &entry.profile_id,
                None,
                split,
                if split {
                    entry.split_layout.as_deref()
                } else {
                    None
                },
                label,
                false,
                agent,
            ) {
                tracing::warn!(%error, label = %entry.label, "could not reopen a Mac terminal window");
            } else {
                restored += 1;
            }
        }
        restored
    }
}

#[cfg(target_os = "macos")]
pub(crate) use platform::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restored_frames_stay_on_their_display_or_move_to_the_primary() {
        let primary = Frame {
            x: 0.0,
            y: 32.0,
            width: 1200.0,
            height: 800.0,
        };
        let secondary = Frame {
            x: -1920.0,
            y: 0.0,
            width: 1920.0,
            height: 1040.0,
        };
        let frame = Frame {
            x: -1750.0,
            y: 80.0,
            width: 1300.0,
            height: 900.0,
        };
        assert_eq!(frame.fit(&[primary, secondary]), frame);
        let spanning = Frame {
            x: -300.0,
            y: 80.0,
            width: 900.0,
            height: 650.0,
        };
        assert_eq!(spanning.fit(&[primary, secondary]), spanning);
        assert_eq!(
            frame.fit(&[primary]),
            Frame {
                x: 0.0,
                y: 32.0,
                width: 1200.0,
                height: 800.0,
            }
        );
    }

    #[test]
    fn ordinary_window_labels_can_be_resumed_without_colliding_with_new_windows() {
        assert_eq!(normal_window_number("terminal-15"), Some(15));
        for invalid in [
            "main",
            "terminal-split-15",
            "terminal-",
            "terminal-1",
            "terminal-+15",
            "terminal-18446744073709551615",
        ] {
            assert_eq!(normal_window_number(invalid), None);
        }
    }

    #[test]
    fn fullscreen_keeps_a_separate_normal_frame_when_saved() {
        let saved: SavedWindow = serde_json::from_value(serde_json::json!({
            "label": "main", "profile_id": "default", "split_layout": null, "fullscreen": true,
            "frame": {"x": 100.0, "y": 60.0, "width": 900.0, "height": 675.0},
        }))
        .unwrap();
        assert!(saved.fullscreen);
        assert_eq!(saved.frame.unwrap().width, 900.0);
        assert!(saved.fullscreen_display.is_none());
    }

    #[test]
    fn fullscreen_restores_on_its_screen_independently_of_the_normal_frame() {
        let saved: SavedWindow = serde_json::from_value(serde_json::json!({
            "label": "main", "profile_id": "default", "split_layout": null, "fullscreen": true,
            "frame": {"x": 100.0, "y": 60.0, "width": 900.0, "height": 675.0},
            "fullscreen_display": "secondary-display",
        }))
        .unwrap();
        assert_eq!(
            saved.fullscreen_display.as_deref(),
            Some("secondary-display")
        );
        assert_eq!(saved.frame.unwrap().x, 100.0);
    }

    #[test]
    fn restored_frame_preserves_exact_size_near_menu_bar_on_wide_display() {
        let external = Frame {
            x: 0.0,
            y: 38.0,
            width: 2560.0,
            height: 1042.0,
        };
        let laptop = Frame {
            x: 560.0,
            y: 1080.0,
            width: 1440.0,
            height: 862.0,
        };
        let wide_split = Frame {
            x: 422.0,
            y: 30.0,
            width: 2005.0,
            height: 817.0,
        };
        assert_eq!(wide_split.fit(&[external, laptop]), wide_split);
    }

    #[test]
    fn saved_without_main_avoids_resurrecting_closed_main_window() {
        let mk = |label: &str, split_layout: Option<&str>| SavedWindow {
            label: label.to_string(),
            profile_id: "default".to_string(),
            split_layout: split_layout.map(str::to_string),
            frame: None,
            fullscreen: false,
            fullscreen_display: None,
        };
        assert!(!saved_without_main(&[]));
        assert!(saved_without_main(&[mk(
            "terminal-split-2-0123456789abcdef0123456789abcdef",
            Some("0123456789abcdef0123456789abcdef")
        )]));
        assert!(saved_without_main(&[
            mk(
                "terminal-split-2-0123456789abcdef0123456789abcdef",
                Some("0123456789abcdef0123456789abcdef")
            ),
            mk(
                "terminal-split-3-fedcba9876543210fedcba9876543210",
                Some("fedcba9876543210fedcba9876543210")
            ),
        ]));
        // Even if another normal window (terminal-9) stayed open after main was
        // closed, startup must not resurrect main.
        assert!(saved_without_main(&[
            mk("terminal-9", None),
            mk(
                "terminal-split-10-0123456789abcdef0123456789abcdef",
                Some("0123456789abcdef0123456789abcdef")
            ),
        ]));
        assert!(!saved_without_main(&[mk("main", None)]));
        assert!(!saved_without_main(&[mk(
            "main",
            Some("0123456789abcdef0123456789abcdef")
        )]));
    }

    #[test]
    fn mac_quit_guard_requires_double_press_within_confirm_window() {
        let mut guard = MacQuitGuard::default();
        let t0 = std::time::Instant::now();
        assert_eq!(guard.on_press(t0), QuitPressAction::Arm);
        // Pressing again after the confirmation window expires re-arms instead of quitting.
        let t1 = t0 + MacQuitGuard::CONFIRM_WINDOW + std::time::Duration::from_millis(50);
        assert_eq!(guard.on_press(t1), QuitPressAction::Arm);
        // Pressing a second time within the window triggers quit and disarms.
        let t2 = t1 + std::time::Duration::from_millis(400);
        assert_eq!(guard.on_press(t2), QuitPressAction::Quit);
        let t3 = t2 + std::time::Duration::from_millis(100);
        assert_eq!(guard.on_press(t3), QuitPressAction::Arm);
    }

    #[test]
    fn filter_windows_for_save_drops_hidden_main_when_split_windows_are_visible() {
        let mk = |label: &str, split_layout: Option<&str>| SavedWindow {
            label: label.to_string(),
            profile_id: "default".to_string(),
            split_layout: split_layout.map(str::to_string),
            frame: None,
            fullscreen: false,
            fullscreen_display: None,
        };
        let s1 = mk("terminal-split-2-0123456789abcdef0123456789abcdef", Some("0123456789abcdef0123456789abcdef"));
        let s2 = mk("terminal-split-3-fedcba9876543210fedcba9876543210", Some("fedcba9876543210fedcba9876543210"));
        let main = mk("main", None);
        let filtered = filter_windows_for_save(vec![
            (main.clone(), true),
            (s1.clone(), false),
            (s2.clone(), false),
        ]);
        assert_eq!(filtered.len(), 2);
        assert!(saved_without_main(&filtered));
        // If every window is hidden to tray, keep main so next launch opens it.
        let all_hidden = filter_windows_for_save(vec![(main, true)]);
        assert_eq!(all_hidden.len(), 1);
        assert_eq!(all_hidden[0].label, "main");
    }

    #[test]
    fn retain_saved_window_keeps_standalone_agent_windows() {
        let mk = |label: &str, split_layout: Option<&str>| SavedWindow {
            label: label.to_string(),
            profile_id: "default".to_string(),
            split_layout: split_layout.map(str::to_string),
            frame: None,
            fullscreen: false,
            fullscreen_display: None,
        };
        assert!(retain_saved_window(&mk("main", None)));
        assert!(retain_saved_window(&mk("terminal-2", None)));
        assert!(retain_saved_window(&mk("terminal-agent-default", None)));
        assert!(!retain_saved_window(&mk("terminal-agent-", None)));
        assert!(!retain_saved_window(&mk(
            "terminal-agent-default",
            Some("legacy")
        )));
        assert!(retain_saved_window(&mk(
            "terminal-split-3-0123456789abcdef0123456789abcdef",
            Some("0123456789abcdef0123456789abcdef")
        )));
    }
}
