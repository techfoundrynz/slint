// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-4.0

//! Limits which glyphs are embedded for each font family, to save flash.

use std::collections::HashMap;

/// The glyphs to embed for each font family, from the `SLINT_FONT_PLAN` environment variable:
/// `Family=size[:characters][/size[:characters]...]`, separated by `;`.
/// For example `Inter=19/21/93:0123456789.;Icons=@own/27`.
///
/// Families that aren't part of the plan are embedded in full at every size.
#[derive(Default)]
pub struct FontPlan(HashMap<String, FamilyPlan>);

#[derive(Clone, Default)]
pub struct FamilyPlan {
    /// Embed only glyphs from the font itself and none from fallback fonts, set with `@own`.
    pub own_glyphs: bool,
    /// Sorted by pixel size.
    pub sizes: Vec<PlannedSize>,
}

#[derive(Clone)]
pub struct PlannedSize {
    pub pixel_size: i16,
    /// The characters to embed, or `None` for all of them.
    /// The others are laid out, but not drawn.
    pub characters: Option<String>,
}

impl PlannedSize {
    pub fn embeds(&self, character: Option<char>) -> bool {
        self.characters
            .as_ref()
            .is_none_or(|characters| character.is_some_and(|c| characters.contains(c)))
    }
}

impl FontPlan {
    pub fn from_env(scale_factor: f32) -> Result<Self, String> {
        match std::env::var("SLINT_FONT_PLAN") {
            Ok(plan) => Self::parse(&plan, scale_factor),
            Err(_) => Ok(Self::default()),
        }
    }

    fn parse(plan: &str, scale_factor: f32) -> Result<Self, String> {
        let mut families = HashMap::new();
        for entry in plan.split(';').filter(|entry| !entry.trim().is_empty()) {
            let (family, tokens) = entry.split_once('=').ok_or_else(|| {
                format!(
                    "Invalid entry '{entry}' in `SLINT_FONT_PLAN`. \
                     Use 'family=size[:characters][/size[:characters]...]'"
                )
            })?;
            let mut plan = FamilyPlan::default();
            for token in tokens.split('/').filter(|token| !token.is_empty()) {
                if token.trim() == "@own" {
                    plan.own_glyphs = true;
                    continue;
                }
                let (size, characters) = match token.split_once(':') {
                    Some((size, characters)) => (size, Some(characters.to_string())),
                    None => (token, None),
                };
                let size = size
                    .trim()
                    .parse::<f32>()
                    .map_err(|_| format!("Invalid font size '{size}' in `SLINT_FONT_PLAN`"))?;
                plan.sizes
                    .push(PlannedSize { pixel_size: (size * scale_factor) as i16, characters });
            }
            if plan.sizes.is_empty() {
                return Err(format!("No font size for '{family}' in `SLINT_FONT_PLAN`"));
            }
            plan.sizes.sort_by_key(|size| size.pixel_size);
            families.insert(family.trim().to_lowercase(), plan);
        }
        Ok(Self(families))
    }

    /// The plan for `family`, which embeds all glyphs at `default_sizes` if it isn't listed.
    pub fn family(&self, family: &str, default_sizes: &[i16]) -> FamilyPlan {
        self.0.get(&family.to_lowercase()).cloned().unwrap_or_else(|| FamilyPlan {
            own_glyphs: false,
            sizes: default_sizes
                .iter()
                .map(|&pixel_size| PlannedSize { pixel_size, characters: None })
                .collect(),
        })
    }
}

#[test]
fn parse_font_plan() {
    let plan = FontPlan::parse("My Font=46.5:01:/9;Icons = @own/27;", 2.).unwrap();

    let font = plan.family("my font", &[1]);
    assert!(!font.own_glyphs);
    assert_eq!(font.sizes.iter().map(|size| size.pixel_size).collect::<Vec<_>>(), [18, 93]);
    assert!(font.sizes[0].embeds(Some('a')) && font.sizes[0].embeds(None));
    assert!(font.sizes[1].embeds(Some(':')) && font.sizes[1].embeds(Some('0')));
    assert!(!font.sizes[1].embeds(Some('a')) && !font.sizes[1].embeds(None));

    let icons = plan.family("Icons", &[1]);
    assert!(icons.own_glyphs);
    assert_eq!(icons.sizes[0].pixel_size, 54);

    let other = plan.family("Other", &[3, 5]);
    assert!(!other.own_glyphs);
    assert_eq!(other.sizes.iter().map(|size| size.pixel_size).collect::<Vec<_>>(), [3, 5]);

    for invalid in ["Font", "Font=", "Font=@own", "Font=big", "Font=12;Icons"] {
        assert!(FontPlan::parse(invalid, 1.).is_err(), "{invalid}");
    }
}
