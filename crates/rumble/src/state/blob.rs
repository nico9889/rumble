//! Values the server may announce by hash and send only on request: avatars, comments, channel descriptions.

use mumble_client::blob::{BlobKnown, BlobUpdate};

/// One such value. The server's words are read by librumble ([`BlobUpdate`]); this type keeps what they add up to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blob<T>(State<T>);

#[derive(Debug, Clone, PartialEq, Eq)]
enum State<T> {
    Absent,
    /// The server has it; nobody asked yet.
    Announced(Vec<u8>),
    /// Asked for. A server that never answers is not asked again until it announces another hash.
    Requested(Vec<u8>),
    /// `hash` is `None` for a value that arrived whole.
    Loaded { hash: Option<Vec<u8>>, value: T },
    /// It arrived and cannot be shown (for example, not an image).
    Unusable(Vec<u8>),
}

impl<T> Default for Blob<T> {
    fn default() -> Self {
        Self(State::Absent)
    }
}

impl<T> Blob<T> {
    /// What librumble needs to read the next message about this value.
    pub fn known(&self) -> BlobKnown {
        if self.hash().is_some() { BlobKnown::Hash } else { BlobKnown::Content }
    }

    /// Folds what a message says. `parse` turns content into the value, `None` if it cannot be shown.
    pub fn apply(&mut self, update: BlobUpdate<'_>, parse: impl FnOnce(&[u8]) -> Option<T>) {
        match update {
            BlobUpdate::Unchanged => {}
            BlobUpdate::Cleared => self.0 = State::Absent,
            BlobUpdate::Inline(content) => {
                self.0 = parse(content).map_or(State::Absent, |value| State::Loaded { hash: None, value });
            }
            // The hash already known: what was loaded is still right.
            BlobUpdate::Announced(hash) if self.hash() == Some(hash) => {}
            BlobUpdate::Announced(hash) => self.0 = State::Announced(hash.to_vec()),
            BlobUpdate::Answer(content) => {
                let Some(hash) = self.hash().map(<[u8]>::to_vec) else { return };
                self.0 = match parse(content) {
                    Some(value) => State::Loaded { hash: Some(hash), value },
                    None => State::Unusable(hash),
                };
            }
        }
    }

    /// Whether the server must be asked for the value now. The caller sends the request.
    #[must_use]
    pub fn start_request(&mut self) -> bool {
        let State::Announced(hash) = &mut self.0 else { return false };
        self.0 = State::Requested(std::mem::take(hash));
        true
    }

    /// Drops a value the server can send again. Returns whether there was one.
    pub fn unload(&mut self) -> bool {
        let State::Loaded { hash: Some(hash), .. } = &mut self.0 else { return false };
        self.0 = State::Announced(std::mem::take(hash));
        true
    }

    pub fn value(&self) -> Option<&T> {
        match &self.0 {
            State::Loaded { value, .. } => Some(value),
            _ => None,
        }
    }

    /// Whether there is a value to show, loaded or not.
    pub fn exists(&self) -> bool {
        !matches!(self.0, State::Absent | State::Unusable(_))
    }

    fn hash(&self) -> Option<&[u8]> {
        match &self.0 {
            State::Announced(hash) | State::Requested(hash) | State::Unusable(hash) => Some(hash),
            State::Loaded { hash, .. } => hash.as_deref(),
            State::Absent => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(content: &[u8]) -> Option<String> {
        String::from_utf8(content.to_vec()).ok()
    }

    fn announced() -> Blob<String> {
        let mut blob = Blob::default();
        blob.apply(BlobUpdate::Announced(&[1]), text);
        blob
    }

    #[test]
    fn a_hash_is_asked_for_once_and_its_answer_loads_the_value() {
        let mut blob = announced();
        assert!(blob.exists() && blob.value().is_none());
        assert_eq!(blob.known(), BlobKnown::Hash);
        assert!(blob.start_request());
        assert!(!blob.start_request());
        blob.apply(BlobUpdate::Answer(b"hello"), text);
        assert_eq!(blob.value().map(String::as_str), Some("hello"));
        assert_eq!(blob.known(), BlobKnown::Hash, "a later answer still refers to the hash");
    }

    #[test]
    fn a_new_hash_while_waiting_is_asked_for_again() {
        let mut blob = announced();
        assert!(blob.start_request());
        blob.apply(BlobUpdate::Announced(&[2]), text);
        assert!(blob.start_request());
    }

    #[test]
    fn the_same_hash_again_keeps_the_value() {
        let mut blob = announced();
        blob.apply(BlobUpdate::Answer(b"hello"), text);
        blob.apply(BlobUpdate::Announced(&[1]), text);
        assert!(blob.value().is_some());
        blob.apply(BlobUpdate::Announced(&[2]), text);
        assert!(blob.value().is_none());
    }

    #[test]
    fn a_cleared_value_is_gone() {
        let mut blob = announced();
        blob.apply(BlobUpdate::Cleared, text);
        assert_eq!(blob, Blob::default());
        assert!(!blob.exists());
    }

    #[test]
    fn unusable_content_is_not_asked_for_again() {
        let mut blob = announced();
        assert!(blob.start_request());
        blob.apply(BlobUpdate::Answer(&[0xff]), text);
        assert!(!blob.exists());
        assert!(!blob.start_request());
        blob.apply(BlobUpdate::Announced(&[1]), text);
        assert!(!blob.start_request());
    }

    #[test]
    fn only_a_value_the_server_can_send_again_is_unloaded() {
        let mut blob = Blob::default();
        blob.apply(BlobUpdate::Inline(b"hi"), text);
        assert!(!blob.unload());
        let mut blob = announced();
        blob.apply(BlobUpdate::Answer(b"hello"), text);
        assert!(blob.unload());
        assert!(blob.start_request());
    }
}
