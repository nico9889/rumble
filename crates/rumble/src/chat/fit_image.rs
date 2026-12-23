//! Prepares an image the user picked so that the server accepts it: turned upright, made small enough, and written
//! again, which also leaves behind what a camera hides in the file, such as the place where the photo was taken.
//!
//! The file is the user's own, so it may be much larger than an image from the network (`sanitize::check_image`).

use std::fmt;
use std::io::Cursor;

use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};

/// The largest file read from disk. Photos stay well below it.
pub(crate) const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// The largest side decoded, enough for the photos of today's phones.
const MAX_SOURCE_SIDE: u32 = 16_384;
/// JPEG qualities to try before making the image smaller. Below the last one the loss shows.
const JPEG_QUALITIES: [u8; 3] = [90, 80, 70];
/// How much of each side is kept when no quality fits, in percent.
const SHRINK_PERCENT: u32 = 80;
/// No image is made smaller than this: a server whose limit asks for less has no use for images.
const MIN_SIDE: u32 = 16;

/// What the result must respect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ImageLimit {
    /// The longer side, in pixels.
    pub side: u32,
    /// The size of the written file.
    pub bytes: usize,
}

/// Why an image cannot be used.
#[derive(Debug)]
pub(crate) enum FitImageError {
    Unreadable(image::ImageError),
    Unwritable(image::ImageError),
    /// Not even a tiny version fits the server's limit.
    LimitTooSmall { bytes: usize },
}

impl fmt::Display for FitImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable(e) => write!(f, "the file is not an image rumble can read: {e}"),
            Self::Unwritable(e) => write!(f, "unable to write the image: {e}"),
            Self::LimitTooSmall { bytes } => write!(f, "the server accepts only {bytes} bytes, too few for an image"),
        }
    }
}

impl std::error::Error for FitImageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Unreadable(e) | Self::Unwritable(e) => Some(e),
            Self::LimitTooSmall { .. } => None,
        }
    }
}

/// A square part of an image, in pixels of the image as it is seen, turned upright.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Part {
    pub x: u32,
    pub y: u32,
    pub side: u32,
}

/// An image to choose a [`Part`] of.
pub(crate) struct Preview {
    /// A PNG, smaller than the image if that is large.
    pub png: Vec<u8>,
    /// The size of the image itself, turned upright.
    pub width: u32,
    pub height: u32,
}

/// Reads `file` for showing it at up to `side` pixels.
///
/// Takes long for a large photo: call it off the interface thread.
pub(crate) fn preview(file: &[u8], side: u32) -> Result<Preview, FitImageError> {
    let image = decode_upright(file).map_err(FitImageError::Unreadable)?;
    let (width, height) = (image.width(), image.height());
    let shown = if width.max(height) > side { image.resize(side, side, FilterType::Triangle) } else { image };
    let png = write_png(&without_unused_alpha(shown)).map_err(FitImageError::Unwritable)?;
    Ok(Preview { png, width, height })
}

/// Rewrites `file`, or the `part` of it, as a PNG or JPEG within `limit`. Of an animation only the first frame remains.
///
/// Takes long for a large photo: call it off the interface thread.
pub(crate) fn fit_image(file: &[u8], part: Option<Part>, limit: ImageLimit) -> Result<Vec<u8>, FitImageError> {
    let mut image = decode_upright(file).map_err(FitImageError::Unreadable)?;
    if let Some(Part { x, y, side }) = part {
        // Before anything is made smaller, so that the part keeps what detail it has.
        image = image.crop_imm(x, y, side, side);
    }
    // `resize` would also enlarge a small image.
    if image.width().max(image.height()) > limit.side {
        image = image.resize(limit.side, limit.side, FilterType::Triangle);
    }
    let image = without_unused_alpha(image);
    let opaque = !image.color().has_alpha();
    let fits = |written: &[u8]| written.len() <= limit.bytes;

    let mut candidate = image.clone();
    loop {
        // PNG keeps drawings sharp and transparency intact; a photo is rarely small enough for it.
        let png = write_png(&candidate).map_err(FitImageError::Unwritable)?;
        if fits(&png) {
            return Ok(png);
        }
        if opaque {
            for quality in JPEG_QUALITIES {
                let jpeg = write_jpeg(&candidate, quality).map_err(FitImageError::Unwritable)?;
                if fits(&jpeg) {
                    return Ok(jpeg);
                }
            }
        }
        let side = candidate.width().max(candidate.height()) * SHRINK_PERCENT / 100;
        if side < MIN_SIDE {
            return Err(FitImageError::LimitTooSmall { bytes: limit.bytes });
        }
        // Always from the full image, so that quality is lost once and not at every step.
        candidate = image.resize(side, side, FilterType::Triangle);
    }
}

fn decode_upright(file: &[u8]) -> image::ImageResult<DynamicImage> {
    let mut reader = ImageReader::new(Cursor::new(file)).with_guessed_format()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SOURCE_SIDE);
    limits.max_image_height = Some(MAX_SOURCE_SIDE);
    reader.limits(limits);
    let mut decoder = reader.into_decoder()?;
    let orientation = decoder.orientation()?;
    let mut image = DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    Ok(image)
}

/// Eight bits per channel, with transparency only if some pixel uses it, so that a photo saved as PNG can become a JPEG.
fn without_unused_alpha(image: DynamicImage) -> DynamicImage {
    if !image.color().has_alpha() {
        return image.into_rgb8().into();
    }
    let rgba = image.into_rgba8();
    if rgba.pixels().all(|pixel| pixel.0[3] == u8::MAX) {
        DynamicImage::from(rgba).into_rgb8().into()
    } else {
        rgba.into()
    }
}

fn write_png(image: &DynamicImage) -> image::ImageResult<Vec<u8>> {
    let mut bytes = Cursor::new(Vec::new());
    image.write_to(&mut bytes, ImageFormat::Png)?;
    Ok(bytes.into_inner())
}

fn write_jpeg(image: &DynamicImage, quality: u8) -> image::ImageResult<Vec<u8>> {
    let mut bytes = Vec::new();
    image.write_with_encoder(JpegEncoder::new_with_quality(&mut bytes, quality))?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage, Rgba, RgbaImage};

    const LIMIT: ImageLimit = ImageLimit { side: 1024, bytes: 128 * 1024 };

    /// Every pixel differs from its neighbours, so it compresses as badly as a detailed photo.
    fn noise(width: u32, height: u32) -> RgbImage {
        let mut state = 1u32;
        RgbImage::from_fn(width, height, |_, _| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            Rgb([(state >> 24) as u8, (state >> 16) as u8, (state >> 8) as u8])
        })
    }

    fn jpeg(image: RgbImage) -> Vec<u8> {
        write_jpeg(&image.into(), 90).unwrap()
    }

    /// `jpeg` with an Exif block that says the camera was turned (orientation 6) and names a place.
    fn with_exif(jpeg: &[u8]) -> Vec<u8> {
        let mut exif = b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0".to_vec();
        exif.extend_from_slice(b"SECRET PLACE");
        let mut file = jpeg[..2].to_vec();
        file.extend_from_slice(&[0xff, 0xe1]);
        file.extend_from_slice(&(exif.len() as u16 + 2).to_be_bytes());
        file.extend_from_slice(&exif);
        file.extend_from_slice(&jpeg[2..]);
        file
    }

    fn read(bytes: &[u8]) -> (ImageFormat, DynamicImage) {
        (image::guess_format(bytes).unwrap(), image::load_from_memory(bytes).unwrap())
    }

    #[test]
    fn a_small_drawing_keeps_its_size_and_pixels() {
        let drawing = RgbaImage::from_fn(40, 20, |x, _| if x < 20 { Rgba([200, 0, 0, 255]) } else { Rgba([0, 0, 0, 0]) });
        let file = write_png(&drawing.clone().into()).unwrap();
        let (format, image) = read(&fit_image(&file, None, LIMIT).unwrap());
        assert_eq!(format, ImageFormat::Png);
        assert_eq!(image.into_rgba8(), drawing);
    }

    #[test]
    fn a_large_photo_is_made_to_fit_both_limits() {
        let result = fit_image(&jpeg(noise(2000, 1000)), None, LIMIT).unwrap();
        assert!(result.len() <= 128 * 1024, "{} bytes", result.len());
        let (format, image) = read(&result);
        assert_eq!(format, ImageFormat::Jpeg);
        assert!(image.width() <= 1024, "{} pixels", image.width());
        assert!(image.width().abs_diff(image.height() * 2) <= 2, "proportions kept: {}x{}", image.width(), image.height());
    }

    #[test]
    fn a_large_transparent_image_stays_transparent() {
        let mut picture = DynamicImage::from(noise(600, 600)).into_rgba8();
        picture.pixels_mut().take(1000).for_each(|pixel| pixel.0[3] = 0);
        let result = fit_image(&write_png(&picture.into()).unwrap(), None, LIMIT).unwrap();
        assert!(result.len() <= 128 * 1024);
        assert!(read(&result).1.color().has_alpha());
    }

    #[test]
    fn a_turned_photo_is_upright_and_carries_nothing_else() {
        let mut picture = RgbImage::from_pixel(60, 30, Rgb([255, 255, 255]));
        for (x, y) in (0..15).flat_map(|x| (0..30).map(move |y| (x, y))) {
            picture.put_pixel(x, y, Rgb([0, 0, 0]));
        }
        let result = fit_image(&with_exif(&jpeg(picture)), None, LIMIT).unwrap();
        let image = read(&result).1.into_rgb8();
        assert_eq!(image.dimensions(), (30, 60));
        assert!(image.get_pixel(15, 3).0[0] < 60, "the left edge is now on top");
        assert!(image.get_pixel(15, 50).0[0] > 200);
        assert!(!result.windows(6).any(|part| part == b"SECRET"));
    }

    #[test]
    fn a_limit_of_exactly_the_result_is_enough() {
        let file = write_png(&noise(50, 50).into()).unwrap();
        let exact = fit_image(&file, None, ImageLimit { side: 1024, bytes: usize::MAX }).unwrap();
        let again = fit_image(&file, None, ImageLimit { side: 1024, bytes: exact.len() }).unwrap();
        assert_eq!(exact, again);
        let less = fit_image(&file, None, ImageLimit { side: 1024, bytes: exact.len() - 1 }).unwrap();
        assert!(less.len() < exact.len());
    }

    #[test]
    fn what_cannot_work_is_refused() {
        assert!(matches!(fit_image(b"not an image", None, LIMIT), Err(FitImageError::Unreadable(_))));
        assert!(matches!(fit_image(&[], None, LIMIT), Err(FitImageError::Unreadable(_))));
        let file = jpeg(noise(100, 100));
        assert!(matches!(fit_image(&file[..file.len() / 4], None, LIMIT), Err(FitImageError::Unreadable(_)) | Ok(_)), "no panic");
        let tiny = ImageLimit { side: 1024, bytes: 10 };
        assert!(matches!(fit_image(&file, None, tiny), Err(FitImageError::LimitTooSmall { bytes: 10 })));
    }

    #[test]
    fn a_part_is_cut_out_of_the_upright_image() {
        // Red at the left, green at the right.
        let image = RgbImage::from_fn(300, 100, |x, _| if x < 200 { Rgb([200, 0, 0]) } else { Rgb([0, 200, 0]) });
        let file = write_png(&image.into()).unwrap();
        let limit = ImageLimit { side: 1024, bytes: 100_000 };
        let cut = image::load_from_memory(&fit_image(&file, Some(Part { x: 200, y: 0, side: 100 }), limit).unwrap()).unwrap().into_rgb8();
        assert_eq!(cut.dimensions(), (100, 100));
        assert!(cut.pixels().all(|pixel| pixel.0 == [0, 200, 0]));

        let small = ImageLimit { side: 50, ..limit };
        let cut = image::load_from_memory(&fit_image(&file, Some(Part { x: 0, y: 0, side: 100 }), small).unwrap()).unwrap();
        assert_eq!((cut.width(), cut.height()), (50, 50));
    }

    #[test]
    fn a_preview_tells_the_size_of_the_image_itself() {
        let file = write_png(&RgbImage::new(300, 100).into()).unwrap();
        let Preview { png, width, height } = preview(&file, 60).unwrap();
        assert_eq!((width, height), (300, 100));
        let shown = image::load_from_memory(&png).unwrap();
        assert_eq!((shown.width(), shown.height()), (60, 20));
        assert!(preview(b"no image", 60).is_err());
    }
}
