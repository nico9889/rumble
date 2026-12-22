//! The users registered on the server (`planning/WP-R12-moderation.md`).
//!
//! The server does not answer a change, and says nothing when it does not make one: the list has to be asked for again.

use chrono::{DateTime, NaiveDateTime, Utc};
use mumble_client::mumble_proto::tcp::{user_list, UserList};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredUser {
    pub id: u32,
    pub name: String,
    pub last_seen: Option<DateTime<Utc>>,
    pub last_channel: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistrationChange {
    Rename { id: u32, name: String },
    Remove(Vec<u32>),
}

impl From<user_list::User> for RegisteredUser {
    fn from(user: user_list::User) -> Self {
        Self {
            id: user.user_id,
            last_seen: user.last_seen.as_deref().and_then(server_time),
            last_channel: user.last_channel,
            name: user.name.unwrap_or_default(),
        }
    }
}

impl From<RegistrationChange> for UserList {
    fn from(change: RegistrationChange) -> Self {
        let user = |user_id, name| user_list::User { user_id, name, ..Default::default() };
        let users = match change {
            RegistrationChange::Rename { id, name } => vec![user(id, Some(name))],
            // Without a name: that is what removes them.
            RegistrationChange::Remove(ids) => ids.into_iter().map(|id| user(id, None)).collect(),
        };
        Self { users }
    }
}

/// The server's times are UTC, with or without the "Z".
pub(super) fn server_time(text: &str) -> Option<DateTime<Utc>> {
    let without_zone = || text.parse::<NaiveDateTime>().ok().map(|time| time.and_utc());
    text.parse().ok().or_else(without_zone)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_read_with_and_without_the_zone() {
        let expected = "2026-12-22T10:00:00Z".parse().ok();
        for text in ["2026-12-22T10:00:00Z", "2026-12-22T10:00:00", "2026-12-22T10:00:00.000Z"] {
            assert_eq!(server_time(text), expected, "{text}");
        }
        assert_eq!((server_time(""), server_time("yesterday")), (None, None));
    }

    #[test]
    fn a_change_names_only_the_users_it_concerns() {
        let names = |change| UserList::from(change).users.into_iter().map(|user| (user.user_id, user.name)).collect::<Vec<_>>();
        assert_eq!(names(RegistrationChange::Rename { id: 3, name: "amy".into() }), [(3, Some("amy".into()))]);
        assert_eq!(names(RegistrationChange::Remove(vec![3, 4])), [(3, None), (4, None)]);
    }
}
