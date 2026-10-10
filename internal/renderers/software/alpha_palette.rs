// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-4.0

//! Keeps the result of blending a color at every coverage onto a uniform background,
//! as for text on a plain surface. Enabled with the `embedded-caches` feature.

use super::target_pixel::{Rgb565BigEndianPixel, blend_mask_per_pixel};
use alloc::vec::Vec;
use core::cell::RefCell;
use i_slint_core::Color;

const MAX_PALETTES: usize = 8;
/// Shorter spans don't make up for checking the background.
const MIN_PIXELS: usize = 32;

#[derive(Clone, Copy, PartialEq)]
struct Key {
    background: Rgb565BigEndianPixel,
    color: Color,
    alpha: u8,
}

/// The blended pixel for each coverage.
type Palette = [Rgb565BigEndianPixel; 256];

#[derive(Default)]
struct Cache {
    keys: [Option<Key>; MAX_PALETTES],
    /// The palette for each of `keys`.
    /// It's empty before the first use.
    palettes: Vec<Rgb565BigEndianPixel>,
    /// The palette to replace next.
    next: usize,
    /// What was blended without a palette. The second time creates one.
    recent: [Option<Key>; MAX_PALETTES],
    recent_next: usize,
}

i_slint_core::thread_local! {
    static CACHE: RefCell<Cache> = RefCell::default()
}

impl Cache {
    fn get_or_create(&mut self, key: Key) -> Option<&Palette> {
        if let Some(index) = self.keys.iter().position(|k| *k == Some(key)) {
            return self.palettes.as_chunks().0.get(index);
        }
        if !self.recent.contains(&Some(key)) {
            self.recent[self.recent_next] = Some(key);
            self.recent_next = (self.recent_next + 1) % self.recent.len();
            return None;
        }
        const PIXELS: usize = MAX_PALETTES * size_of::<Palette>() / 2;
        if self.palettes.is_empty() {
            self.palettes.try_reserve_exact(PIXELS).ok()?;
            self.palettes.resize(PIXELS, key.background);
        }
        let index = self.next;
        self.next = (index + 1) % MAX_PALETTES;
        self.keys[index] = Some(key);
        let palette: &mut Palette = self.palettes.as_chunks_mut().0.get_mut(index)?;
        let mut coverage = 0;
        palette.fill_with(|| {
            let mut pixel = [key.background];
            blend_mask_per_pixel(&mut pixel, &[coverage], key.color, key.alpha);
            coverage = coverage.wrapping_add(1);
            pixel[0]
        });
        Some(palette)
    }
}

/// Same as [`blend_mask_per_pixel`].
pub(crate) fn blend_mask(slice: &mut [Rgb565BigEndianPixel], mask: &[u8], color: Color, alpha: u8) {
    if alpha == 0 {
        return;
    }
    let blended = match slice.first() {
        Some(&background)
            if slice.len() >= MIN_PIXELS && slice.iter().all(|pixel| *pixel == background) =>
        {
            CACHE.with(|cache| {
                let mut cache = cache.borrow_mut();
                let palette = cache.get_or_create(Key { background, color, alpha });
                if let Some(palette) = palette {
                    for (pixel, coverage) in slice.iter_mut().zip(mask) {
                        if *coverage != 0 {
                            *pixel = palette[*coverage as usize];
                        }
                    }
                }
                palette.is_some()
            })
        }
        _ => false,
    };
    if !blended {
        blend_mask_per_pixel(slice, mask, color, alpha);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn palette_count() -> usize {
        CACHE.with(|cache| cache.borrow().keys.iter().flatten().count())
    }

    #[test]
    fn matches_blending_per_pixel() {
        let mask: Vec<u8> = (0..=255).collect();
        for background in [0u16, 0xdead, 0xffff, 0x1234].map(Rgb565BigEndianPixel) {
            for (r, g, b) in [(255, 255, 255), (154, 154, 154), (33, 150, 243)] {
                let color = Color::from_rgb_u8(r, g, b);
                for alpha in [0, 1, 17, 128, 254, 255] {
                    let mut uniform = [background; 256];
                    let mut mixed = uniform;
                    mixed[33] = Rgb565BigEndianPixel(0xbeef);
                    for buffer in [&mut uniform, &mut mixed] {
                        let mut expected = *buffer;
                        blend_mask_per_pixel(&mut expected, &mask, color, alpha);
                        for _ in 0..3 {
                            let mut actual = *buffer;
                            blend_mask(&mut actual, &mask, color, alpha);
                            assert_eq!(actual, expected, "{background:?} {color:?} {alpha}");
                        }
                    }
                }
            }
        }
    }

    /// A palette costs more than it saves for short spans and for colors used only once.
    #[test]
    fn palettes_need_reuse() {
        CACHE.with(|cache| *cache.borrow_mut() = Cache::default());
        let draw = |len, red| {
            let mut pixels = [Rgb565BigEndianPixel(0x1234); 64];
            blend_mask(&mut pixels[..len], &[127; 64][..len], Color::from_rgb_u8(red, 2, 3), 255);
        };
        for red in 0..100 {
            draw(MIN_PIXELS - 1, 1);
            draw(64, red);
        }
        assert_eq!(palette_count(), 0);
        draw(64, 200);
        assert_eq!(palette_count(), 0);
        draw(64, 200);
        assert_eq!(palette_count(), 1);
    }
}
