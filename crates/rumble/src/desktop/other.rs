use gpui::App;

use super::{Claim, Instances, ShortcutOrder, ShortcutReport};

pub(crate) struct Session;

pub(crate) fn claim(_instances: Instances) -> Claim {
    Claim::Run(Session)
}

pub(crate) fn start(_session: Session, cx: &mut App) {
    crate::tray::set_displayed(true, cx);
}

pub(crate) fn is_reachable(_cx: &App) -> bool {
    false
}

pub(crate) fn enter_background(_cx: &mut App) {}

pub(crate) fn set_status(_text: &str, _cx: &mut App) {}

pub(crate) fn serve_shortcuts(_orders: async_channel::Receiver<ShortcutOrder>, _reports: async_channel::Sender<ShortcutReport>, _cx: &App) {}
