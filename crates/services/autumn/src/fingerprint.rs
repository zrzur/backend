//! Media safety (proposal 0026): a picture's perceptual fingerprint, made at
//! upload while the switch is on. Only a 64-bit number leaves this module;
//! the picture is not kept or sent anywhere.
use image::{imageops::FilterType, ImageReader};
use revolt_database::difference_hash;
use tempfile::NamedTempFile;

/// The difference hash of the first frame of a picture, or `None` when it
/// can't be read as one
pub fn fingerprint(file: &NamedTempFile) -> Option<u64> {
    let image = ImageReader::open(file.path())
        .ok()?
        .with_guessed_format()
        .ok()?
        .decode()
        .ok()?;
    fingerprint_of(&image)
}

/// The difference hash of a decoded picture
pub fn fingerprint_of(image: &image::DynamicImage) -> Option<u64> {
    let grey = image.resize_exact(9, 8, FilterType::Triangle).into_luma8();
    difference_hash(grey.as_raw())
}

#[cfg(test)]
mod tests {
    use super::fingerprint_of;
    use image::{DynamicImage, ImageBuffer, Rgb};

    /// A synthetic test picture: a diagonal gradient with a block
    fn picture(width: u32, height: u32, shift: u8) -> DynamicImage {
        DynamicImage::ImageRgb8(ImageBuffer::from_fn(width, height, |x, y| {
            let base = ((x * 255 / width) as u8).wrapping_add(shift);
            let block = if x > width / 3 && y < height / 2 { 90 } else { 0 };
            Rgb([base.saturating_add(block), (y * 255 / height) as u8, 40])
        }))
    }

    #[test]
    fn a_scaled_copy_keeps_its_fingerprint() {
        let big = fingerprint_of(&picture(640, 480, 0)).unwrap();
        let small = fingerprint_of(&picture(160, 120, 0)).unwrap();
        assert!(revolt_database::perceptual_distance(big, small) <= 6);
    }

    #[test]
    fn a_different_picture_does_not() {
        let one = fingerprint_of(&picture(320, 240, 0)).unwrap();
        let other = fingerprint_of(&picture(320, 240, 0).rotate90()).unwrap();
        assert!(revolt_database::perceptual_distance(one, other) > 6);
    }
}
