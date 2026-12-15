//! The first key event a process gets makes AppKit build the Apple menu (to
//! match key equivalents) and start text input: 18–50 ms in one frame,
//! measured with Time Profiler on 2026-12-15. A key nothing binds (F19),
//! posted to the app's own queue once its first window is key, pays that
//! at launch instead of on the user's first key. In-process: no
//! permission is asked, and the event goes nowhere outside the app.

/// Posts F19 to the key window. Does nothing off the main thread or with
/// no key window.
#[cfg(target_os = "macos")]
pub fn first_key() {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSEvent, NSEventModifierFlags, NSEventType};
    use objc2_foundation::{NSPoint, NSString};

    /// NSF19FunctionKey, and its virtual key code.
    const F19: &str = "\u{F716}";
    const F19_CODE: u16 = 80;

    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    let Some(window) = app.keyWindow() else {
        return;
    };
    let key = NSString::from_str(F19);
    for kind in [NSEventType::KeyDown, NSEventType::KeyUp] {
        let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            kind,
            NSPoint::new(0.0, 0.0),
            NSEventModifierFlags::empty(),
            0.0,
            window.windowNumber(),
            None,
            &key,
            &key,
            false,
            F19_CODE,
        );
        if let Some(event) = event {
            app.postEvent_atStart(&event, false);
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub fn first_key() {}
