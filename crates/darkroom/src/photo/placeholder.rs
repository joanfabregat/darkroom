//! Thumbhash placeholders (<https://evanw.github.io/thumbhash/>).

use base64::Engine as _;

/// Largest side the thumbhash algorithm accepts.
pub const THUMBHASH_MAX_SIDE: u32 = 100;

/// Thumbhash of a `width`×`height` RGBA image (8 bits per channel, not premultiplied),
/// encoded with standard, padded base64. Both sides must be 1 to 100 pixels.
pub fn thumbhash_from_rgba(width: u32, height: u32, rgba: &[u8]) -> Result<String, String> {
    if !(1..=THUMBHASH_MAX_SIDE).contains(&width) || !(1..=THUMBHASH_MAX_SIDE).contains(&height) {
        return Err(format!(
            "thumbhash input must be at most {THUMBHASH_MAX_SIDE}x{THUMBHASH_MAX_SIDE}, got {width}x{height}"
        ));
    }
    let expected = width as usize * height as usize * 4;
    if rgba.len() != expected {
        return Err(format!(
            "thumbhash input has {} bytes, expected {expected}",
            rgba.len()
        ));
    }
    let hash = ::thumbhash::rgba_to_thumb_hash(width as usize, height as usize, rgba);
    Ok(base64::engine::general_purpose::STANDARD.encode(hash))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gradient(w: u32, h: u32) -> Vec<u8> {
        let mut v = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                v.extend_from_slice(&[
                    (x * 255 / (w - 1)) as u8,
                    (y * 255 / (h - 1)) as u8,
                    128,
                    255,
                ]);
            }
        }
        v
    }

    fn decode(b64: &str) -> Vec<u8> {
        base64::engine::general_purpose::STANDARD
            .decode(b64)
            .unwrap()
    }

    #[test]
    fn deterministic_and_padded_base64() {
        let rgba = gradient(32, 24);
        let a = thumbhash_from_rgba(32, 24, &rgba).unwrap();
        let b = thumbhash_from_rgba(32, 24, &rgba).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.len() % 4, 0, "padded base64: {a}");
        let bytes = decode(&a);
        assert!((5..=40).contains(&bytes.len()), "{} bytes", bytes.len());
        assert_eq!(a, GRADIENT_32X24);
    }

    // Pinned so a change in the crate or in our encoding is noticed.
    const GRADIENT_32X24: &str = "3/cJPZqAh4eAiIh4iHiIiICACPh4";

    #[test]
    fn solid_colour_round_trips_to_its_average() {
        let rgba: Vec<u8> = [200u8, 40, 40, 255].repeat(16 * 16);
        let hash = decode(&thumbhash_from_rgba(16, 16, &rgba).unwrap());
        let (r, g, b, a) = ::thumbhash::thumb_hash_to_average_rgba(&hash).unwrap();
        assert!((r - 200.0 / 255.0).abs() < 0.03, "r={r}");
        assert!((g - 40.0 / 255.0).abs() < 0.03, "g={g}");
        assert!((b - 40.0 / 255.0).abs() < 0.03, "b={b}");
        assert!((a - 1.0).abs() < 0.01, "a={a}");
    }

    #[test]
    fn rejects_bad_sizes() {
        assert!(thumbhash_from_rgba(0, 10, &[]).is_err());
        assert!(thumbhash_from_rgba(101, 1, &vec![0; 404]).is_err());
        assert!(thumbhash_from_rgba(2, 2, &[0; 15]).is_err());
    }
}
