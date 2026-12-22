//! Bounds the memory of the decoded images of a view.
//!
//! gpui decodes an image when it is first drawn and keeps the result until it is told to forget it. An image of a few
//! kilobytes can take a hundred megabytes decoded, so [`DecodedImages`] has gpui forget the images not drawn for longest;
//! they are decoded again when they come back into view.

use std::sync::Arc;

use gpui::App;

use crate::chat::Image;

/// What the decoded images of one view may take together: five photos of 12 megapixels, or twice the largest image rumble
/// accepts.
const MAX_DECODED_BYTES: usize = 256 * 1024 * 1024;

struct Decoded {
    source: Arc<gpui::Image>,
    bytes: usize,
    /// The frame that drew it last.
    frame: u64,
    /// Whether gpui was told that this view uses the image. Others, such as the image viewer, may use it as well.
    claimed: bool,
}

impl Decoded {
    fn claim(&mut self, cx: &mut App) {
        if !self.claimed {
            self.source.claim_asset(cx);
            self.claimed = true;
        }
    }

    fn release(mut self, cx: &mut App) {
        self.claim(cx);
        self.source.release_asset(cx);
    }
}

/// The images gpui may hold in decoded form for one view. A view calls [`Self::start_frame`], [`Self::draw`] for each image
/// and [`Self::end_frame`] whenever it is drawn, and [`Self::clear`] when it goes.
pub(crate) struct DecodedImages {
    limit: usize,
    frame: u64,
    images: Vec<Decoded>,
}

impl Default for DecodedImages {
    fn default() -> Self {
        Self::within(MAX_DECODED_BYTES)
    }
}

impl DecodedImages {
    pub(crate) fn within(limit: usize) -> Self {
        Self { limit, frame: 0, images: Vec::new() }
    }

    pub(crate) fn start_frame(&mut self) {
        self.frame += 1;
    }

    /// Whether `image` can be drawn in this frame: not if those already drawn in it leave no room.
    pub(crate) fn draw(&mut self, image: &Image) -> bool {
        let id = image.source.id();
        let drawn: usize = self.images.iter().filter(|other| other.frame == self.frame && other.source.id() != id).map(|other| other.bytes).sum();
        if drawn.saturating_add(image.decoded_bytes) > self.limit {
            return false;
        }
        match self.images.iter_mut().find(|known| known.source.id() == id) {
            Some(known) => known.frame = self.frame,
            None => self.images.push(Decoded { source: image.source.clone(), bytes: image.decoded_bytes, frame: self.frame, claimed: false }),
        }
        true
    }

    /// Has gpui forget the images not drawn for longest, until the rest fit the limit.
    pub(crate) fn end_frame(&mut self, cx: &mut App) {
        for image in &mut self.images {
            image.claim(cx);
        }
        let mut total: usize = self.images.iter().map(|image| image.bytes).sum();
        if total <= self.limit {
            return;
        }
        self.images.sort_by_key(|image| image.frame);
        let mut forgotten = 0;
        while total > self.limit && self.images[forgotten].frame != self.frame {
            total -= self.images[forgotten].bytes;
            forgotten += 1;
        }
        for image in self.images.drain(..forgotten) {
            image.release(cx);
        }
    }

    /// Has gpui forget the images `keep` returns `false` for.
    pub(crate) fn retain(&mut self, keep: impl Fn(&gpui::Image) -> bool, cx: &mut App) {
        for image in self.images.extract_if(.., |image| !keep(&image.source)) {
            image.release(cx);
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.images.is_empty()
    }

    pub(crate) fn clear(&mut self, cx: &mut App) {
        self.retain(|_| false, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::model::test_support::image;
    use gpui::TestAppContext;

    /// Draws a frame with `images` and returns which of them there was room for.
    fn frame(decoded: &mut DecodedImages, images: &[&Image], cx: &mut App) -> Vec<bool> {
        decoded.start_frame();
        let drawn = images.iter().map(|image| decoded.draw(image)).collect();
        decoded.end_frame(cx);
        drawn
    }

    fn kept(decoded: &DecodedImages) -> Vec<u64> {
        decoded.images.iter().map(|image| image.source.id()).collect()
    }

    #[gpui::test]
    fn the_images_not_drawn_for_longest_go_first(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let [a, b, c] = [1, 2, 3].map(|height| image(10, height));
            assert_eq!([a.decoded_bytes, b.decoded_bytes, c.decoded_bytes], [40, 80, 120]);
            let mut decoded = DecodedImages::within(200);
            assert_eq!(frame(&mut decoded, &[&a, &b], cx), [true, true]);
            assert_eq!(frame(&mut decoded, &[&a], cx), [true]);
            assert_eq!(frame(&mut decoded, &[&c], cx), [true]);
            assert_eq!(kept(&decoded), [a.source.id(), c.source.id()]);
        });
    }

    #[gpui::test]
    fn what_one_frame_draws_stays_within_the_limit(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let [a, b, c] = [1, 2, 3].map(|height| image(10, height));
            let mut decoded = DecodedImages::within(120);
            assert_eq!(frame(&mut decoded, &[&a, &b, &c, &a], cx), [true, true, false, true], "the same image counts once");
            assert_eq!(frame(&mut decoded, &[&c, &a], cx), [true, false]);
            assert_eq!(kept(&decoded), [c.source.id()]);
        });
    }
}
