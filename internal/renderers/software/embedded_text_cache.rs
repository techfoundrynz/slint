// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-4.0

//! Keeps the layout of texts drawn with a bitmap font from one frame to the next,
//! and merges their glyphs into fewer and larger alpha maps.
//! Enabled with the `embedded-caches` feature.

use super::{
    Fixed, PhysicalLength, PhysicalRect, TextLength, TextPoint, TextRect, TextSize, fonts,
};
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::ops::ControlFlow;
use fonts::{GlyphAlphaMap, GlyphRenderer, RenderableGlyph};
use i_slint_core::SharedString;
use i_slint_core::items::{TextHorizontalAlignment, TextOverflow, TextVerticalAlignment, TextWrap};
use i_slint_core::lengths::PhysicalPx;
use i_slint_core::shared_pointer::SharedPtr;
use i_slint_core::textlayout::{AbstractFont, TextParagraphLayout, TextShaper};

const MAX_BYTES: usize = 8 * 1024;
const MAX_MASK_BYTES: usize = 64 * 1024;
const MAX_MASK_ENTRY_BYTES: usize = 16 * 1024;
const MIN_MASK_ENTRY_BYTES: usize = 1024;
const MAX_ENTRIES: usize = 24;
const MAX_TEXT_BYTES: usize = 128;

/// Everything that the layout of a text depends on.
#[derive(PartialEq)]
struct TextKey {
    text: SharedString,
    font: fonts::StaticFontKey,
    letter_spacing: Option<TextLength>,
    line_height: Option<TextLength>,
    size: TextSize,
    horizontal_alignment: TextHorizontalAlignment,
    vertical_alignment: TextVerticalAlignment,
    wrap: TextWrap,
    overflow: TextOverflow,
    single_line: bool,
    max_lines: Option<usize>,
}

pub(crate) struct PreparedGlyph {
    pub glyph: RenderableGlyph,
    pub rect: euclid::Rect<f32, PhysicalPx>,
}

pub(crate) struct PreparedText {
    key: TextKey,
    pub glyphs: Vec<PreparedGlyph>,
    bytes: usize,
    mask_bytes: usize,
}

/// The least recently used entry comes first.
#[derive(Default)]
pub(crate) struct TextCache {
    entries: Vec<Rc<PreparedText>>,
    bytes: usize,
    mask_bytes: usize,
    #[cfg(feature = "testing")]
    pub(crate) disabled: bool,
    #[cfg(feature = "testing")]
    pub(crate) hits: usize,
}

impl TextCache {
    /// The number of entries and the bytes they account for.
    #[cfg(feature = "testing")]
    pub fn stats(&self) -> (usize, usize) {
        (self.entries.len(), self.bytes)
    }

    /// The number of entries with merged glyphs and the bytes of their alpha maps.
    #[cfg(feature = "testing")]
    pub fn mask_stats(&self) -> (usize, usize) {
        (self.entries.iter().filter(|entry| entry.mask_bytes > 0).count(), self.mask_bytes)
    }

    pub fn clear(&mut self) {
        *self = Self {
            #[cfg(feature = "testing")]
            disabled: self.disabled,
            ..Self::default()
        };
    }

    fn evict_oldest(&mut self) {
        let oldest = self.entries.remove(0);
        self.bytes -= oldest.bytes;
        self.mask_bytes -= oldest.mask_bytes;
    }

    /// Returns the glyphs of `paragraph`, or `None` when the text can't be cached.
    /// `text` is the string of the paragraph and `font` identifies its font.
    pub fn get_or_insert<Font>(
        &mut self,
        text: &SharedString,
        font: fonts::StaticFontKey,
        paragraph: &TextParagraphLayout<'_, Font>,
        context: &i_slint_core::SlintContext,
    ) -> Option<Rc<PreparedText>>
    where
        Font: AbstractFont + TextShaper<Length = TextLength> + GlyphRenderer,
    {
        if !cfg!(feature = "embedded-caches") || text.len() > MAX_TEXT_BYTES {
            return None;
        }
        #[cfg(feature = "testing")]
        if self.disabled {
            return None;
        }
        let key = TextKey {
            text: text.clone(),
            font,
            letter_spacing: paragraph.layout.letter_spacing,
            line_height: paragraph.layout.line_height,
            size: TextSize::from_lengths(paragraph.max_width, paragraph.max_height),
            horizontal_alignment: paragraph.horizontal_alignment,
            vertical_alignment: paragraph.vertical_alignment,
            wrap: paragraph.wrap,
            overflow: paragraph.overflow,
            single_line: paragraph.single_line,
            max_lines: paragraph.max_lines,
        };
        if let Some(index) = self.entries.iter().position(|entry| entry.key == key) {
            #[cfg(feature = "testing")]
            {
                self.hits += 1;
            }
            self.entries[index..].rotate_left(1);
            return self.entries.last().cloned();
        }

        // With one more for the ellipsis.
        let capacity = key.text.chars().count() + 1;
        let bytes =
            size_of::<PreparedText>() + capacity * size_of::<PreparedGlyph>() + key.text.len();
        if bytes > MAX_BYTES {
            return None;
        }
        while self.entries.len() >= MAX_ENTRIES || self.bytes + bytes > MAX_BYTES {
            self.evict_oldest();
        }
        self.entries.try_reserve(1).ok()?;

        let mut glyphs = lay_out(paragraph, capacity, context)?;
        let mut mask_bytes = 0;
        if paragraph.layout.font.scale_delta() == Fixed::from_integer(1)
            && mask_bounds(&glyphs).is_some()
        {
            while self.mask_bytes + MAX_MASK_ENTRY_BYTES > MAX_MASK_BYTES {
                self.evict_oldest();
            }
            if let Some(merged) = merge_glyphs(&glyphs) {
                (glyphs, mask_bytes) = merged;
            }
        }
        let entry = Rc::new(PreparedText { key, glyphs, bytes, mask_bytes });
        self.bytes += bytes;
        self.mask_bytes += mask_bytes;
        self.entries.push(entry.clone());
        Some(entry)
    }
}

fn lay_out<Font>(
    paragraph: &TextParagraphLayout<'_, Font>,
    capacity: usize,
    context: &i_slint_core::SlintContext,
) -> Option<Vec<PreparedGlyph>>
where
    Font: AbstractFont + TextShaper<Length = TextLength> + GlyphRenderer,
{
    let font = paragraph.layout.font;
    let mut prepared = Vec::new();
    prepared.try_reserve_exact(capacity).ok()?;
    let mut complete = true;
    paragraph.layout_lines(
        &mut |glyphs, line_x, line_y, _, _| {
            let baseline_y = line_y + paragraph.layout.half_leading() + font.ascent();
            for positioned in glyphs {
                let Some(glyph) = font.render_glyph(positioned.glyph_id, context) else {
                    continue;
                };
                if prepared.len() == capacity {
                    complete = false;
                    return ControlFlow::Break(());
                }
                let rect = glyph_rect(&glyph, line_x + positioned.x, baseline_y);
                prepared.push(PreparedGlyph { glyph, rect });
            }
            ControlFlow::Continue(())
        },
        None,
    );
    complete.then_some(prepared)
}

/// Where to draw a glyph whose origin is at `x` on the baseline.
pub(crate) fn glyph_rect(
    glyph: &RenderableGlyph,
    x: TextLength,
    baseline_y: TextLength,
) -> euclid::Rect<f32, PhysicalPx> {
    let glyph_x = TextLength::new((-glyph.x).truncate());
    let glyph_y = TextLength::new(glyph.y.truncate());
    TextRect::new(
        TextPoint::from_lengths(x - glyph_x, baseline_y - glyph_y - glyph.height.cast()),
        glyph.size().cast(),
    )
    .cast()
}

fn try_zeroed_bytes(len: usize) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len).ok()?;
    bytes.resize(len, 0);
    Some(bytes)
}

/// The bounds of `glyphs` if it's worth merging them into one alpha map.
fn mask_bounds(glyphs: &[PreparedGlyph]) -> Option<PhysicalRect> {
    if glyphs.len() < 3 {
        return None;
    }
    let mut bounds: Option<TextRect> = None;
    for PreparedGlyph { glyph, rect } in glyphs {
        if glyph.sdf
            || *rect != rect.round()
            || !matches!(glyph.alpha_map, GlyphAlphaMap::Static(_))
        {
            return None;
        }
        let rect = rect.cast();
        bounds = Some(bounds.map_or(rect, |bounds| bounds.union(&rect)));
    }
    let bounds: PhysicalRect = bounds?.try_cast()?;
    if bounds.is_empty() {
        return None;
    }
    let bytes = (bounds.width() as usize).checked_mul(bounds.height() as usize)?;
    (MIN_MASK_ENTRY_BYTES..=MAX_MASK_ENTRY_BYTES).contains(&bytes).then_some(bounds)
}

/// An alpha map with several glyphs whose pixels don't overlap.
struct Mask {
    bounds: PhysicalRect,
    pixels: Vec<u8>,
}

impl Mask {
    /// Merges as many of `glyphs` as possible, and returns how many.
    fn merge(glyphs: &[PreparedGlyph], bounds: PhysicalRect) -> Option<(Self, usize)> {
        let pixels = try_zeroed_bytes(bounds.width() as usize * bounds.height() as usize)?;
        let mut mask = Self { bounds, pixels };
        for (index, glyph) in glyphs.iter().enumerate() {
            if !mask.add(glyph) {
                return Some((mask, index));
            }
        }
        Some((mask, glyphs.len()))
    }

    /// Returns false, with the mask unchanged, when `glyph` overlaps what's already there.
    fn add(&mut self, PreparedGlyph { glyph, rect }: &PreparedGlyph) -> bool {
        let source = glyph.alpha_map.as_slice();
        let (width, stride) = (glyph.width.get() as usize, glyph.pixel_stride as usize);
        let mask_width = self.bounds.width() as usize;
        let x = (rect.origin.x as i32 - self.bounds.min_x() as i32) as usize;
        let y = (rect.origin.y as i32 - self.bounds.min_y() as i32) as usize;
        let rows = (0..glyph.height.get() as usize)
            .map(|row| (&source[row * stride..][..width], (y + row) * mask_width + x));
        for (source, target) in rows.clone() {
            if source.iter().zip(&self.pixels[target..]).any(|(s, t)| *s > 0 && *t > 0) {
                return false;
            }
        }
        for (source, target) in rows {
            for (source, target) in source.iter().zip(&mut self.pixels[target..]) {
                *target |= *source;
            }
        }
        true
    }

    fn into_glyph(self) -> PreparedGlyph {
        let size = self.bounds.size;
        PreparedGlyph {
            rect: self.bounds.cast(),
            glyph: RenderableGlyph {
                x: Fixed::default(),
                y: Fixed::default(),
                width: PhysicalLength::new(size.width),
                height: PhysicalLength::new(size.height),
                pixel_stride: size.width as u16,
                sdf: false,
                alpha_map: GlyphAlphaMap::Merged(SharedPtr::new(self.pixels)),
            },
        }
    }
}

/// Merges `glyphs` into alpha maps, in the order they are drawn.
/// Returns them with the bytes of the new alpha maps,
/// or `None` when there aren't any or they take too much memory.
fn merge_glyphs(glyphs: &[PreparedGlyph]) -> Option<(Vec<PreparedGlyph>, usize)> {
    let mut merged = Vec::new();
    merged.try_reserve_exact(glyphs.len()).ok()?;
    let mut bytes = 0;
    let mut rest = glyphs;
    while !rest.is_empty() {
        let Some(bounds) = mask_bounds(rest) else {
            merged.extend(rest.iter().map(PreparedGlyph::copy));
            break;
        };
        let (mask, count) = Mask::merge(rest, bounds)?;
        let (group, after) = rest.split_at(count);
        // The glyph that overlaps doesn't belong to the mask, so its bounds can be smaller.
        let mask = if after.is_empty() {
            Some(mask)
        } else {
            drop(mask);
            match mask_bounds(group) {
                Some(bounds) => Some(Mask::merge(group, bounds)?.0),
                None => None,
            }
        };
        if let Some(mask) = mask {
            bytes += mask.pixels.len();
            if bytes > MAX_MASK_ENTRY_BYTES {
                return None;
            }
            merged.push(mask.into_glyph());
        } else {
            merged.extend(group.iter().map(PreparedGlyph::copy));
        }
        rest = after;
    }
    (bytes > 0).then_some((merged, bytes))
}

impl PreparedGlyph {
    fn copy(&self) -> Self {
        Self { glyph: self.glyph.clone(), rect: self.rect }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn glyph(x: f32) -> PreparedGlyph {
        PreparedGlyph {
            rect: euclid::rect(x, 0., 20., 20.),
            glyph: RenderableGlyph {
                x: Fixed::default(),
                y: Fixed::default(),
                width: PhysicalLength::new(20),
                height: PhysicalLength::new(20),
                pixel_stride: 20,
                sdf: false,
                alpha_map: GlyphAlphaMap::Static(&[255; 400]),
            },
        }
    }

    #[test]
    fn mask_rejects_sdf_and_glyphs_rendered_at_run_time() {
        let mut sdf = glyph(0.);
        sdf.glyph.sdf = true;
        assert!(mask_bounds(&[sdf, glyph(20.), glyph(40.)]).is_none());
        let mut rendered = glyph(0.);
        rendered.glyph.alpha_map =
            GlyphAlphaMap::Rendered(core::iter::repeat_n(255, 400).collect());
        assert!(mask_bounds(&[rendered, glyph(20.), glyph(40.)]).is_none());
        assert!(mask_bounds(&[glyph(0.), glyph(20.), glyph(40.)]).is_some());
    }

    #[test]
    fn mask_rejects_fractional_geometry_and_excessive_bounds() {
        assert!(mask_bounds(&[glyph(0.5), glyph(20.), glyph(40.)]).is_none());
        assert!(mask_bounds(&[glyph(0.), glyph(20.), glyph(2000.)]).is_none());
        assert!(mask_bounds(&[glyph(0.), glyph(20.), glyph(40000.)]).is_none());
        assert!(mask_bounds(&[glyph(0.)]).is_none());
    }

    #[test]
    fn allocation_failure_is_reported() {
        assert!(try_zeroed_bytes(usize::MAX).is_none());
    }

    #[test]
    fn disjoint_glyphs_become_one() {
        let (merged, bytes) = merge_glyphs(&[glyph(0.), glyph(20.), glyph(40.)]).unwrap();
        assert_eq!((merged.len(), bytes), (1, 1200));
        assert_eq!(merged[0].rect, euclid::rect(0., 0., 60., 20.));
        assert_eq!(merged[0].glyph.alpha_map.as_slice(), [255; 1200]);
    }

    /// Glyphs that overlap blend on top of each other, so they stay separate and in order.
    #[test]
    fn overlapping_glyphs_start_a_new_mask() {
        let glyphs = [glyph(0.), glyph(20.), glyph(40.), glyph(50.), glyph(70.), glyph(90.)];
        let (merged, bytes) = merge_glyphs(&glyphs).unwrap();
        assert_eq!((merged.len(), bytes), (2, 2400));
        assert_eq!(merged[0].rect.origin.x, 0.);
        assert_eq!(merged[1].rect.origin.x, 50.);

        assert!(merge_glyphs(&[glyph(0.), glyph(10.), glyph(20.)]).is_none());
    }
}
