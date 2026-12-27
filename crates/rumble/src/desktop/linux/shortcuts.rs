//! The portal for shortcuts that work in every program, `org.freedesktop.portal.GlobalShortcuts`.
//!
//! Written on `zbus` instead of `ashpd`: up to 0.14 that one cannot read an answer with an action that has no key, as GNOME
//! gives it. All signals come through one stream, so that the end of a press never overtakes its beginning.

use std::collections::HashMap;

use async_channel::{Receiver, Sender};
use zbus::blocking::MessageIterator;
use zbus::message::{Message, Type};
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, MatchRule};

use super::PATIENCE;
use crate::app_identity;
use crate::desktop::{KeyOwner, ShortcutOrder, ShortcutReport};
use crate::state::Offer;

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const SHORTCUTS: &str = "org.freedesktop.portal.GlobalShortcuts";
const REQUEST: &str = "org.freedesktop.portal.Request";
const SESSION: &str = "org.freedesktop.portal.Session";
/// The first version that opens the desktop's page for the keys.
const WITH_CONFIGURE: u32 = 2;

type Details = HashMap<String, OwnedValue>;

enum Input {
    Order(ShortcutOrder),
    Message(Message),
    /// Nobody gives orders any more.
    End,
}

/// What the portal has been asked and has not answered yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asked {
    Session,
    Keys,
}

/// Serves the orders until there are no more. Ends at once on a desktop without this portal.
pub(super) async fn serve(orders: Receiver<ShortcutOrder>, reports: Sender<ShortcutReport>) {
    if let Err(e) = try_serve(orders, &reports).await {
        tracing::info!("no shortcuts in other programs on this desktop: {e}");
        let _ = reports.try_send(ShortcutReport::Gone);
    }
}

async fn try_serve(orders: Receiver<ShortcutOrder>, reports: &Sender<ShortcutReport>) -> zbus::Result<()> {
    // Its own connection: the thread that reads it must see everything that comes in.
    let connection = zbus::connection::Builder::session()?.method_timeout(PATIENCE).build().await?;
    if !in_sandbox() {
        // Else the portal does not know which program asks. Only newer ones have it, and it must be the first call.
        let options: HashMap<&str, Value<'_>> = HashMap::new();
        let known = connection
            .call_method(Some(PORTAL), PATH, Some("org.freedesktop.host.portal.Registry"), "Register", &(app_identity::identifier(), options))
            .await;
        if let Err(e) = known {
            tracing::debug!("the desktop does not take the name of rumble: {e}");
        }
    }
    let version = connection.call_method(Some(PORTAL), PATH, Some("org.freedesktop.DBus.Properties"), "Get", &(SHORTCUTS, "version")).await?;
    let version = u32::try_from(version.body().deserialize::<OwnedValue>()?)?;
    let _ = reports.try_send(ShortcutReport::Available(KeyOwner::Desktop { can_configure: version >= WITH_CONFIGURE }));

    let inputs = listen(&connection, orders).await?;
    let mut portal = Portal { connection, reports: reports.clone(), offers: Vec::new(), session: None, asked: None, requests: 0 };
    while let Ok(input) = inputs.recv().await {
        match input {
            Input::Order(order) => portal.obey(order).await,
            Input::Message(message) => portal.hear(&message).await,
            Input::End => break,
        }
    }
    Ok(())
}

fn in_sandbox() -> bool {
    std::path::Path::new("/.flatpak-info").exists()
}

/// Joins the orders and the signals of the portal into one stream.
async fn listen(connection: &Connection, orders: Receiver<ShortcutOrder>) -> zbus::Result<Receiver<Input>> {
    let (found, inputs) = async_channel::unbounded();
    // Before the rules, so that no signal is missed.
    let messages = MessageIterator::from(zbus::blocking::Connection::from(connection.clone()));
    let bus = zbus::fdo::DBusProxy::new(connection).await?;
    let signals = || MatchRule::builder().msg_type(Type::Signal);
    for interface in [SHORTCUTS, REQUEST, SESSION] {
        bus.add_match_rule(signals().sender(PORTAL)?.interface(interface)?.build()).await?;
    }
    bus.add_match_rule(signals().interface("org.freedesktop.DBus")?.member("NameOwnerChanged")?.add_arg(PORTAL)?.build()).await?;

    std::thread::Builder::new()
        .name("shortcuts".into())
        .spawn({
            let found = found.clone();
            move || {
                for message in messages.map_while(Result::ok) {
                    if message.message_type() == Type::Signal && found.send_blocking(Input::Message(message)).is_err() {
                        break;
                    }
                }
            }
        })
        .map_err(|e| zbus::Error::InputOutput(std::sync::Arc::new(e)))?;
    std::thread::Builder::new()
        .name("shortcut-orders".into())
        .spawn(move || {
            while let Ok(order) = orders.recv_blocking() {
                if found.send_blocking(Input::Order(order)).is_err() {
                    return;
                }
            }
            let _ = found.send_blocking(Input::End);
        })
        .map_err(|e| zbus::Error::InputOutput(std::sync::Arc::new(e)))?;
    Ok(inputs)
}

struct Portal {
    connection: Connection,
    reports: Sender<ShortcutReport>,
    /// What rumble offers now. Empty while the user does not want any.
    offers: Vec<Offer>,
    session: Option<OwnedObjectPath>,
    asked: Option<(Asked, OwnedObjectPath)>,
    /// How many requests there have been. Each needs a name of its own.
    requests: u32,
}

impl Portal {
    async fn obey(&mut self, order: ShortcutOrder) {
        match order {
            ShortcutOrder::Offer(offers) => {
                self.offers = offers;
                self.begin().await;
            }
            ShortcutOrder::Withdraw => {
                self.offers.clear();
                self.leave().await;
            }
            // The keys are the desktop's, which rumble does not record.
            ShortcutOrder::Pause | ShortcutOrder::Resume => {}
            ShortcutOrder::Configure => {
                let Some(session) = &self.session else { return };
                let options: HashMap<&str, Value<'_>> = HashMap::new();
                if let Err(e) = self.connection.call_method(Some(PORTAL), PATH, Some(SHORTCUTS), "ConfigureShortcuts", &(session, "", options)).await {
                    tracing::warn!("the desktop does not show the keys of rumble: {e}");
                    self.tell(ShortcutReport::CannotConfigure);
                }
            }
        }
    }

    fn tell(&self, report: ShortcutReport) {
        // It fails only while rumble ends.
        let _ = self.reports.try_send(report);
    }

    /// Asks for a new session: each takes its actions only once.
    async fn begin(&mut self) {
        self.leave().await;
        let request = self.next_request(Asked::Session);
        let options = HashMap::from([("handle_token", Value::from(request.clone())), ("session_handle_token", Value::from(request))]);
        let asked = self.connection.call_method(Some(PORTAL), PATH, Some(SHORTCUTS), "CreateSession", &(options,)).await;
        self.check(asked);
    }

    /// Ends the session, and a dialog that is still open for it.
    async fn leave(&mut self) {
        if let Some((_, request)) = self.asked.take() {
            // It may have ended by itself.
            let _ = self.connection.call_method(Some(PORTAL), &request, Some(REQUEST), "Close", &()).await;
        }
        if let Some(session) = self.session.take() {
            let _ = self.connection.call_method(Some(PORTAL), &session, Some(SESSION), "Close", &()).await;
        }
    }

    /// Takes note of the next request, before it is made: the answer may come before the call returns. Returns its name.
    fn next_request(&mut self, asked: Asked) -> String {
        self.requests += 1;
        let name = format!("rumble{}", self.requests);
        let sender = self.connection.unique_name().map(|sender| sender.trim_start_matches(':').replace('.', "_")).unwrap_or_default();
        let path = format!("{PATH}/request/{sender}/{name}");
        self.asked = ObjectPath::try_from(path).ok().map(|path| (asked, path.into()));
        name
    }

    fn check(&mut self, called: zbus::Result<Message>) {
        if let Err(e) = called {
            tracing::warn!("the desktop does not take the shortcuts of rumble: {e}");
            self.asked = None;
            self.tell(ShortcutReport::Failed);
        }
    }

    async fn hear(&mut self, message: &Message) {
        let header = message.header();
        let member = header.member().map(|member| member.as_str()).unwrap_or_default();
        match header.interface().map(|interface| interface.as_str()) {
            Some(REQUEST) if member == "Response" => {
                let Some((asked, _)) = self.asked.take_if(|(_, request)| header.path().is_some_and(|path| *path == **request)) else { return };
                match message.body().deserialize::<(u32, Details)>() {
                    Ok((code, details)) => self.answered(asked, code, &details).await,
                    Err(e) => {
                        tracing::warn!("cannot read the desktop's answer about shortcuts: {e}");
                        self.tell(ShortcutReport::Failed);
                    }
                }
            }
            Some(SESSION) if member == "Closed" && header.path().is_some_and(|path| self.is_session(path)) => {
                self.session = None;
                self.asked = None;
                self.tell(ShortcutReport::Failed);
            }
            Some(SHORTCUTS) => self.reported(member, message),
            Some("org.freedesktop.DBus") => {
                let Ok((name, _, now)) = message.body().deserialize::<(String, String, String)>() else { return };
                if name != PORTAL || self.offers.is_empty() {
                    return;
                }
                // The session went with the portal.
                self.session = None;
                self.asked = None;
                self.tell(ShortcutReport::Interrupted);
                if !now.is_empty() {
                    self.begin().await;
                }
            }
            _ => {}
        }
    }

    fn is_session(&self, path: &ObjectPath<'_>) -> bool {
        self.session.as_ref().is_some_and(|session| **session == *path)
    }

    async fn answered(&mut self, asked: Asked, code: u32, details: &Details) {
        match asked {
            Asked::Session => {
                // The specification says text, and may one day keep to its own rule for paths.
                let session = details.get("session_handle").and_then(|handle| match &**handle {
                    Value::Str(path) => OwnedObjectPath::try_from(path.as_str()).ok(),
                    Value::ObjectPath(path) => Some(path.to_owned().into()),
                    _ => None,
                });
                let Some(session) = session.filter(|_| code == 0) else {
                    tracing::warn!("the desktop gives no session for shortcuts (answer {code})");
                    self.tell(ShortcutReport::Failed);
                    return;
                };
                let request = self.next_request(Asked::Keys);
                let shortcuts: Vec<(&str, HashMap<&str, Value<'_>>)> = self.offers.iter().map(described).collect();
                let options = HashMap::from([("handle_token", Value::from(request))]);
                let called = self.connection.call_method(Some(PORTAL), PATH, Some(SHORTCUTS), "BindShortcuts", &(&session, shortcuts, "", options)).await;
                self.session = Some(session);
                self.check(called);
            }
            Asked::Keys if code == 0 => {
                let keys = details.get("shortcuts").and_then(|list| Vec::<(String, Details)>::try_from(list.try_clone().ok()?).ok());
                self.tell(ShortcutReport::Keys(keys.unwrap_or_default().into_iter().map(key_of).collect()));
            }
            Asked::Keys => {
                // GNOME does not tell a refusal from a failure. Nothing asks again before the next offer.
                self.offers.clear();
                self.leave().await;
                self.tell(ShortcutReport::Refused);
            }
        }
    }

    fn reported(&self, member: &str, message: &Message) {
        let body = message.body();
        let report = match member {
            "Activated" | "Deactivated" => body.deserialize::<(ObjectPath<'_>, String, u64, Details)>().map(|(session, name, ..)| {
                (session.into(), if member == "Activated" { ShortcutReport::Down(name) } else { ShortcutReport::Up(name) })
            }),
            "ShortcutsChanged" => body
                .deserialize::<(ObjectPath<'_>, Vec<(String, Details)>)>()
                .map(|(session, keys)| (session.into(), ShortcutReport::Keys(keys.into_iter().map(key_of).collect()))),
            _ => return,
        };
        match report {
            Ok((session, report)) => {
                let session: OwnedObjectPath = session;
                if self.is_session(&session) {
                    self.tell(report);
                }
            }
            Err(e) => tracing::warn!("cannot read what the desktop says about a shortcut ({member}): {e}"),
        }
    }
}

fn described(offer: &Offer) -> (&str, HashMap<&'static str, Value<'_>>) {
    let wish = offer.wish.as_deref().map(|wish| ("preferred_trigger", Value::from(wish)));
    (&offer.name, [("description", Value::from(offer.description.as_str()))].into_iter().chain(wish).collect())
}

/// The name of an action and the desktop's text for its key, empty if it has none.
fn key_of((name, details): (String, Details)) -> (String, String) {
    let key = details.get("trigger_description").and_then(|text| <&str>::try_from(text).ok()).unwrap_or_default().to_string();
    (name, key)
}
