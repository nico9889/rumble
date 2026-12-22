//! Notifications of the desktop.
//!
//! On Linux one cannot be replaced or taken back once it is sent, so those that come together are joined: the first is sent
//! at once, the next ones wait a little and become one.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use gpui::{App, Global, SystemNotification};

use crate::state::{DesktopText, NoticeKind};

/// The least time between two notifications.
const INTERVAL: Duration = Duration::from_secs(5);
/// How many notifications sent are remembered, for a click on one.
const REMEMBERED: usize = 32;
/// How much of a title and of a text is shown. The desktop cuts them too, but a server can send very long ones.
const TITLE_CHARS: usize = 80;
const BODY_CHARS: usize = 240;

/// One event to tell about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub kind: NoticeKind,
    pub text: DesktopText,
    /// The user to go to when it is clicked.
    pub from: Option<u32>,
}

/// Joins what comes together.
#[derive(Debug, Default)]
struct Queue {
    waiting: Vec<Note>,
    last: Option<Instant>,
}

impl Queue {
    fn push(&mut self, mut note: Note) {
        note.text = DesktopText { title: shortened(&note.text.title, TITLE_CHARS), body: shortened(&note.text.body, BODY_CHARS) };
        self.waiting.push(note);
    }

    /// How long what waits still has to. `None` if nothing does.
    fn wait(&self, now: Instant) -> Option<Duration> {
        let since = |last| INTERVAL.saturating_sub(now.duration_since(last));
        (!self.waiting.is_empty()).then(|| self.last.map_or(Duration::ZERO, since))
    }

    /// All that waits as one, if it is time: the most personal event, the last of these, and how many more there are.
    fn take(&mut self, now: Instant) -> Option<Note> {
        self.wait(now).filter(Duration::is_zero)?;
        let waiting = std::mem::take(&mut self.waiting);
        let more = waiting.len() - 1;
        let mut note = waiting.into_iter().rev().min_by_key(|note| note.kind)?;
        self.last = Some(now);
        if more > 0 {
            let separator = if note.text.body.is_empty() { "" } else { "\n" };
            note.text.body.push_str(&format!("{separator}And {more} more"));
        }
        Some(note)
    }
}

/// `text` on one line, without control characters, and at most `max` characters long.
fn shortened(text: &str, max: usize) -> String {
    // More than is shown need not be looked at.
    let start: String = text.chars().take(max * 4).map(|c| if c.is_control() { ' ' } else { c }).collect();
    let line = start.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", line[..end].trim_end()),
        None => line,
    }
}

/// `text` for a desktop that reads it as markup, as those of Linux may: a message must not draw links or formats there.
fn escaped(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

#[derive(Default)]
struct Notifier {
    queue: Queue,
    /// Whether something is going to send what waits.
    scheduled: bool,
    sent: u64,
    /// The tag of each notification sent and whom it is from.
    senders: VecDeque<(String, u32)>,
}

impl Global for Notifier {}

/// Makes notifications possible. `on_click` brings the program in front, and goes to the user that one is from.
pub fn init(on_click: impl Fn(Option<u32>, &mut App) + 'static, cx: &mut App) {
    cx.set_global(Notifier::default());
    cx.on_system_notification_response(move |response, cx| {
        let senders = &cx.global::<Notifier>().senders;
        let from = senders.iter().find(|(tag, _)| *tag == response.tag.as_ref()).map(|(_, from)| *from);
        on_click(from, cx);
    });
}

/// Forgets whom the notifications are from: on another connection the same number is somebody else.
pub fn forget_senders(cx: &mut App) {
    let notifier = cx.default_global::<Notifier>();
    notifier.senders.clear();
    for note in &mut notifier.queue.waiting {
        note.from = None;
    }
}

/// Tells about `note`, unless the user is looking at rumble.
pub fn tell(note: Note, cx: &mut App) {
    if cx.active_window().is_some() {
        return;
    }
    cx.default_global::<Notifier>().queue.push(note);
    send(cx);
}

/// Sends what waits, now or when it is time.
fn send(cx: &mut App) {
    let now = cx.background_executor().now();
    let notifier = cx.default_global::<Notifier>();
    if let Some(note) = notifier.queue.take(now) {
        notifier.sent += 1;
        let tag = format!("rumble-{}", notifier.sent);
        if let Some(from) = note.from {
            notifier.senders.push_back((tag.clone(), from));
            if notifier.senders.len() > REMEMBERED {
                notifier.senders.pop_front();
            }
        }
        let body = if cfg!(any(target_os = "linux", target_os = "freebsd")) { escaped(&note.text.body) } else { note.text.body };
        cx.show_system_notification(SystemNotification { tag: tag.into(), title: note.text.title.into(), body: body.into(), actions: Vec::new() });
        return;
    }
    let Some(wait) = notifier.queue.wait(now).filter(|_| !notifier.scheduled) else { return };
    notifier.scheduled = true;
    cx.spawn(async move |cx| {
        cx.background_executor().timer(wait).await;
        cx.update(|cx| {
            let looking = cx.active_window().is_some();
            let notifier = cx.default_global::<Notifier>();
            notifier.scheduled = false;
            // The user has come back and sees it all.
            if looking {
                notifier.queue.waiting.clear();
            }
            send(cx);
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(kind: NoticeKind, title: &str, from: Option<u32>) -> Note {
        Note { kind, text: DesktopText { title: title.into(), body: "text".into() }, from }
    }

    #[test]
    fn what_comes_together_is_joined_under_the_most_personal_event() {
        let mut queue = Queue::default();
        let start = Instant::now();
        assert_eq!((queue.wait(start), queue.take(start)), (None, None));
        queue.push(note(NoticeKind::ChannelMessage, "Anna in Lobby", Some(2)));
        assert_eq!(queue.take(start).expect("the first goes at once").text.title, "Anna in Lobby");

        queue.push(note(NoticeKind::PrivateMessage, "Bob", Some(3)));
        queue.push(note(NoticeKind::PrivateMessage, "Carl", Some(4)));
        queue.push(note(NoticeKind::FriendConnected, "Dora connected", Some(5)));
        let soon = start + Duration::from_secs(1);
        assert_eq!((queue.take(soon), queue.wait(soon)), (None, Some(INTERVAL - Duration::from_secs(1))));
        let joined = queue.take(start + INTERVAL).expect("it is time");
        assert_eq!((joined.text.title.as_str(), joined.text.body.as_str(), joined.from), ("Carl", "text\nAnd 2 more", Some(4)));
        assert_eq!(queue.wait(start + INTERVAL), None);
    }

    #[test]
    fn a_text_is_one_short_line() {
        assert_eq!(shortened("a\n b\u{7}c", 10), "a b c");
        assert_eq!(shortened("àèìòù", 5), "àèìòù");
        assert_eq!(shortened("àèì òù", 4), "àèì…");
        assert_eq!(shortened(&"x".repeat(1_000_000), 3), "xxx…");
    }

    #[test]
    fn markup_is_shown_as_it_is_written() {
        assert_eq!(escaped("<a href=\"x\">R&D</a>"), "&lt;a href=\"x\"&gt;R&amp;D&lt;/a&gt;");
    }

    #[gpui::test]
    async fn they_come_only_while_no_window_is_in_front_and_a_click_names_the_sender(cx: &mut gpui::TestAppContext) {
        use std::{cell::RefCell, rc::Rc};
        let clicked = Rc::new(RefCell::new(Vec::new()));
        cx.update(|cx| {
            let clicked = clicked.clone();
            cx.set_app_identity("me.nico9889.rumble", "rumble");
            init(move |from, _| clicked.borrow_mut().push(from), cx);
            tell(note(NoticeKind::PrivateMessage, "Anna", Some(2)), cx);
            tell(note(NoticeKind::PrivateMessage, "Bob", Some(3)), cx);
        });
        assert_eq!(cx.shown_system_notifications().len(), 1);
        cx.executor().advance_clock(INTERVAL);
        cx.run_until_parked();
        let shown = cx.shown_system_notifications();
        assert_eq!(shown.iter().map(|shown| shown.title.as_ref()).collect::<Vec<_>>(), ["Anna", "Bob"]);

        let click = |tag: &gpui::SharedString| gpui::SystemNotificationResponse { tag: tag.clone(), action_id: None };
        cx.simulate_system_notification_response(click(&shown[1].tag));
        cx.update(forget_senders);
        cx.simulate_system_notification_response(click(&shown[0].tag));
        assert_eq!(*clicked.borrow(), [Some(3), None]);

        let (_, cx) = cx.add_window_view(|_, _| gpui::Empty);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.executor().advance_clock(INTERVAL);
        cx.update(|_, cx| tell(note(NoticeKind::PrivateMessage, "Carl", None), cx));
        cx.executor().advance_clock(INTERVAL);
        cx.run_until_parked();
        assert_eq!(cx.shown_system_notifications().len(), 2, "the user is looking at rumble");
    }
}
