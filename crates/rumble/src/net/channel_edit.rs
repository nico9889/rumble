//! What an administrator changes about a channel (`planning/WP-R11-channels.md`).

use mumble_client::mumble_proto::tcp::ChannelState;

/// A change of a channel. The server refuses all of it when it refuses one field, and refuses a name that is the channel's
/// own already, so only what really changed may be `Some`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChannelEdit {
    /// Moves the channel into this one.
    pub parent: Option<u32>,
    pub name: Option<String>,
    /// HTML; empty removes the description.
    pub description: Option<String>,
    pub position: Option<i32>,
    /// 0 leaves it to the server's own limit.
    pub max_users: Option<u32>,
}

impl ChannelEdit {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub(super) fn into_message(self, channel_id: u32) -> ChannelState {
        let Self { parent, name, description, position, max_users } = self;
        ChannelState { channel_id: Some(channel_id), parent, name, description, position, max_users, ..Default::default() }
    }

    /// Whether `news`, about the same channel, says that this change was made.
    pub fn is_done_by(&self, news: &ChannelState) -> bool {
        fn agrees<T: PartialEq>(wanted: &Option<T>, told: &Option<T>) -> bool {
            wanted.is_none() || wanted == told
        }
        agrees(&self.parent, &news.parent)
            && agrees(&self.name, &news.name)
            && agrees(&self.position, &news.position)
            && agrees(&self.max_users, &news.max_users)
            // The server may clean the text, and announces a long one by its hash.
            && (self.description.is_none() || news.description.is_some() || news.description_hash.is_some())
    }
}

/// A channel to add.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewChannel {
    pub parent: u32,
    pub name: String,
    /// HTML.
    pub description: String,
    pub position: i32,
    /// 0 leaves it to the server's own limit.
    pub max_users: u32,
    /// The server removes the channel when its last user leaves, and moves whoever adds it there.
    pub temporary: bool,
}

impl NewChannel {
    pub(super) fn into_message(self) -> ChannelState {
        let Self { parent, name, description, position, max_users, temporary } = self;
        ChannelState {
            parent: Some(parent),
            name: Some(name),
            description: Some(description),
            position: Some(position),
            max_users: Some(max_users),
            temporary: Some(temporary),
            ..Default::default()
        }
    }

    /// Whether `news` is about this channel. Two channels with the same parent cannot have the same name.
    pub fn is_done_by(&self, news: &ChannelState) -> bool {
        news.channel_id.is_some() && news.parent == Some(self.parent) && news.name.as_ref() == Some(&self.name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_edit_is_done_when_the_news_has_every_changed_field() {
        let edit = ChannelEdit { name: Some("New".into()), description: Some("<b>long</b>".into()), ..Default::default() };
        let news = ChannelState { channel_id: Some(3), name: Some("New".into()), description_hash: Some(vec![1; 20]), ..Default::default() };
        assert!(edit.is_done_by(&news));
        assert!(!edit.is_done_by(&ChannelState { description_hash: None, ..news.clone() }));
        assert!(!edit.is_done_by(&ChannelState { name: Some("Other".into()), ..news.clone() }));
        assert!(!edit.is_done_by(&ChannelState { channel_id: Some(3), links_add: vec![1], ..Default::default() }), "somebody else's change");
    }
}
