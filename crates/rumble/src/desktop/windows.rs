//! One running rumble for each user session, found through an event with a name: a second start sets it and ends, and the first
//! one shows its window. Shortcuts for every program are in [`shortcuts`].

mod shortcuts;

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use gpui::{App, Global};
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
use windows::core::HSTRING;

use super::{Claim, Instances, ShortcutOrder, ShortcutReport};
use crate::app_identity;
use crate::ui::background;

/// `None` if several rumbles may run, or if Windows gave no event.
pub(crate) struct Session(Option<Event>);

/// An event that is set by each further start of rumble, and unset by whoever has waited for it.
struct Event(OwnedHandle);

/// What [`Event::open`] has found.
enum Opened {
    New(Event),
    Known(Event),
}

impl Event {
    fn open(name: &str) -> windows::core::Result<Opened> {
        // SAFETY: the name lives until the call returns, and nobody else owns the new handle.
        let (event, is_known) = unsafe {
            let handle = CreateEventW(None, false, false, &HSTRING::from(name))?;
            let is_known = GetLastError() == ERROR_ALREADY_EXISTS;
            (Self(OwnedHandle::from_raw_handle(handle.0)), is_known)
        };
        Ok(if is_known { Opened::Known(event) } else { Opened::New(event) })
    }

    fn handle(&self) -> HANDLE {
        HANDLE(self.0.as_raw_handle())
    }

    fn set(&self) -> windows::core::Result<()> {
        // SAFETY: the handle is open as long as `self`.
        unsafe { SetEvent(self.handle()) }
    }

    /// Returns whether the event was set. Waits for it as long as it takes.
    fn wait(&self) -> bool {
        // SAFETY: the handle is open as long as `self`.
        unsafe { WaitForSingleObject(self.handle(), INFINITE) == WAIT_OBJECT_0 }
    }
}

/// Of the user session, so that two users of one computer do not meet.
fn event_name() -> String {
    format!("Local\\{}.show", app_identity::identifier())
}

/// Tells the rumble that runs already to come forward, or becomes the one that others tell.
pub(crate) fn claim(instances: Instances) -> Claim {
    if instances == Instances::Several {
        return Claim::Run(Session(None));
    }
    let other = match Event::open(&event_name()) {
        Ok(Opened::New(event)) => return Claim::Run(Session(Some(event))),
        Ok(Opened::Known(event)) => event,
        Err(e) => {
            tracing::warn!("cannot find out whether another rumble is running: {e}");
            return Claim::Run(Session(None));
        }
    };
    // Windows lets only the program in front, which this one is as it has just been started, put a window there. If it does not
    // allow it, the window only blinks in the taskbar.
    // SAFETY: no pointers.
    let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    match other.set() {
        Ok(()) => Claim::AlreadyRunning,
        Err(e) => {
            tracing::warn!("another rumble is running but cannot be told, so this one starts too: {e}");
            Claim::Run(Session(None))
        }
    }
}

struct Reachable;

impl Global for Reachable {}

pub(crate) fn start(session: Session, cx: &mut App) {
    crate::tray::set_displayed(true, cx);
    let Some(event) = session.0 else { return };
    let (asked, requests) = async_channel::unbounded();
    let waiting = std::thread::Builder::new().name("single-instance".into()).spawn(move || while event.wait() && asked.try_send(()).is_ok() {});
    if let Err(e) = waiting {
        tracing::warn!("a further start of rumble will not show the window: {e}");
        return;
    }
    cx.set_global(Reachable);
    cx.spawn(async move |cx| {
        while requests.recv().await.is_ok() {
            cx.update(background::show);
        }
    })
    .detach();
}

/// Whether starting rumble once more brings this one forward.
pub(crate) fn is_reachable(cx: &App) -> bool {
    cx.has_global::<Reachable>()
}

pub(crate) fn enter_background(_cx: &mut App) {}

pub(crate) fn set_status(_text: &str, _cx: &mut App) {}

/// Windows sends the presses to the thread that has asked for the keys, so this runs beside the windows.
pub(crate) fn serve_shortcuts(orders: async_channel::Receiver<ShortcutOrder>, reports: async_channel::Sender<ShortcutReport>, cx: &App) {
    cx.spawn(async move |_| shortcuts::serve(orders, reports).await).detach();
}

/// Writes to the terminal that rumble was started from, if any. rumble itself opens none.
pub(crate) fn use_console() {
    // It fails if rumble was started otherwise. What is redirected to a file stays so.
    // SAFETY: no pointers.
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_start_finds_the_first_and_wakes_it() {
        let name = format!("Local\\rumble-test-{}", std::process::id());
        let Ok(Opened::New(first)) = Event::open(&name) else { panic!("nobody has it yet") };
        let waiting = std::thread::spawn(move || first.wait());
        let Ok(Opened::Known(second)) = Event::open(&name) else { panic!("the first one has it") };
        second.set().unwrap();
        assert!(waiting.join().unwrap());
        drop(second);
        assert!(matches!(Event::open(&name), Ok(Opened::New(_))), "it ends with the last rumble");
    }
}
