//! How long a text or an image the server accepts.

use mumble_client::mumble_proto::tcp::ServerConfig;

/// The limits the server stated. Until it does, nothing is known to be limited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerLimits {
    /// The longest text, in UTF-16 units and without the images in it. `None` when there is no limit.
    pub text: Option<usize>,
    /// The largest image, and the longest text with the images in it. `None` when there is no limit.
    pub image: Option<usize>,
    /// Whether the server leaves formatting in texts.
    pub html: bool,
    /// Whether the server lets its users record. Older ones do not say.
    pub recording: Option<bool>,
}

impl Default for ServerLimits {
    fn default() -> Self {
        Self { text: None, image: None, html: true, recording: None }
    }
}

/// Which limit a text exceeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TooLong {
    Text { length: usize, limit: usize },
    WithImages { length: usize, limit: usize },
}

impl ServerLimits {
    /// Takes what `config` states. The server may send only what changed, and writes zero for "no limit".
    pub fn apply(&mut self, config: &ServerConfig) {
        let limit = |length: u32| usize::try_from(length).ok().filter(|length| *length > 0);
        if let Some(length) = config.message_length {
            self.text = limit(length);
        }
        if let Some(length) = config.image_message_length {
            self.image = limit(length);
        }
        if let Some(allowed) = config.allow_html {
            self.html = allowed;
        }
        self.recording = config.recording_allowed.or(self.recording);
    }

    /// The limit that a text of `whole` units, `without_images` of them outside its images, exceeds. As the server
    /// decides it: a text within the text limit still has to stay within the other one.
    pub fn exceeded_by(self, whole: usize, without_images: usize) -> Option<TooLong> {
        let over = |length: usize, limit: Option<usize>| limit.filter(|limit| length > *limit);
        if let Some(limit) = over(without_images, self.text) {
            return Some(TooLong::Text { length: without_images, limit });
        }
        // Without formatting the server knows no images.
        over(whole, self.image.filter(|_| self.html)).map(|limit| TooLong::WithImages { length: whole, limit })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_limits_follow_what_the_server_states() {
        let mut limits = ServerLimits::default();
        limits.apply(&ServerConfig { message_length: Some(50), image_message_length: Some(1000), allow_html: Some(false), ..Default::default() });
        let stated = ServerLimits { text: Some(50), image: Some(1000), html: false, recording: None };
        assert_eq!(limits, stated);
        limits.apply(&ServerConfig::default());
        assert_eq!(limits, stated, "a message about something else changes nothing");
        limits.apply(&ServerConfig { message_length: Some(0), image_message_length: Some(0), ..Default::default() });
        assert_eq!((limits.text, limits.image), (None, None), "zero means no limit");
    }

    #[test]
    fn a_text_is_measured_without_and_with_its_images() {
        let limits = ServerLimits { text: Some(50), image: Some(1000), html: true, recording: None };
        assert_eq!(limits.exceeded_by(1000, 50), None);
        assert_eq!(limits.exceeded_by(1000, 51), Some(TooLong::Text { length: 51, limit: 50 }));
        assert_eq!(limits.exceeded_by(1001, 50), Some(TooLong::WithImages { length: 1001, limit: 1000 }));
        assert_eq!(ServerLimits { html: false, image: Some(10), ..limits }.exceeded_by(40, 40), None);
        assert_eq!(ServerLimits::default().exceeded_by(usize::MAX, usize::MAX), None);
    }
}
