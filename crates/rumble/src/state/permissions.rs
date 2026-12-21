//! What the server lets the local user do, per channel (WP-R04, wave 1).
//!
//! The answers only decide what the interface offers. The server checks every action again, and a refusal still
//! arrives as a `PermissionDenied`.

use std::collections::{BTreeMap, BTreeSet};

use mumble_client::permissions::Permissions;

/// The permissions the server has told this connection about, and the questions still open.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KnownPermissions {
    granted: BTreeMap<u32, Permissions>,
    requested: BTreeSet<u32>,
}

impl KnownPermissions {
    /// The permissions in `channel_id`, `None` until the server has answered.
    pub fn get(&self, channel_id: u32) -> Option<Permissions> {
        self.granted.get(&channel_id).copied()
    }

    /// Records the server's answer for `channel_id`.
    pub fn grant(&mut self, channel_id: u32, permissions: Permissions) {
        self.requested.remove(&channel_id);
        self.granted.insert(channel_id, permissions);
    }

    /// Whether the server must be asked about `channel_id`. The channel then counts as asked, so a second call
    /// returns `false` until the permissions are dropped.
    #[must_use]
    pub fn start_request(&mut self, channel_id: u32) -> bool {
        !self.granted.contains_key(&channel_id) && self.requested.insert(channel_id)
    }

    /// Drops everything, open questions included: the server says that permissions changed.
    pub fn clear(&mut self) {
        self.granted.clear();
        self.requested.clear();
    }

    /// Drops what is known about removed channels, whose ids the server can use again.
    pub fn forget(&mut self, channels: &BTreeSet<u32>) {
        self.granted.retain(|id, _| !channels.contains(id));
        self.requested.retain(|id| !channels.contains(id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_channel_is_asked_about_once_until_the_permissions_are_dropped() {
        let mut known = KnownPermissions::default();
        assert!(known.start_request(3));
        assert!(!known.start_request(3), "the answer is still pending");
        known.grant(3, Permissions::ENTER);
        assert!(!known.start_request(3), "the answer is known");
        assert_eq!(known.get(3), Some(Permissions::ENTER));

        known.clear();
        assert_eq!(known.get(3), None);
        assert!(known.start_request(3));
        known.clear();
        assert!(known.start_request(3), "a dropped question can be asked again");
    }

    #[test]
    fn an_empty_answer_is_an_answer() {
        let mut known = KnownPermissions::default();
        known.grant(3, Permissions::NONE);
        assert_eq!(known.get(3), Some(Permissions::NONE));
        assert!(!known.start_request(3));
    }

    #[test]
    fn a_removed_channel_leaves_nothing_behind() {
        let mut known = KnownPermissions::default();
        known.grant(3, Permissions::WRITE);
        known.grant(4, Permissions::ENTER);
        assert!(known.start_request(5));
        known.forget(&BTreeSet::from([3, 5]));
        assert_eq!(known.get(3), None);
        assert!(known.start_request(5));
        assert_eq!(known.get(4), Some(Permissions::ENTER));
    }
}
