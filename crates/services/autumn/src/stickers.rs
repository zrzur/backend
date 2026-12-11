//! Server stickers (tag `stickers`, proposal 0029): PNG, APNG, GIF or WebP,
//! still or animated, at most 320 px a side. They go through the checks of
//! community designs: the header is read before anything is decoded, hidden
//! data is stripped without re-encoding (animation stays), and an animated
//! sticker passes the flash check.
use revolt_database::{
    inspect_community_image, CommunityImageError, CommunityImageInfo, CommunityImageLimits,
    STICKER_DEFAULT_BYTES, STICKER_MAX_DURATION_MS, STICKER_MAX_FRAMES, STICKER_MAX_SIDE,
};

use crate::effects::{check_design, strip_hidden_data};

/// Why a sticker file was refused
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StickerRefusal {
    /// Over the size limit
    TooLarge,
    /// Not PNG / APNG / GIF / WebP by its bytes
    NotAPicture,
    /// Wider or taller than 320 px
    TooBig,
    TooManyFrames,
    TooLong,
    /// Cut short or malformed
    Unreadable,
    /// Over the flash limit
    Flashing,
}

impl StickerRefusal {
    /// Code sent to the client with the refused field (`file`)
    pub fn code(self) -> &'static str {
        match self {
            StickerRefusal::TooLarge => "too_large",
            StickerRefusal::NotAPicture => "not_a_picture",
            StickerRefusal::TooBig => "too_many_pixels",
            StickerRefusal::TooManyFrames => "too_many_frames",
            StickerRefusal::TooLong => "too_long",
            StickerRefusal::Unreadable => "unreadable",
            StickerRefusal::Flashing => "flashing",
        }
    }
}

/// MIME types a sticker may have
pub fn is_sticker_type(mime_type: &str) -> bool {
    matches!(
        mime_type,
        "image/png" | "image/apng" | "image/gif" | "image/webp"
    )
}

/// Size limit of a sticker when the limits table names none
pub fn sticker_size_limit(configured: Option<usize>) -> usize {
    configured.unwrap_or(STICKER_DEFAULT_BYTES)
}

fn limits(max_bytes: usize) -> CommunityImageLimits {
    CommunityImageLimits {
        max_bytes,
        max_dimension: STICKER_MAX_SIDE as u32,
        max_frames: STICKER_MAX_FRAMES,
        max_duration_ms: STICKER_MAX_DURATION_MS,
    }
}

/// Check a sticker's bytes and return them without hidden data, with what
/// was found in them. Nothing here re-encodes the picture.
pub fn prepare_sticker(
    bytes: &[u8],
    max_bytes: usize,
) -> Result<(Vec<u8>, CommunityImageInfo), StickerRefusal> {
    let info = inspect_community_image(bytes, &limits(max_bytes)).map_err(|error| match error {
        CommunityImageError::TooLarge => StickerRefusal::TooLarge,
        CommunityImageError::BadSignature => StickerRefusal::NotAPicture,
        CommunityImageError::TooManyPixels => StickerRefusal::TooBig,
        CommunityImageError::TooManyFrames => StickerRefusal::TooManyFrames,
        CommunityImageError::TooLong => StickerRefusal::TooLong,
        _ => StickerRefusal::Unreadable,
    })?;
    let clean = strip_hidden_data(bytes).ok_or(StickerRefusal::Unreadable)?;
    // stripping keeps every frame; the flash check reads the clean bytes
    check_design(&clean, &info).map_err(|refusal| match refusal.code() {
        "flashing" => StickerRefusal::Flashing,
        _ => StickerRefusal::Unreadable,
    })?;
    Ok((clean, info))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use image::{
        codecs::gif::{GifEncoder, Repeat},
        Delay, Frame, ImageFormat, Rgba, RgbaImage,
    };

    use super::*;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let image = RgbaImage::from_pixel(width, height, Rgba([200, 80, 40, 255]));
        let mut out = Cursor::new(Vec::new());
        image.write_to(&mut out, ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn gif(frames: &[[u8; 4]], delay_ms: u32) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut encoder = GifEncoder::new(&mut out);
            encoder.set_repeat(Repeat::Infinite).unwrap();
            for colour in frames {
                let image = RgbaImage::from_pixel(64, 64, Rgba(*colour));
                encoder
                    .encode_frame(Frame::from_parts(
                        image,
                        0,
                        0,
                        Delay::from_numer_denom_ms(delay_ms, 1),
                    ))
                    .unwrap();
            }
        }
        out
    }

    /// PNG chunk checksum
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for byte in bytes {
            crc ^= *byte as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    /// A PNG with a text chunk (where a camera or editor hides its notes)
    fn png_with_text(width: u32, height: u32) -> Vec<u8> {
        let plain = png(width, height);
        // the text chunk goes right after IHDR (8 + 25 bytes)
        let (head, tail) = plain.split_at(33);
        let data = b"Comment\0secret place";
        let mut chunk = (data.len() as u32).to_be_bytes().to_vec();
        chunk.extend_from_slice(b"tEXt");
        chunk.extend_from_slice(data);
        let crc = crc32(&[b"tEXt".as_slice(), data].concat());
        chunk.extend_from_slice(&crc.to_be_bytes());
        [head, &chunk, tail].concat()
    }

    #[test]
    fn a_still_sticker_passes_and_loses_its_hidden_data() {
        let bytes = png_with_text(320, 200);
        let (clean, info) = prepare_sticker(&bytes, 512_000).unwrap();
        assert_eq!((info.width, info.height, info.frames), (320, 200, 1));
        assert!(!clean.windows(12).any(|w| w == b"secret place"));
        assert!(image::load_from_memory(&clean).is_ok());
    }

    #[test]
    fn a_calm_animation_passes() {
        let bytes = gif(&[[200, 80, 40, 255], [190, 85, 45, 255]], 500);
        let (_, info) = prepare_sticker(&bytes, 512_000).unwrap();
        assert_eq!(info.frames, 2);
    }

    #[test]
    fn a_flashing_animation_is_refused() {
        // black and white, swapping 10 times a second over the whole picture
        let frames: Vec<[u8; 4]> = (0..20)
            .map(|n| {
                if n % 2 == 0 {
                    [0, 0, 0, 255]
                } else {
                    [255, 255, 255, 255]
                }
            })
            .collect();
        let bytes = gif(&frames, 100);
        assert_eq!(
            prepare_sticker(&bytes, 512_000).unwrap_err(),
            StickerRefusal::Flashing
        );
    }

    #[test]
    fn a_picture_over_320_px_is_refused() {
        assert_eq!(
            prepare_sticker(&png(321, 100), 512_000).unwrap_err(),
            StickerRefusal::TooBig
        );
        assert_eq!(
            prepare_sticker(&png(100, 400), 512_000).unwrap_err(),
            StickerRefusal::TooBig
        );
    }

    #[test]
    fn a_file_over_the_limit_is_refused() {
        let bytes = png(320, 320);
        assert_eq!(
            prepare_sticker(&bytes, bytes.len() - 1).unwrap_err(),
            StickerRefusal::TooLarge
        );
    }

    #[test]
    fn only_pictures_are_stickers() {
        for bytes in [
            b"<svg xmlns='http://www.w3.org/2000/svg'></svg>".to_vec(),
            b"<html><script>alert(1)</script></html>".to_vec(),
            vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 0, 0, 0, 0, 0, 0, 0],
        ] {
            assert_eq!(
                prepare_sticker(&bytes, 512_000).unwrap_err(),
                StickerRefusal::NotAPicture
            );
        }
        assert!(is_sticker_type("image/apng"));
        assert!(is_sticker_type("image/webp"));
        assert!(!is_sticker_type("image/jpeg"));
        assert!(!is_sticker_type("image/svg+xml"));
    }

    #[test]
    fn a_cut_file_is_refused() {
        let bytes = png(64, 64);
        assert!(prepare_sticker(&bytes[..bytes.len() / 2], 512_000).is_err());
    }

    #[test]
    fn an_old_limits_table_still_takes_stickers() {
        assert_eq!(sticker_size_limit(None), 512_000);
        assert_eq!(sticker_size_limit(Some(300_000)), 300_000);
    }

    #[test]
    fn the_shipped_config_limits_stickers_everywhere() {
        let toml = include_str!("../../../core/config/Revolt.toml");
        assert_eq!(toml.matches("stickers = 512_000").count(), 3);
        assert!(toml.contains("stickers = [320, 320]"));
    }
}
