//! rumble as one program among those of the desktop: started once, reachable without a window, and with a line of text in the
//! desktop's list of background programs.
//!
//! Linux and Windows have this. Elsewhere rumble can be started several times, and comes back from the background through the
//! icon in the tray.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as system;
#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
use self::windows as system;
#[cfg(not(any(target_os = "linux", target_os = "windows")))]
mod other;
#[cfg(not(any(target_os = "linux", target_os = "windows")))]
use other as system;

use crate::state::Offer;

pub(crate) use system::{Session, claim, enter_background, is_reachable, serve_shortcuts, set_status, start};

#[cfg(target_os = "windows")]
pub(crate) use system::use_console;

#[cfg(all(test, target_os = "linux"))]
pub(crate) use linux::make_reachable;

/// Whether several rumbles may run at the same time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Instances {
    One,
    Several,
}

/// What rumble asks of the desktop about the shortcuts that work in every program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ShortcutOrder {
    /// These, in place of the ones before. The desktop asks the user about those that it does not know yet.
    Offer(Vec<Offer>),
    Withdraw,
    /// Shows the desktop's own page for the keys.
    Configure,
    /// Lets rumble's window see all keys until as many [`Self::Resume`] have come. Only where rumble owns the keys.
    Pause,
    Resume,
}

/// Who decides which key an action has in every program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyOwner {
    /// The desktop, together with the user. It keeps its keys when those in rumble's settings change.
    Desktop { can_configure: bool },
    /// The settings of rumble.
    Rumble,
}

/// What the desktop says about them.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), expect(dead_code, reason = "no other system has all of them"))]
pub(crate) enum ShortcutReport {
    /// The desktop has such shortcuts.
    Available(KeyOwner),
    /// It has none, or no longer.
    Gone,
    /// The names of all actions that it has taken, each with its text for the key, which is empty if there is none.
    Keys(Vec<(String, String)>),
    Refused,
    Failed,
    /// The desktop's service has ended. Once it is there again, it gets the same offer.
    Interrupted,
    CannotConfigure,
    /// The key of the action with this name goes down. Comes again and again while it stays down.
    Down(String),
    Up(String),
}

/// What the start of rumble leads to.
pub(crate) enum Claim {
    /// This is the rumble to run.
    Run(Session),
    /// Another one runs, and has been asked to show its window.
    #[cfg_attr(not(any(target_os = "linux", target_os = "windows")), expect(dead_code, reason = "nothing there finds another one"))]
    AlreadyRunning,
}
