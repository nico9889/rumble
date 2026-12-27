//! Shortcuts for every program, from the hot keys of Windows. Windows gives a hot key to one program and to no other, so a key
//! that another one has already is not taken. The keys are those of rumble's settings: Windows asks the user nothing.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::{Arc, Mutex, PoisonError};

use async_channel::{Receiver, Sender};
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};

use crate::desktop::{KeyOwner, ShortcutOrder, ShortcutReport};
use crate::state::Offer;

/// The names of the actions, by the number of the hot key.
type Names = Arc<Mutex<HashMap<u32, String>>>;

/// Serves the orders until there are no more. Has to run on the thread of the windows.
pub(super) async fn serve(orders: Receiver<ShortcutOrder>, reports: Sender<ShortcutReport>) {
    let mut keys = match Keys::new(reports) {
        Ok(keys) => keys,
        Err(e) => {
            tracing::warn!("no shortcuts in other programs: {e}");
            return;
        }
    };
    keys.report_presses();
    let _ = keys.reports.try_send(ShortcutReport::Available(KeyOwner::Rumble));
    while let Ok(order) = orders.recv().await {
        keys.obey(order);
    }
}

struct Keys {
    manager: GlobalHotKeyManager,
    names: Names,
    reports: Sender<ShortcutReport>,
    offers: Option<Vec<Offer>>,
    taken: Vec<HotKey>,
    /// How many fields are recording a key, which they would not see if it were a hot key.
    pauses: usize,
}

impl Keys {
    fn new(reports: Sender<ShortcutReport>) -> global_hotkey::Result<Self> {
        let manager = GlobalHotKeyManager::new()?;
        Ok(Self { manager, names: Names::default(), reports, offers: None, taken: Vec::new(), pauses: 0 })
    }

    /// From now on, also after `self`: the whole program has only one receiver of the presses.
    fn report_presses(&self) {
        let (names, reports) = (self.names.clone(), self.reports.clone());
        GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
            let Some(name) = names.lock().unwrap_or_else(PoisonError::into_inner).get(&event.id).cloned() else { return };
            // It fails only while rumble ends.
            let _ = reports.try_send(match event.state {
                HotKeyState::Pressed => ShortcutReport::Down(name),
                HotKeyState::Released => ShortcutReport::Up(name),
            });
        }));
    }

    fn obey(&mut self, order: ShortcutOrder) {
        match order {
            ShortcutOrder::Offer(offers) => self.offers = Some(offers),
            ShortcutOrder::Withdraw => self.offers = None,
            ShortcutOrder::Pause => self.pauses += 1,
            ShortcutOrder::Resume => self.pauses = self.pauses.saturating_sub(1),
            // Windows has no page for them.
            ShortcutOrder::Configure => return,
        }
        self.release();
        if self.pauses == 0 {
            self.take();
        }
    }

    fn release(&mut self) {
        for key in self.taken.drain(..) {
            if let Err(e) = self.manager.unregister(key) {
                tracing::warn!("a shortcut was not given back: {e}");
            }
        }
        // Nobody will say any more that these are up.
        for (_, name) in self.names.lock().unwrap_or_else(PoisonError::into_inner).drain() {
            let _ = self.reports.try_send(ShortcutReport::Up(name));
        }
    }

    /// Takes the keys of the offer, and reports what it has got.
    fn take(&mut self) {
        let Some(offers) = &self.offers else { return };
        let mut names = self.names.lock().unwrap_or_else(PoisonError::into_inner);
        let mut keys = Vec::with_capacity(offers.len());
        for offer in offers {
            let mut text = String::new();
            if let Some((key, readable)) = offer.wish.as_deref().and_then(hot_key) {
                // Two actions with one key: the first one has it.
                if let Entry::Vacant(place) = names.entry(key.id()) {
                    match self.manager.register(key) {
                        Ok(()) => {
                            place.insert(offer.name.clone());
                            self.taken.push(key);
                            text = readable;
                        }
                        Err(e) => tracing::info!("Windows does not give {readable} to \"{}\": {e}", offer.name),
                    }
                }
            }
            keys.push((offer.name.clone(), text));
        }
        let _ = self.reports.try_send(ShortcutReport::Keys(keys));
    }
}

/// The hot key for the wish of an [`Offer`], and its text for the user.
fn hot_key(wish: &str) -> Option<(HotKey, String)> {
    let mut parts: Vec<&str> = wish.split('+').collect();
    let key = parts.pop()?;
    let (code, name) = match key {
        "Return" => ("Enter".to_string(), "Enter"),
        "BackSpace" => ("Backspace".to_string(), "Backspace"),
        "Page_Up" => ("PageUp".to_string(), "Page Up"),
        "Page_Down" => ("PageDown".to_string(), "Page Down"),
        "Left" | "Right" | "Up" | "Down" => (format!("Arrow{key}"), key),
        "space" => ("Space".to_string(), "Space"),
        _ if key.len() == 1 && key.starts_with(|c: char| c.is_ascii_digit()) => (format!("Digit{key}"), key),
        _ if key.len() == 1 => (format!("Key{}", key.to_ascii_uppercase()), key),
        _ => (key.to_string(), key),
    };
    let code: Code = code.parse().ok()?;
    let mut modifiers = Modifiers::empty();
    let mut text = String::new();
    for part in parts {
        let (modifier, name) = match part {
            "CTRL" => (Modifiers::CONTROL, "Ctrl+"),
            "ALT" => (Modifiers::ALT, "Alt+"),
            "SHIFT" => (Modifiers::SHIFT, "Shift+"),
            "LOGO" => (Modifiers::META, "Win+"),
            _ => return None,
        };
        modifiers |= modifier;
        text += name;
    }
    text += &if name.len() == 1 { name.to_ascii_uppercase() } else { name.to_string() };
    Some((HotKey::new(Some(modifiers), code), text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wish_becomes_a_hot_key() {
        let read = |wish: &str| hot_key(wish).map(|(key, text)| (key.mods, key.key, text));
        assert_eq!(read("F8"), Some((Modifiers::empty(), Code::F8, "F8".into())));
        assert_eq!(read("CTRL+SHIFT+m"), Some((Modifiers::CONTROL | Modifiers::SHIFT, Code::KeyM, "Ctrl+Shift+M".into())));
        assert_eq!(read("ALT+LOGO+Page_Up"), Some((Modifiers::ALT | Modifiers::META, Code::PageUp, "Alt+Win+Page Up".into())));
        assert_eq!(read("CTRL+7"), Some((Modifiers::CONTROL, Code::Digit7, "Ctrl+7".into())));
        for key in ["Return", "Tab", "BackSpace", "Page_Down", "Left", "Right", "Up", "Down", "Home", "End", "Insert", "Delete", "Escape", "space", "F24"] {
            assert!(read(&format!("CTRL+{key}")).is_some(), "{key}");
        }
        assert_eq!((read("CTRL+ò"), read("HYPER+a"), read("")), (None, None, None));
    }

    /// Asks Windows for real keys.
    #[test]
    fn keys_are_taken_once_and_given_back() {
        let (reports, told) = async_channel::unbounded();
        let mut keys = Keys::new(reports).unwrap();
        let offer = |name: &str, wish: Option<&str>| Offer { name: name.into(), description: name.into(), wish: wish.map(Into::into) };
        let offers = vec![offer("talk", Some("CTRL+ALT+SHIFT+F23")), offer("mute", None), offer("twice", Some("CTRL+ALT+SHIFT+F23"))];
        let expected = ShortcutReport::Keys(vec![("talk".into(), "Ctrl+Alt+Shift+F23".into()), ("mute".into(), String::new()), ("twice".into(), String::new())]);
        keys.obey(ShortcutOrder::Offer(offers));
        assert_eq!(told.try_recv(), Ok(expected.clone()));

        let other = GlobalHotKeyManager::new().unwrap();
        let (key, _) = hot_key("CTRL+ALT+SHIFT+F23").unwrap();
        assert!(other.register(key).is_err(), "rumble has it");
        keys.obey(ShortcutOrder::Pause);
        assert_eq!(told.try_recv(), Ok(ShortcutReport::Up("talk".into())));
        assert!(told.is_empty());
        other.register(key).unwrap();
        keys.obey(ShortcutOrder::Resume);
        assert!(matches!(told.try_recv(), Ok(ShortcutReport::Keys(keys)) if keys.iter().all(|(_, text)| text.is_empty())), "now the other one has it");
        other.unregister(key).unwrap();
        keys.obey(ShortcutOrder::Resume);
        assert_eq!(told.try_recv(), Ok(expected));
        keys.obey(ShortcutOrder::Withdraw);
        assert_eq!((keys.taken.len(), told.try_recv()), (0, Ok(ShortcutReport::Up("talk".into()))));
        assert!(told.is_empty());
    }

    #[test]
    #[ignore = "presses a key, which any program can see"]
    fn a_press_is_reported_with_its_end() {
        use std::time::{Duration, Instant};

        use windows::Win32::UI::Input::KeyboardAndMouse::{KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, VK_F23, keybd_event};
        use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW};

        let (reports, told) = async_channel::unbounded();
        let mut keys = Keys::new(reports).unwrap();
        keys.report_presses();
        keys.obey(ShortcutOrder::Offer(vec![Offer { name: "talk".into(), description: "Talk".into(), wish: Some("F23".into()) }]));
        assert_eq!(told.try_recv(), Ok(ShortcutReport::Keys(vec![("talk".into(), "F23".into())])));

        // As the windows of rumble do it.
        let run_for = |time: Duration| {
            let end = Instant::now() + time;
            while Instant::now() < end {
                let mut message = MSG::default();
                // SAFETY: `message` lives longer than the calls.
                while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
                    // SAFETY: as above.
                    unsafe { DispatchMessageW(&message) };
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        // SAFETY: no pointers.
        let press = |flags: KEYBD_EVENT_FLAGS| unsafe { keybd_event(VK_F23.0 as u8, 0, flags, 0) };
        for _ in 0..2 {
            press(KEYBD_EVENT_FLAGS(0));
            run_for(Duration::from_millis(300));
            assert_eq!((told.try_recv(), told.len()), (Ok(ShortcutReport::Down("talk".into())), 0));
            press(KEYEVENTF_KEYUP);
            run_for(Duration::from_millis(100));
            assert_eq!((told.try_recv(), told.len()), (Ok(ShortcutReport::Up("talk".into())), 0));
        }
    }
}
