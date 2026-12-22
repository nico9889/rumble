//! A user's avatar, checked once when it arrives and shared by everything that draws it.

use std::sync::Arc;

use crate::chat::sanitize::{check_image, CheckedImage};

/// An image the server sent for a user, known to have a supported format and a reasonable size.
#[derive(Clone, PartialEq, Eq)]
pub struct Avatar {
    image: Arc<gpui::Image>,
    width: u32,
    height: u32,
    decoded_size: usize,
}

/// Prints the size, not the bytes.
impl std::fmt::Debug for Avatar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Avatar").field("width", &self.width).field("height", &self.height).finish_non_exhaustive()
    }
}

impl Avatar {
    /// Reads the format and the dimensions from the image's own header; `None` if it is not an image rumble shows.
    /// The pixels are decoded later, by gpui, off the main thread.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let CheckedImage { mime, width, height, decoded_bytes } = check_image(bytes)?;
        Some(Self { image: Arc::new(gpui::Image::from_bytes(mime.into(), bytes.to_vec())), width, height, decoded_size: decoded_bytes })
    }

    pub fn image(&self) -> &Arc<gpui::Image> {
        &self.image
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// The memory the image takes once decoded, all its frames together, which is much more than its compressed bytes.
    pub fn decoded_size(&self) -> usize {
        self.decoded_size
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    /// A PNG of one colour, `width` by `height`.
    pub(crate) fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(width, height, image::Rgba([200, 30, 30, 255])).write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        bytes.into_inner()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::animation::test_support::gif;

    #[test]
    fn an_image_is_read_with_its_dimensions() {
        let avatar = Avatar::from_bytes(&test_support::png(20, 10)).unwrap();
        assert_eq!((avatar.width(), avatar.height(), avatar.decoded_size()), (20, 10, 800));
    }

    #[test]
    fn every_frame_of_an_animation_counts() {
        let avatar = Avatar::from_bytes(&gif(20, 10, 3)).unwrap();
        assert_eq!((avatar.width(), avatar.height(), avatar.decoded_size()), (20, 10, 2400));
    }

    #[test]
    fn what_is_not_a_reasonable_image_is_refused() {
        assert_eq!(Avatar::from_bytes(b"not an image"), None);
        assert_eq!(Avatar::from_bytes(&[]), None);
        assert_eq!(Avatar::from_bytes(&test_support::png(5000, 1)), None, "wider than any image rumble shows");
    }
}
