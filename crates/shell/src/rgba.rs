//! Pixels drawn with premultiplied alpha (as CoreGraphics draws them) made
//! straight, as [`crate::Icon`] holds them.

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

/// RGBA pixels with premultiplied alpha to straight alpha, in place.
pub(crate) fn unpremultiply(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let alpha = u16::from(pixel[3]);
        // Opaque: as it is; clear: nothing to bring back.
        if alpha == 0 || alpha == 255 {
            continue;
        }
        for channel in &mut pixel[..3] {
            *channel = ((u16::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::unpremultiply;

    /// Half transparent red, drawn as half red, is red again; opaque and
    /// clear pixels stay as they are; a channel above its alpha (rounding)
    /// stays within a byte.
    #[test]
    fn straight_again() {
        let mut pixels = [128, 0, 0, 128, 10, 20, 30, 255, 0, 0, 0, 0, 200, 0, 0, 100];
        unpremultiply(&mut pixels);
        assert_eq!(pixels, [255, 0, 0, 128, 10, 20, 30, 255, 0, 0, 0, 0, 255, 0, 0, 100]);
    }
}
