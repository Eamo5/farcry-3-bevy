//! What the player is told when the game stops on an error, rather than its
//! window just going: the render device lost (the display driver reset, or
//! other programs filled the card's memory: wgpu then fails every buffer it
//! is asked for, and the first one mapped panics), or anything else. The
//! panic's own report still goes to the log first. Automated runs (the story
//! autopilot, a screenshot test, `FC3_NO_CRASH_DIALOG`) aren't held up by a
//! dialog nobody will close.

use std::sync::atomic::{AtomicBool, Ordering};

/// Whether a panic so far was one of a lost device's.
static DEVICE_LOST: AtomicBool = AtomicBool::new(false);

/// Whether a panic's message is one a lost device brings: a buffer wgpu
/// made invalid, or the loss itself.
pub fn device_lost_message(text: &str) -> bool {
    (text.contains("Validation Error") && text.contains("is invalid")) || text.contains("DeviceLost") || text.contains("Parent device is lost")
}

/// Notes, as each panic is reported, whether it was a lost device's, and on
/// the first such tells the player there and then: the render thread, once
/// it unwinds, panics again dropping the window's swap chain and the
/// process aborts, long before `tell` after the main loop. (Told from the
/// panicking task, the dialog holds the render thread's scope, and with it
/// the game, until it is closed.)
pub fn install_hook(screenshot_test: bool) {
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let payload = info.payload();
        let text = payload.downcast_ref::<String>().map(String::as_str).or_else(|| payload.downcast_ref::<&str>().copied()).unwrap_or("");
        let lost = device_lost_message(text);
        let first = lost && !DEVICE_LOST.swap(true, Ordering::Relaxed);
        report(info);
        if first {
            tell(screenshot_test);
            TOLD.store(true, Ordering::Relaxed);
        }
    }));
}

/// Whether the player has been told already.
static TOLD: AtomicBool = AtomicBool::new(false);

/// What to tell the player, by what went wrong.
pub fn notice(device_lost: bool) -> &'static str {
    if device_lost {
        "Far Cry 3 lost its graphics device: the display driver reset, or the graphics card ran out of memory \
         (other programs may be using it). The game has closed. Your progress up to the last checkpoint or save is kept."
    } else {
        "Far Cry 3 stopped on an error and has closed. Your progress up to the last checkpoint or save is kept."
    }
}

/// Tells the player the game stopped (a dialog on Windows), unless an
/// automated run is going, or he has been told.
pub fn tell(screenshot_test: bool) {
    if TOLD.load(Ordering::Relaxed) {
        return;
    }
    let text = notice(DEVICE_LOST.load(Ordering::Relaxed));
    eprintln!("{text}");
    let automated = screenshot_test || std::env::var_os("FC3_STORY_AUTOPILOT").is_some() || std::env::var_os("FC3_NO_CRASH_DIALOG").is_some();
    if automated {
        return;
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
        let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
        let (body, title) = (wide(text), wide("Far Cry 3"));
        // SAFETY: both strings are NUL-terminated and outlive the call.
        unsafe {
            MessageBoxW(std::ptr::null_mut(), body.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR);
        }
    }
}

/// `FC3_LOSE_DEVICE=<s>` (tests): destroys the render device that long into
/// play, as a driver reset loses it.
pub fn lose_device_test(time: bevy::prelude::Res<bevy::prelude::Time>, device: Option<bevy::prelude::Res<bevy::render::renderer::RenderDevice>>, mut done: bevy::prelude::Local<bool>) {
    let Some(at) = std::env::var("FC3_LOSE_DEVICE").ok().and_then(|s| s.parse::<f32>().ok()) else { return };
    let Some(device) = device.filter(|_| !*done && time.elapsed_secs() >= at) else { return };
    *done = true;
    bevy::log::warn!("lose-device test: destroying the render device");
    device.wgpu_device().destroy();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A buffer a lost device left invalid reads as the device lost; a
    /// poisoned lock or anything else doesn't.
    #[test]
    fn a_lost_devices_panics_are_told_apart() {
        assert!(device_lost_message("Error in Buffer::get_mapped_range: Validation Error\n\nCaused by:\n  Buffer with 'thickness_buffer' label is invalid"));
        assert!(!device_lost_message("called `Result::unwrap()` on an `Err` value: PoisonError { .. }"));
        assert!(notice(true).contains("graphics device"));
        assert!(!notice(false).contains("graphics device"));
    }
}
