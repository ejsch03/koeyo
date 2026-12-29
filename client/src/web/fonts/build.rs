//! A font file, made of what the browser drew.

use super::{EM, Glyph, JOINER, Look};
use kurbo::{Affine, Shape};
use std::collections::BTreeMap;
use write_fonts::{
    FontBuilder,
    read::{FontRef, TableProvider},
    tables::{
        cmap::Cmap,
        glyf::{GlyfLocaBuilder, SimpleGlyph},
        gsub::{Gsub, SubstitutionLookup, SubstitutionLookupList, builders::*},
        head::Head,
        hhea::Hhea,
        hmtx::Hmtx,
        layout::{
            Feature, FeatureList, FeatureRecord, LangSys, Lookup, LookupFlag, Script, ScriptList,
            ScriptRecord, builders::Builder,
        },
        maxp::Maxp,
        name::{Name, NameRecord},
        os2::Os2,
        post::Post,
        variations::ivs_builder::VariationStoreBuilder,
        vmtx::LongMetric,
    },
    types::{FWord, GlyphId, GlyphId16, NameId, Tag, UfWord},
};

/// How finely places are told: so many to how large letters are.
const UNITS: u16 = 1024;

/// How tall lines are, and letters: as shares of how large those are. All of koeyo's fonts have
/// the same, for lines not to move when there's an emoji in one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    above: f32,
    below: f32,
    between: f32,
    capital: f32,
    small: f32,
}

impl Metrics {
    pub fn of(font: &[u8]) -> Option<Self> {
        let font = FontRef::new(font).ok()?;
        let units = f32::from(font.head().ok()?.units_per_em());
        let share = |v: i16| f32::from(v) / units;
        let (lines, letters) = (font.hhea().ok()?, font.os2().ok()?);
        Some(Self {
            above: share(lines.ascender().to_i16()),
            below: share(lines.descender().to_i16()),
            between: share(lines.line_gap().to_i16()),
            capital: letters.s_cap_height().map_or(0.7, share),
            small: letters.sx_height().map_or(0.5, share),
        })
    }
}

pub struct Font {
    metrics: Metrics,
    glyphs: Vec<(Look, f64)>,
    chars: BTreeMap<char, GlyphId16>,
    /// Several that become one.
    joined: LigatureSubBuilder,
    /// Letters at the start of a word, in the middle and at the end.
    forms: [SingleSubBuilder; 3],
    /// Pairs of those that become one.
    pairs: LigatureSubBuilder,
}

impl Font {
    pub fn new(metrics: Metrics) -> Self {
        let mut font = Self {
            metrics,
            glyphs: Vec::new(),
            chars: BTreeMap::new(),
            joined: LigatureSubBuilder::default(),
            forms: Default::default(),
            pairs: LigatureSubBuilder::default(),
        };
        // (The first one is for what the font doesn't have.)
        font.glyph(&Look::Nothing, 0.0);
        let nothing = font.glyph(&Look::Nothing, 0.0);
        for c in [JOINER, '\u{200c}', '\u{fe0e}', '\u{fe0f}'] {
            font.chars.insert(c, nothing);
        }
        font
    }

    fn glyph(&mut self, look: &Look, advance: f64) -> GlyphId16 {
        self.glyphs.push((look.clone(), advance));
        GlyphId16::new(self.glyphs.len() as u16 - 1)
    }

    pub fn add(&mut self, c: char, glyph: &Glyph) {
        if !self.chars.contains_key(&c) {
            let glyph = self.glyph(&glyph.look, glyph.advance);
            self.chars.insert(c, glyph);
        }
    }

    /// How a letter that's there looks at the start of a word, in the middle and at the end.
    pub fn add_forms(&mut self, c: char, forms: [&Glyph; 3]) {
        let Some(alone) = self.chars.get(&c).copied() else {
            return;
        };
        for (i, form) in forms.into_iter().enumerate() {
            let form = self.glyph(&form.look, form.advance);
            self.forms[i].insert(alone, form);
        }
    }

    /// How several that are there look together.
    pub fn add_joined(&mut self, chars: &[char], glyph: &Glyph) {
        let glyphs: Option<Vec<_>> = chars.iter().map(|c| self.chars.get(c).copied()).collect();
        if let Some(glyphs) = glyphs.filter(|glyphs| glyphs.len() > 1) {
            let glyph = self.glyph(&glyph.look, glyph.advance);
            self.joined.insert(glyphs, glyph);
        }
    }

    /// Two letters with forms that are written as one: alone or at the start of a word, and else.
    pub fn add_pair(&mut self, (a, b): (char, char), alone: &Glyph, last: &Glyph) {
        let form = |font: &Self, c: char, i: usize| {
            let glyph = font.chars.get(&c)?;
            font.forms[i]
                .iter()
                .find(|(from, _)| from == glyph)
                .map(|(_, to)| to)
        };
        let (Some(first), Some(middle), Some(end)) =
            (form(self, a, 0), form(self, a, 1), form(self, b, 2))
        else {
            return;
        };
        for (of, look) in [(first, alone), (middle, last)] {
            let look = self.glyph(&look.look, look.advance);
            self.pairs.insert(vec![of, end], look);
        }
    }

    pub fn build(self) -> Result<Vec<u8>, String> {
        let units = f64::from(UNITS) / f64::from(EM);
        let share = |v: f32| (v * f32::from(UNITS)).round() as i16;
        let (above, below) = (share(self.metrics.above), share(self.metrics.below));
        let count = u16::try_from(self.glyphs.len()).map_err(|_| "it has too many glyphs")?;

        let mut outlines = GlyfLocaBuilder::new();
        let mut widths = Vec::new();
        for (look, advance) in &self.glyphs {
            let outline = match look {
                Look::Outline(path) if !path.elements().is_empty() => {
                    let path = Affine::scale(units) * path;
                    SimpleGlyph::from_bezpath(&path).map_err(|e| format!("{e:?}"))?
                }
                _ => SimpleGlyph::default(),
            };
            let left = match look {
                Look::Outline(path) if !path.elements().is_empty() => path.bounding_box().x0,
                Look::Picture { left, .. } => f64::from(*left),
                _ => 0.0,
            };
            outlines.add_glyph(&outline).map_err(|e| e.to_string())?;
            widths.push(LongMetric::new(
                (advance * units).round() as u16,
                (left * units).round() as i16,
            ));
        }
        let (glyf, loca, format) = outlines.build();

        let head = Head {
            units_per_em: UNITS,
            y_min: below,
            y_max: above,
            x_max: UNITS as i16,
            lowest_rec_ppem: 6,
            index_to_loc_format: format as i16,
            ..Head::default()
        };
        let hhea = Hhea {
            ascender: FWord::new(above),
            descender: FWord::new(below),
            line_gap: FWord::new(share(self.metrics.between)),
            advance_width_max: UfWord::new(widths.iter().map(|w| w.advance).max().unwrap_or(0)),
            number_of_h_metrics: count,
            ..Hhea::default()
        };
        let os2 = Os2 {
            us_weight_class: 400,
            us_width_class: 5,
            s_typo_ascender: above,
            s_typo_descender: below,
            s_typo_line_gap: share(self.metrics.between),
            us_win_ascent: above.unsigned_abs(),
            us_win_descent: below.unsigned_abs(),
            ul_code_page_range_1: Some(0),
            ul_code_page_range_2: Some(0),
            sx_height: Some(share(self.metrics.small)),
            s_cap_height: Some(share(self.metrics.capital)),
            us_default_char: Some(0),
            us_break_char: Some(32),
            us_max_context: Some(8),
            ..Os2::default()
        };
        let chars = self
            .chars
            .iter()
            .map(|(c, glyph)| (*c, GlyphId::from(*glyph)));
        let chars = Cmap::from_mappings(chars).map_err(|e| e.to_string())?;

        let mut font = FontBuilder::new();
        let wrong = |e: write_fonts::BuilderError| e.to_string();
        font.add_table(&head).map_err(wrong)?;
        font.add_table(&hhea).map_err(wrong)?;
        font.add_table(&Maxp::new(count)).map_err(wrong)?;
        font.add_table(&os2).map_err(wrong)?;
        font.add_table(&Hmtx::new(widths, Vec::new()))
            .map_err(wrong)?;
        font.add_table(&chars).map_err(wrong)?;
        font.add_table(&loca).map_err(wrong)?;
        font.add_table(&glyf).map_err(wrong)?;
        font.add_table(&Post::default()).map_err(wrong)?;
        // (It has to have a name, but goes by another one: see `Fonts::register`.)
        let name = |id| NameRecord::new(3, 1, 0x409, id, "koeyo".to_owned().into());
        let names = [NameId::FAMILY_NAME, NameId::POSTSCRIPT_NAME].map(name);
        font.add_table(&Name::new(names.into())).map_err(wrong)?;
        if let Some(pictures) = pictures(&self.glyphs) {
            font.add_raw(Tag::new(b"sbix"), pictures);
        }
        if let Some(rules) = rules(self.joined, self.forms, self.pairs) {
            font.add_table(&rules).map_err(wrong)?;
        }
        Ok(font.build())
    }
}

/// The table of pictures, if there are any: a list of where each is, and then they themselves.
fn pictures(glyphs: &[(Look, f64)]) -> Option<Vec<u8>> {
    let is_picture = |(look, _): &(Look, f64)| matches!(look, Look::Picture { .. });
    if !glyphs.iter().any(is_picture) {
        return None;
    }
    let (mut places, mut all) = (Vec::new(), Vec::new());
    let start = 4 + 4 * (glyphs.len() as u32 + 1);
    for (look, _) in glyphs {
        places.extend((start + all.len() as u32).to_be_bytes());
        if let Look::Picture { png, left, bottom } = look {
            all.extend(left.to_be_bytes());
            all.extend(bottom.to_be_bytes());
            all.extend(b"png ");
            all.extend(png);
        }
    }
    places.extend((start + all.len() as u32).to_be_bytes());
    let mut table = Vec::new();
    // Its version, that outlines aren't drawn as well, one size of pictures, and where that is.
    table.extend(1u16.to_be_bytes());
    table.extend(1u16.to_be_bytes());
    table.extend(1u32.to_be_bytes());
    table.extend(12u32.to_be_bytes());
    // How many pixels large letters are there, and on what.
    table.extend(EM.to_be_bytes());
    table.extend(72u16.to_be_bytes());
    table.extend(places);
    table.extend(all);
    Some(table)
}

/// What becomes of characters next to each other.
fn rules(
    joined: LigatureSubBuilder,
    forms: [SingleSubBuilder; 3],
    pairs: LigatureSubBuilder,
) -> Option<Gsub> {
    let mut lookups: Vec<(&[u8; 4], SubstitutionLookup)> = Vec::new();
    // (Nothing varies.)
    let none = &mut VariationStoreBuilder::new(0);
    if !joined.is_empty() {
        let lookup = Lookup::new(LookupFlag::empty(), joined.build(none));
        lookups.push((b"ccmp", SubstitutionLookup::Ligature(lookup)));
    }
    for (name, form) in [b"init", b"medi", b"fina"].into_iter().zip(forms) {
        if !form.is_empty() {
            let lookup = Lookup::new(LookupFlag::empty(), form.build(none));
            lookups.push((name, SubstitutionLookup::Single(lookup)));
        }
    }
    if !pairs.is_empty() {
        let lookup = Lookup::new(LookupFlag::empty(), pairs.build(none));
        lookups.push((b"rlig", SubstitutionLookup::Ligature(lookup)));
    }
    if lookups.is_empty() {
        return None;
    }
    // (Features are told in the order of their names.)
    let mut features: Vec<(&[u8; 4], u16)> = (0..)
        .zip(&lookups)
        .map(|(i, (name, _))| (*name, i))
        .collect();
    features.sort();
    let all = (0..features.len() as u16).collect();
    let feature = |(name, lookup): (&[u8; 4], u16)| {
        FeatureRecord::new(Tag::new(name), Feature::new(None, vec![lookup]))
    };
    let script = Script::new(Some(LangSys::new(all)), Vec::new());
    Some(Gsub::new(
        ScriptList::new(vec![ScriptRecord::new(Tag::new(b"DFLT"), script)]),
        FeatureList::new(features.into_iter().map(feature).collect()),
        SubstitutionLookupList::new(lookups.into_iter().map(|(_, lookup)| lookup).collect()),
    ))
}
