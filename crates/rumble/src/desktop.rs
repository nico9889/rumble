//! rumble as one program among those of the desktop: started once, reachable without a window, and with a line of text in the
//! desktop's list of background programs.
//!
//! Only Linux has this so far. Elsewhere rumble can be started several times, and comes back from the background through the
//! icon in the tray.

use gpui::App;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as system;
#[cfg(not(target_os = "linux"))]
mod other;
#[cfg(not(target_os = "linux"))]
use other as system;

pub(crate) use system::{Session, claim, enter_background, is_reachable, set_status, start};

#[cfg(all(test, target_os = "linux"))]
pub(crate) use linux::make_reachable;

/// Whether several rumbles may run at the same time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Instances {
    One,
    Several,
}

/// What the start of rumble leads to.
pub(crate) enum Claim {
    /// This is the rumble to run.
    Run(Session),
    /// Another one runs, and has been asked to show its window.
    AlreadyRunning,
}

/// What the desktop asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Request {
    Show,
    Quit,
}

#[cfg_attr(not(target_os = "linux"), expect(dead_code, reason = "nobody asks there"))]
fn answer(request: Request, cx: &mut App) {
    match request {
        Request::Show => crate::ui::background::show(cx),
        // The desktop's close button for a program without a window: whoever presses it does not expect a question.
        Request::Quit => crate::ui::background::quit(cx),
    }
}
