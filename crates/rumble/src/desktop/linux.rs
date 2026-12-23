//! The session bus: the name that only one rumble has, `org.freedesktop.Application` behind it, the Background portal, and
//! whether anybody shows the icons of the tray.
//!
//! Without a session bus rumble runs as before, and cannot be reached without its window.

mod shortcuts;

use std::collections::HashMap;
use std::time::Duration;

use gpui::{App, Global};
use zbus::blocking::{Connection, MessageIterator, connection, fdo::DBusProxy};
use zbus::names::BusName;
use zbus::zvariant::{OwnedValue, Value};

use super::{Claim, Instances, ShortcutOrder, ShortcutReport};
use crate::app_identity;
use crate::ui::background;

/// How long the bus, and the rumble that runs already, may take to answer.
const PATIENCE: Duration = Duration::from_secs(5);

const APPLICATION: &str = "org.freedesktop.Application";
const TRAY: (&str, &str, &str) = ("org.kde.StatusNotifierWatcher", "/StatusNotifierWatcher", "org.kde.StatusNotifierWatcher");
const PORTAL: (&str, &str, &str) = ("org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop", "org.freedesktop.portal.Background");

/// The longest status that the portal takes, in characters.
const STATUS_CHARS: usize = 96;

/// What the desktop asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Request {
    Show,
    Quit,
}

pub(crate) struct Session(Option<Bus>);

struct Bus {
    connection: Connection,
    requests: async_channel::Receiver<Request>,
    /// Whether another start of rumble comes to this one.
    has_name: bool,
}

/// `org.freedesktop.Application`, as the desktop calls it for the program of `me.nico9889.rumble.desktop`.
struct Application {
    requests: async_channel::Sender<Request>,
}

#[zbus::interface(name = "org.freedesktop.Application")]
impl Application {
    fn activate(&self, _platform_data: HashMap<String, OwnedValue>) {
        self.ask(Request::Show);
    }

    fn open(&self, _uris: Vec<String>, _platform_data: HashMap<String, OwnedValue>) {
        self.ask(Request::Show);
    }

    fn activate_action(&self, name: &str, _parameters: Vec<OwnedValue>, _platform_data: HashMap<String, OwnedValue>) -> zbus::fdo::Result<()> {
        if name != "quit" {
            return Err(zbus::fdo::Error::InvalidArgs(format!("there is no action {name}")));
        }
        self.ask(Request::Quit);
        Ok(())
    }
}

impl Application {
    fn ask(&self, request: Request) {
        // It fails only while rumble ends.
        let _ = self.requests.try_send(request);
    }
}

/// `/me/nico9889/rumble`: the path follows from the name, by the rules of that interface.
fn object_path(name: &str) -> String {
    format!("/{}", name.replace('.', "/").replace('-', "_"))
}

/// Takes the name of rumble, or tells the rumble that has it to come forward.
pub(crate) fn claim(instances: Instances) -> Claim {
    let name = app_identity::identifier();
    let bus = match instances {
        Instances::Several => connection::Builder::session().and_then(|bus| bus.method_timeout(PATIENCE).build()).map(without_name),
        Instances::One => match with_name(&name) {
            Err(zbus::Error::NameTaken) => match activate(&name) {
                Ok(()) => return Claim::AlreadyRunning,
                Err(e) => {
                    tracing::warn!("another rumble is running but does not answer, so this one starts too: {e}");
                    return claim(Instances::Several);
                }
            },
            result => result,
        },
    };
    Claim::Run(Session(bus.inspect_err(|e| tracing::info!("no session bus, so rumble needs its window: {e}")).ok()))
}

fn with_name(name: &str) -> zbus::Result<Bus> {
    let (asked, requests) = async_channel::unbounded();
    let connection = connection::Builder::session()?
        .method_timeout(PATIENCE)
        .serve_at(object_path(name), Application { requests: asked })?
        .replace_existing_names(false)
        .allow_name_replacements(false)
        .name(name)?
        .build()?;
    Ok(Bus { connection, requests, has_name: true })
}

fn without_name(connection: Connection) -> Bus {
    let (_, requests) = async_channel::unbounded();
    Bus { connection, requests, has_name: false }
}

fn activate(name: &str) -> zbus::Result<()> {
    let bus = connection::Builder::session()?.method_timeout(PATIENCE).build()?;
    let platform_data: HashMap<&str, Value<'_>> = HashMap::new();
    bus.call_method(Some(name), object_path(name), Some(APPLICATION), "Activate", &platform_data)?;
    Ok(())
}

struct Desktop {
    reachable: bool,
    /// To the task that speaks to the portal.
    to_portal: async_channel::Sender<String>,
    status: String,
}

impl Global for Desktop {}

/// Begins to listen to the desktop, once the main window is there.
pub(crate) fn start(session: Session, cx: &mut App) {
    let Some(Bus { connection, requests, has_name }) = session.0 else { return };
    let (to_portal, statuses) = async_channel::unbounded();
    cx.set_global(Desktop { reachable: has_name, to_portal, status: String::new() });

    cx.background_executor().spawn(tell_portal(connection.inner().clone(), statuses)).detach();
    cx.spawn(async move |cx| {
        while let Ok(request) = requests.recv().await {
            cx.update(|cx| match request {
                Request::Show => background::show(cx),
                // The desktop's close button for a program without a window: whoever presses it does not expect a question.
                Request::Quit => background::quit(cx),
            });
        }
    })
    .detach();

    let (found, displayed) = async_channel::unbounded();
    let watching = std::thread::Builder::new().name("tray-display".into()).spawn(move || {
        if let Err(e) = watch_tray(&connection, &found) {
            tracing::warn!("cannot find out whether the desktop shows icons in its tray: {e}");
        }
    });
    if let Err(e) = watching {
        tracing::warn!("cannot look for the tray of the desktop: {e}");
    }
    cx.spawn(async move |cx| {
        while let Ok(displayed) = displayed.recv().await {
            cx.update(|cx| crate::tray::set_displayed(displayed, cx));
        }
    })
    .detach();
}

/// Carries the orders to the desktop, and its reports back. The orders end the service when nobody can give any more.
pub(crate) fn serve_shortcuts(orders: async_channel::Receiver<ShortcutOrder>, reports: async_channel::Sender<ShortcutReport>, cx: &App) {
    cx.background_executor().spawn(shortcuts::serve(orders, reports)).detach();
}

/// Whether starting rumble once more brings this one forward.
pub(crate) fn is_reachable(cx: &App) -> bool {
    cx.try_global::<Desktop>().is_some_and(|desktop| desktop.reachable)
}

/// As if this were the one rumble that a second start would come to.
#[cfg(test)]
pub(crate) fn make_reachable(cx: &mut App) {
    cx.set_global(Desktop { reachable: true, to_portal: async_channel::unbounded().0, status: String::new() });
}

/// Tells the desktop that rumble goes on without a window.
pub(crate) fn enter_background(cx: &mut App) {
    if let Some(desktop) = cx.try_global::<Desktop>() {
        let _ = desktop.to_portal.try_send(desktop.status.clone());
    }
}

/// What the list of background programs says about rumble. Sent only while it can be in that list.
pub(crate) fn set_status(text: &str, cx: &mut App) {
    if cx.try_global::<Desktop>().is_none_or(|desktop| desktop.status == text) {
        return;
    }
    let in_background = !background::is_open(cx);
    let desktop = cx.global_mut::<Desktop>();
    desktop.status = text.to_string();
    if in_background {
        let _ = desktop.to_portal.try_send(desktop.status.clone());
    }
}

/// `text` as the portal takes it: one line, not too long.
fn portal_status(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(STATUS_CHARS) {
        // Room for the ellipsis.
        Some(_) => line.chars().take(STATUS_CHARS - 1).chain(['…']).collect(),
        None => line,
    }
}

/// Passes the statuses on. Outside of a sandbox the portal refuses them all, and lists no program either.
async fn tell_portal(connection: zbus::Connection, statuses: async_channel::Receiver<String>) {
    let mut asked = false;
    while let Ok(mut status) = statuses.recv().await {
        while let Ok(later) = statuses.try_recv() {
            status = later;
        }
        let told = async {
            if !asked {
                let options = HashMap::from([("reason", Value::from("To stay in the call without a window")), ("autostart", Value::from(false))]);
                connection.call_method(Some(PORTAL.0), PORTAL.1, Some(PORTAL.2), "RequestBackground", &("", options)).await?;
                asked = true;
            }
            let options = HashMap::from([("message", Value::from(portal_status(&status)))]);
            connection.call_method(Some(PORTAL.0), PORTAL.1, Some(PORTAL.2), "SetStatus", &(options,)).await
        };
        if let Err(e) = told.await {
            tracing::debug!("the desktop does not take a status of rumble: {e}");
        }
    }
}

/// Reports whether somebody shows the icons of the tray, now and after each change. Blocks as long as the bus is there.
fn watch_tray(connection: &Connection, found: &async_channel::Sender<bool>) -> zbus::Result<()> {
    let bus = DBusProxy::new(connection)?;
    // Before the first look, so that no change falls in between.
    let messages = MessageIterator::from(connection);
    let owner = zbus::MatchRule::builder().msg_type(zbus::message::Type::Signal).member("NameOwnerChanged")?.add_arg(TRAY.0)?.build();
    let hosts = zbus::MatchRule::builder().msg_type(zbus::message::Type::Signal).interface(TRAY.2)?.build();
    bus.add_match_rule(owner)?;
    bus.add_match_rule(hosts)?;

    let mut before = None;
    let mut look = || {
        let now = is_displayed(connection, &bus);
        // The other end is gone only while rumble ends.
        before.replace(now) == Some(now) || found.try_send(now).is_ok()
    };
    if !look() {
        return Ok(());
    }
    for message in messages {
        let message = message?;
        let member = message.header().member().map(|member| member.to_string());
        let concerns_tray = match member.as_deref() {
            Some("NameOwnerChanged") => message.body().deserialize::<(&str, &str, &str)>().is_ok_and(|(name, ..)| name == TRAY.0),
            Some("StatusNotifierHostRegistered" | "StatusNotifierHostUnregistered") => true,
            _ => false,
        };
        if concerns_tray && !look() {
            break;
        }
    }
    Ok(())
}

fn is_displayed(connection: &Connection, bus: &DBusProxy<'_>) -> bool {
    let Ok(name) = BusName::try_from(TRAY.0) else { return false };
    // Asking first keeps the question from starting a service.
    if !bus.name_has_owner(name).unwrap_or(false) {
        return false;
    }
    let property = connection.call_method(Some(TRAY.0), TRAY.1, Some("org.freedesktop.DBus.Properties"), "Get", &(TRAY.2, "IsStatusNotifierHostRegistered"));
    let hosted = property.and_then(|reply| Ok(bool::try_from(reply.body().deserialize::<OwnedValue>()?)?));
    // Who does not say, probably shows them: the property came later than the rest.
    hosted.unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_path_follows_from_the_name() {
        assert_eq!(object_path("me.nico9889.rumble"), "/me/nico9889/rumble");
    }

    #[test]
    fn a_status_fits_into_the_portal() {
        assert_eq!(portal_status("Lobby on\n Home"), "Lobby on Home");
        let long = portal_status(&"è".repeat(200));
        assert_eq!((long.chars().count(), long.chars().last()), (STATUS_CHARS, Some('…')));
        assert_eq!(portal_status(&"è".repeat(STATUS_CHARS)), "è".repeat(STATUS_CHARS));
    }
}
