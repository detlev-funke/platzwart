//! The picture beside the pointer while files are dragged out under X11
//! (see `linux/drag.rs`): the icons of the first files, stacked, and for
//! more than one file their number in a badge – as the system draws it on
//! Windows and macOS. Plain pixels in and out, so it is tested everywhere.

use crate::Icon;

/// How far each icon behind lies from the one before it.
const STEP: u32 = 6;
/// The most icons stacked.
const MOST: usize = 3;
/// The badge: its height, the colour of it and of the digits.
const BADGE: u32 = 18;
const BADGE_RGB: [u8; 3] = [0x35, 0x84, 0xE4];
/// Digits of 3 × 5 dots, drawn twice as large; then `+`.
const GLYPHS: [[u8; 5]; 11] = [
    [0b111, 0b101, 0b101, 0b101, 0b111],
    [0b010, 0b110, 0b010, 0b010, 0b111],
    [0b111, 0b001, 0b111, 0b100, 0b111],
    [0b111, 0b001, 0b111, 0b001, 0b111],
    [0b101, 0b101, 0b111, 0b001, 0b001],
    [0b111, 0b100, 0b111, 0b001, 0b111],
    [0b111, 0b100, 0b111, 0b101, 0b111],
    [0b111, 0b001, 0b010, 0b010, 0b010],
    [0b111, 0b101, 0b111, 0b101, 0b111],
    [0b111, 0b101, 0b111, 0b001, 0b111],
    [0b000, 0b010, 0b111, 0b010, 0b000],
];
const DOT: u32 = 2;

/// A picture for a window of depth 32: premultiplied alpha, each pixel
/// the bytes B, G, R, A (a little-endian ARGB word), top row first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Picture {
    pub width: u16,
    pub height: u16,
    pub bgra: Vec<u8>,
}

impl Picture {
    /// For a screen no compositor draws, where a window shows its pixels
    /// as they are: what is mostly covered fully, in its own colour, the
    /// rest left out (cut away with [`Picture::opaque_runs`]).
    pub fn opaque(mut self) -> Self {
        for pixel in self.bgra.as_chunks_mut::<4>().0 {
            if pixel[3] >= 128 {
                let alpha = f32::from(pixel[3]);
                for channel in &mut pixel[..3] {
                    *channel = (f32::from(*channel) * 255.0 / alpha).round().min(255.0) as u8;
                }
                pixel[3] = 255;
            } else {
                pixel.fill(0);
            }
        }
        self
    }

    /// Each row's runs of pixels mostly covered, left to right, rows top
    /// down: `(x, y, width)` – the window's shape without a compositor.
    pub fn opaque_runs(&self) -> Vec<(u16, u16, u16)> {
        let mut runs = Vec::new();
        for (y, row) in self.bgra.chunks_exact(usize::from(self.width) * 4).enumerate() {
            let mut start = None;
            for x in 0..=usize::from(self.width) {
                let covered = x < usize::from(self.width) && row[x * 4 + 3] >= 128;
                match (covered, start) {
                    (true, None) => start = Some(x),
                    (false, Some(from)) => {
                        runs.push((from as u16, y as u16, (x - from) as u16));
                        start = None;
                    }
                    _ => {}
                }
            }
        }
        runs
    }
}

/// The picture of `count` files dragged, of which `icons` are the first
/// ones' icons (straight alpha); `None` without an icon.
pub(crate) fn picture(icons: &[Icon], count: usize) -> Option<Picture> {
    let icons: Vec<&Icon> = icons.iter().filter(|icon| icon.width > 0 && icon.rgba.len() == (icon.width * icon.height * 4) as usize).take(MOST).collect();
    let largest = |side: fn(&Icon) -> u32| icons.iter().map(|icon| side(icon)).max();
    let (iw, ih) = (largest(|icon| icon.width)?, largest(|icon| icon.height)?);
    let shift = STEP * (icons.len() as u32 - 1);
    let text: Vec<usize> = if count > 1 { label(count) } else { Vec::new() };
    let badge_width = if text.is_empty() { 0 } else { (text.len() as u32 * 4 - 1) * DOT + 8 }.max(if text.is_empty() { 0 } else { BADGE });
    let top = if text.is_empty() { 0 } else { BADGE / 2 };
    let (width, height) = (iw + shift + badge_width / 2, ih + shift + top);
    let mut canvas = Canvas { width, height, pixels: vec![[0.0; 4]; (width * height) as usize] };
    // From the one furthest behind to the first, in front.
    for (ix, icon) in icons.iter().enumerate().rev() {
        let at = STEP * ix as u32;
        canvas.icon(icon, at, top + at);
    }
    if !text.is_empty() {
        let left = iw + shift - badge_width / 2;
        canvas.badge(left, badge_width, &text);
    }
    Some(Picture { width: u16::try_from(width).ok()?, height: u16::try_from(height).ok()?, bgra: canvas.bgra() })
}

/// The glyphs of the number shown: up to 999, else `999+`.
fn label(count: usize) -> Vec<usize> {
    let mut glyphs: Vec<usize> = count.min(999).to_string().bytes().map(|digit| usize::from(digit - b'0')).collect();
    if count > 999 {
        glyphs.push(10);
    }
    glyphs
}

/// Premultiplied RGBA, 0 to 1.
struct Canvas {
    width: u32,
    height: u32,
    pixels: Vec<[f32; 4]>,
}

impl Canvas {
    /// `color` (premultiplied) over what is at `x`, `y`.
    fn over(&mut self, x: u32, y: u32, color: [f32; 4]) {
        if x >= self.width || y >= self.height {
            return;
        }
        let pixel = &mut self.pixels[(y * self.width + x) as usize];
        for channel in 0..4 {
            pixel[channel] = color[channel] + pixel[channel] * (1.0 - color[3]);
        }
    }

    fn icon(&mut self, icon: &Icon, left: u32, top: u32) {
        for (ix, rgba) in icon.rgba.as_chunks::<4>().0.iter().enumerate() {
            let (x, y) = (ix as u32 % icon.width, ix as u32 / icon.width);
            let alpha = f32::from(rgba[3]) / 255.0;
            let color = [f32::from(rgba[0]) / 255.0 * alpha, f32::from(rgba[1]) / 255.0 * alpha, f32::from(rgba[2]) / 255.0 * alpha, alpha];
            self.over(left + x, top + y, color);
        }
    }

    /// A pill `width` wide at the top, from `left`, with `text` in it.
    fn badge(&mut self, left: u32, width: u32, text: &[usize]) {
        let radius = BADGE as f32 / 2.0;
        let fill = BADGE_RGB.map(|c| f32::from(c) / 255.0);
        for y in 0..BADGE {
            for x in 0..width {
                // The distance from the line between the two ends' centres:
                // up to the radius it is inside (edges smoothed over a pixel).
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let cx = px.clamp(radius, width as f32 - radius);
                let distance = ((px - cx).powi(2) + (py - radius).powi(2)).sqrt();
                let coverage = (radius - distance + 0.5).clamp(0.0, 1.0);
                if coverage > 0.0 {
                    self.over(left + x, y, [fill[0] * coverage, fill[1] * coverage, fill[2] * coverage, coverage]);
                }
            }
        }
        let text_width = (text.len() as u32 * 4 - 1) * DOT;
        let (x0, y0) = (left + (width - text_width) / 2, (BADGE - 5 * DOT) / 2);
        for (ix, &glyph) in text.iter().enumerate() {
            for (row, bits) in GLYPHS[glyph].iter().enumerate() {
                for column in 0..3 {
                    if bits & (0b100 >> column) == 0 {
                        continue;
                    }
                    for dy in 0..DOT {
                        for dx in 0..DOT {
                            let x = x0 + (ix as u32 * 4 + column) * DOT + dx;
                            self.over(x, y0 + row as u32 * DOT + dy, [1.0; 4]);
                        }
                    }
                }
            }
        }
    }

    fn bgra(&self) -> Vec<u8> {
        let byte = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
        self.pixels.iter().flat_map(|[r, g, b, a]| [byte(*b), byte(*g), byte(*r), byte(*a)]).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A square of one colour, half transparent at its left half.
    fn square(side: u32, rgb: [u8; 3]) -> Icon {
        let rgba = (0..side * side).flat_map(|ix| [rgb[0], rgb[1], rgb[2], if ix % side < side / 2 { 128 } else { 255 }]).collect();
        Icon { width: side, height: side, rgba }
    }

    fn pixel(picture: &Picture, x: u32, y: u32) -> [u8; 4] {
        let at = ((y * u32::from(picture.width) + x) * 4) as usize;
        picture.bgra[at..at + 4].try_into().unwrap()
    }

    #[test]
    fn one_file_its_icon() {
        let picture = picture(&[square(4, [200, 100, 50])], 1).unwrap();
        assert_eq!((picture.width, picture.height), (4, 4));
        // Opaque: as it is, in B G R A; half transparent: premultiplied.
        assert_eq!(pixel(&picture, 3, 0), [50, 100, 200, 255]);
        assert_eq!(pixel(&picture, 0, 0), [25, 50, 100, 128]);
        assert_eq!(picture.bgra.len(), 4 * 4 * 4);
    }

    #[test]
    fn several_stacked_with_their_number() {
        let icons = [square(32, [255, 0, 0]), square(32, [0, 255, 0]), square(32, [0, 0, 255]), square(32, [9, 9, 9])];
        let picture = picture(&icons, 12).unwrap();
        // Three stacked (6 px apart), the badge's half beside and above.
        let (shift, badge_width) = (12, (2 * 4 - 1) * DOT + 8);
        assert_eq!((u32::from(picture.width), u32::from(picture.height)), (32 + shift + badge_width / 2, 32 + shift + BADGE / 2));
        // The first in front: red at the top left of the stack.
        assert_eq!(pixel(&picture, 20, 9 + 5), [0, 0, 255, 255]);
        assert_eq!(pixel(&picture, 20, 9 + 11), [0, 0, 255, 255], "in front of the second");
        // The last one shown (blue) peeks out at the bottom right.
        assert_eq!(pixel(&picture, 32 + 11, 9 + 32 + 11), [255, 0, 0, 255]);
        // The badge: its blue in the middle of its edge, white digits.
        let left = 32 + shift - badge_width / 2;
        assert_eq!(pixel(&picture, left + 1, BADGE / 2), [BADGE_RGB[2], BADGE_RGB[1], BADGE_RGB[0], 255]);
        let whites = (0..BADGE).flat_map(|y| (left..left + badge_width).map(move |x| (x, y))).filter(|&(x, y)| pixel(&picture, x, y) == [255; 4]).count();
        // "1" has 8 dots, "2" 11, each 2 × 2 pixels.
        assert_eq!(whites, (8 + 11) * 4);
    }

    /// Without a compositor: half covered or more shows fully, in its own
    /// colour (not darkened), less is cut away.
    #[test]
    fn without_a_compositor() {
        let mut icon = square(4, [200, 100, 50]);
        icon.rgba[3] = 0;
        icon.rgba[4 * 4 + 3] = 100;
        let picture = picture(&[icon], 1).unwrap().opaque();
        assert_eq!(pixel(&picture, 0, 0), [0, 0, 0, 0]);
        assert_eq!(pixel(&picture, 1, 0), [50, 100, 199, 255], "128 of 255 covered (rounded twice)");
        assert_eq!(pixel(&picture, 3, 0), [50, 100, 200, 255]);
        assert_eq!(pixel(&picture, 0, 1), [0, 0, 0, 0], "100 of 255 covered");
        assert_eq!(picture.opaque_runs(), [(1, 0, 3), (1, 1, 3), (0, 2, 4), (0, 3, 4)]);
        let one = Picture { width: 3, height: 1, bgra: vec![0, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 255] };
        assert_eq!(one.opaque_runs(), [(0, 0, 1), (2, 0, 1)]);
    }

    #[test]
    fn labels() {
        assert_eq!(label(7), [7]);
        assert_eq!(label(250), [2, 5, 0]);
        assert_eq!(label(4096), [9, 9, 9, 10]);
        assert_eq!(picture(&[], 3), None);
        assert_eq!(picture(&[Icon { width: 2, height: 2, rgba: vec![0; 3] }], 1), None, "a broken icon is left out");
    }
}
