//! Characters that koeyo's own font (Inter) doesn't have: emoji, Japanese, Thai and all the rest.
//! The browser has fonts for them, but doesn't hand those out. So it's asked to draw each such
//! character once, large, where nobody sees it, and what comes of that becomes a font of koeyo's
//! own: a picture if it's in color, and otherwise its outline, which can have any color and size.
//!
//! Slint settles on how a text looks when it first shows. So this has to know of what's in it
//! before that: [`see`] hears of every text that comes from the server or is typed.

mod build;
mod trace;

use super::page;
use build::{Font, Metrics};
use kurbo::BezPath;
use slint::fontique_012::{
    fontique::{
        Blob, Charmap, CharmapIndex, FallbackKey, FamilyId, FontInfoOverride, GenericFamily,
        Script, ScriptExt,
    },
    shared_collection,
};
use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap, HashSet},
    rc::Rc,
    sync::Arc,
};
use tracing::error;
use unicode_segmentation::UnicodeSegmentation;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{CanvasRenderingContext2d, HtmlCanvasElement};

/// How large characters are drawn, in pixels. Emoji show at up to a third of that, on phones with
/// three pixels for each of a computer's.
const EM: u16 = 128;

/// Joins characters into one, and stands for the letter next to an Arabic one here.
const JOINER: char = '\u{200d}';

/// The line that Arabic letters are joined with, as a character of its own.
const LINE: char = '\u{640}';

/// Has the character before it show in color.
const IN_COLOR: char = '\u{fe0f}';

/// So many fonts at most, each with what was new at some time. Then they're made into one.
const MOST: usize = 10;

const ANY: &str = "system-ui, sans-serif, \"Segoe UI Emoji\", \"Apple Color Emoji\", \
                   \"Noto Color Emoji\"";
const FOR_CODE: &str = "ui-monospace, \"Cascadia Mono\", Consolas, Menlo, \"Roboto Mono\", \
                        \"DejaVu Sans Mono\", monospace";

/// What the one for code is called.
const CODE: &str = "koeyo code";

thread_local! {
    static FONTS: RefCell<Option<Fonts>> = const { RefCell::new(None) };
}

/// A text is going to show: whatever is in it that koeyo's own font doesn't have, there's a font
/// for after this.
pub fn see(text: &str) {
    if !text.is_ascii() {
        with_fonts(|fonts| fonts.see(text));
    }
}

/// The font for code: the browser's.
pub fn code() -> Option<String> {
    with_fonts(Fonts::code)?
}

/// Has characters drawn that may be needed later, as long as that takes no longer than `ms`.
/// Returns the rest. (They're only in a font once they're seen.)
pub fn prepare(text: &str, ms: f64) -> &str {
    let until = js_sys::Date::now() + ms;
    let mut left = text;
    with_fonts(|fonts| {
        for cluster in text.graphemes(true) {
            if js_sys::Date::now() > until {
                break;
            }
            fonts.draw_parts(cluster);
            left = &left[cluster.len()..];
        }
    });
    left
}

fn with_fonts<T>(act: impl FnOnce(&mut Fonts) -> T) -> Option<T> {
    FONTS.with_borrow_mut(|fonts| {
        if fonts.is_none() {
            *fonts = Fonts::new()
                .inspect_err(|e| error!("only what's in koeyo's own font shows: {}", page::said(e)))
                .ok();
        }
        fonts.as_mut().map(act)
    })
}

/// How a character looks.
#[derive(Clone, Debug)]
pub enum Look {
    /// It's nothing to see: it does something to others.
    Nothing,
    /// Its outline, in pixels of [`EM`], upwards from the line that's written on.
    Outline(BezPath),
    /// A PNG, and how far its bottom left is from where the character is.
    Picture {
        png: Vec<u8>,
        left: i16,
        bottom: i16,
    },
}

#[derive(Clone, Debug)]
pub struct Glyph {
    pub look: Look,
    /// How wide it is with the room around it, in pixels of [`EM`].
    pub advance: f64,
}

struct Fonts {
    on: CanvasRenderingContext2d,
    canvas: HtmlCanvasElement,
    /// What koeyo's own font has.
    own: (Blob<u8>, CharmapIndex),
    own_family: FamilyId,
    metrics: Metrics,
    /// What was looked at already.
    seen: HashSet<String>,
    drawn: HashMap<String, Rc<Glyph>>,
    /// Several characters that show as one.
    joined: Vec<Vec<char>>,
    /// The fonts that were made, and what each has, the newest first.
    made: Vec<(FamilyId, BTreeSet<char>)>,
    /// What koeyo's own font has, but not in color, while it was meant to be: hearts, say.
    colored: BTreeSet<char>,
    code: Option<String>,
    /// How many were made in all, for each to have a name of its own.
    number: u32,
}

impl Fonts {
    fn new() -> Result<Self, JsValue> {
        let canvas: HtmlCanvasElement = page::document().create_element("canvas")?.unchecked_into();
        let how = js_sys::Object::new();
        // (It's read all the time, which takes long if it's on the graphics card.)
        js_sys::Reflect::set(&how, &"willReadFrequently".into(), &true.into())?;
        let on = canvas.get_context_with_context_options("2d", &how)?;
        let on = on.ok_or("there's nothing to draw on")?.unchecked_into();

        let mut collection = shared_collection();
        let own_family = collection.generic_families(GenericFamily::SansSerif).next();
        let own_family = own_family.ok_or("there's no font at all")?;
        let own = collection.family(own_family).ok_or("its font is gone")?;
        let own = own.default_font().ok_or("its font is empty")?;
        let content = own.load(None).ok_or("its font can't be read")?;
        let metrics = Metrics::of(content.data()).ok_or("its font has no size")?;
        let own = (content, own.charmap_index());
        Ok(Self {
            on,
            canvas,
            own,
            own_family,
            metrics,
            seen: HashSet::new(),
            drawn: HashMap::new(),
            joined: Vec::new(),
            made: Vec::new(),
            colored: BTreeSet::new(),
            code: None,
            number: 0,
        })
    }

    fn own(&self) -> Option<Charmap<'_>> {
        self.own.1.charmap(self.own.0.data())
    }

    fn see(&mut self, text: &str) {
        let mut new = BTreeSet::new();
        let mut colored = false;
        for cluster in text.graphemes(true) {
            if cluster.is_ascii() || self.seen.contains(cluster) {
                continue;
            }
            self.seen.insert(cluster.to_owned());
            let chars = parts(cluster);
            if chars
                .iter()
                .any(|c| c.is_control() || *c == char::REPLACEMENT_CHARACTER)
            {
                continue;
            }
            let is_own = self.own().is_some_and(|own| {
                let has = |c: &char| own.map(*c).is_some_and(|glyph| glyph != 0);
                chars.iter().all(has)
            });
            match (is_own, &chars[..]) {
                // (Numbers and letters stay what they are.)
                (true, [one]) if *one >= '\u{2000}' && cluster.contains(IN_COLOR) => {
                    self.draw(cluster);
                    colored |= self.colored.insert(*one);
                }
                (true, _) => {}
                (false, _) => {
                    self.draw_parts(cluster);
                    if chars.len() > 1 && self.is_one(cluster, &chars) {
                        self.joined.push(chars.clone());
                    }
                    new.extend(chars);
                }
            }
        }
        if colored {
            self.make_colored();
        }
        if !new.is_empty() {
            self.make(new);
        }
    }

    /// Whether the browser shows this as one thing. (What it doesn't know, such as new emoji of
    /// several, it shows as the several.)
    fn is_one(&mut self, cluster: &str, chars: &[char]) -> bool {
        let whole = self.draw(cluster);
        let first = self.draw(&chars[0].to_string());
        !matches!(whole.look, Look::Picture { .. }) || whole.advance < 1.6 * first.advance.max(1.0)
    }

    /// Draws a character that may be made of several, and each of those.
    fn draw_parts(&mut self, cluster: &str) {
        let chars = parts(cluster);
        self.draw(cluster);
        for c in chars {
            for form in forms(c) {
                self.draw(&form);
            }
        }
    }

    /// Makes a font of characters that there's none for yet.
    fn make(&mut self, mut chars: BTreeSet<char>) {
        if self.made.len() >= MOST {
            for (_, had) in self.made.drain(..) {
                chars.extend(had);
            }
        }
        let mut font = Font::new(self.metrics);
        for c in &chars {
            let forms: Vec<_> = forms(*c).iter().map(|form| self.draw(form)).collect();
            match &forms[..] {
                [only] => font.add(*c, only),
                [alone, first, middle, last] => {
                    font.add(*c, alone);
                    font.add_forms(*c, [first, middle, last]);
                }
                _ => {}
            }
        }
        // (Slint takes the first font that has all of the characters, so that has to know of all
        // that they make together.)
        for joined in &self.joined.clone() {
            if joined.iter().all(|c| chars.contains(c)) {
                let cluster: String = joined.iter().collect();
                font.add_joined(joined, &self.draw(&cluster));
            }
        }
        const LAM: char = '\u{644}';
        for alef in ['\u{622}', '\u{623}', '\u{625}', '\u{627}'] {
            if chars.contains(&LAM) && chars.contains(&alef) {
                let alone = self.draw(&format!("{LAM}{alef}"));
                let last = self.draw(&format!("{JOINER}{LAM}{alef}"));
                font.add_pair((LAM, alef), &alone, &last);
            }
        }
        let Some(family) = self.register(font, None) else {
            return;
        };
        self.made.insert(0, (family, chars));
        let families: Vec<_> = self.made.iter().map(|(family, _)| *family).collect();
        let mut collection = shared_collection();
        collection.set_generic_families(GenericFamily::Emoji, families.iter().copied());
        let all = families.into_iter().chain([self.own_family]);
        for (script, _) in Script::all_samples() {
            collection.set_fallbacks(FallbackKey::new(*script, None), all.clone());
        }
    }

    /// Makes the font of what koeyo's own has without colors.
    fn make_colored(&mut self) {
        let mut font = Font::new(self.metrics);
        for c in self.colored.clone() {
            font.add(c, &self.draw(&format!("{c}{IN_COLOR}")));
        }
        if let Some(family) = self.register(font, None) {
            let mut collection = shared_collection();
            for generic in [
                GenericFamily::SansSerif,
                GenericFamily::SystemUi,
                GenericFamily::UiSansSerif,
            ] {
                collection.set_generic_families(generic, [family, self.own_family].into_iter());
            }
        }
    }

    fn code(&mut self) -> Option<String> {
        if self.code.is_none() {
            let mut font = Font::new(self.metrics);
            for c in ' '..='~' {
                font.add(c, &self.look(&c.to_string(), FOR_CODE));
            }
            self.register(font, Some(CODE))?;
            self.code = Some(CODE.into());
        }
        self.code.clone()
    }

    fn register(&mut self, font: Font, name: Option<&str>) -> Option<FamilyId> {
        let content = font
            .build()
            .inspect_err(|e| error!("a font can't be made: {e}"))
            .ok()?;
        self.number += 1;
        let name = name.map_or_else(|| format!("koeyo {}", self.number), str::to_owned);
        let about = FontInfoOverride {
            family_name: Some(&name),
            ..FontInfoOverride::default()
        };
        let made = shared_collection().register_fonts(Blob::new(Arc::new(content)), Some(about));
        if made.is_empty() {
            error!("Slint doesn't take a font of koeyo's own");
        }
        made.first().map(|(family, _)| *family)
    }

    fn draw(&mut self, cluster: &str) -> Rc<Glyph> {
        if let Some(drawn) = self.drawn.get(cluster) {
            return drawn.clone();
        }
        let is_seen = |c: char| !is_unseen(c);
        let glyph = match cluster.chars().any(is_seen) {
            true => self.look(cluster, ANY),
            false => Glyph {
                look: Look::Nothing,
                advance: 0.0,
            },
        };
        let glyph = Rc::new(glyph);
        self.drawn.insert(cluster.to_owned(), glyph.clone());
        glyph
    }

    /// Has the browser draw something, and looks at that.
    fn look(&self, text: &str, fonts: &str) -> Glyph {
        self.try_look(text, fonts).unwrap_or_else(|e| {
            error!("the browser can't draw {text:?}: {}", page::said(&e));
            Glyph {
                look: Look::Nothing,
                advance: 0.0,
            }
        })
    }

    fn try_look(&self, text: &str, fonts: &str) -> Result<Glyph, JsValue> {
        let font = format!("{EM}px {fonts}");
        self.on.set_font(&font);
        // An Arabic letter next to others is drawn with the line that joins them, which is then
        // cut off. (They're written from right to left: what's before one is right of it.)
        let is_joined = text.chars().any(joins);
        let before = is_joined && text.starts_with(JOINER);
        let after = is_joined && text.ends_with(JOINER);
        let with_lines = text.replace(JOINER, LINE.encode_utf8(&mut [0; 4]));
        let text = if is_joined { &with_lines } else { text };
        let line = match before || after {
            true => self.on.measure_text(LINE.encode_utf8(&mut [0; 4]))?.width(),
            false => 0.0,
        };
        let cut = |is_there: bool| if is_there { line } else { 0.0 };

        let size = self.on.measure_text(text)?;
        let advance = size.width() - cut(before) - cut(after);
        // (With a little around it, for what's between pixels.)
        let left = (size.actual_bounding_box_left().ceil() as i32).max(0) + 2;
        let top = (size.actual_bounding_box_ascent().ceil() as i32).max(0) + 2;
        let width = left + size.actual_bounding_box_right().ceil() as i32 + 2;
        let height = top + size.actual_bounding_box_descent().ceil() as i32 + 2;
        let nothing = Glyph {
            look: Look::Nothing,
            advance,
        };
        if width <= 4 || height <= 4 || width > 4096 || height > 4096 {
            return Ok(nothing);
        }
        // (That makes it empty, too, and forgets the font.)
        self.canvas.set_width(width as u32);
        self.canvas.set_height(height as u32);
        self.on.set_font(&font);
        self.on.set_fill_style_str("#fff");
        let start = f64::from(left) + cut(after);
        if before || after {
            // (They overlap a little, for nothing to show between them.)
            const OVER: f64 = 1.5;
            let from = if after { start - OVER } else { 0.0 };
            let to = if before {
                start + advance + OVER
            } else {
                f64::from(width)
            };
            self.on.begin_path();
            self.on.rect(from, 0.0, to - from, f64::from(height));
            self.on.clip();
        }
        self.on.fill_text(text, f64::from(left), f64::from(top))?;
        let pixels = self.on.get_image_data(0, 0, width, height)?.data().0;
        // It was to be white: whatever isn't has colors of its own.
        let pixels = pixels.as_chunks::<4>().0;
        let has_color = |p: &[u8; 4]| p[3] > 128 && p[..3].iter().any(|v| *v < 200);
        let size = (width as usize, height as usize);
        let look = if pixels.iter().any(has_color) {
            picture(pixels.as_flattened(), size, (left, top))
        } else {
            let alpha: Vec<u8> = pixels.iter().map(|p| p[3]).collect();
            let outline = trace::outline(&alpha, size, (start, f64::from(top)));
            Some(Look::Outline(outline))
        };
        Ok(look.map_or(nothing, |look| Glyph { look, advance }))
    }
}

/// A picture without what's empty around it. `origin` is where on it the character is.
fn picture(pixels: &[u8], (width, height): (usize, usize), origin: (i32, i32)) -> Option<Look> {
    let is_seen = |x: usize, y: usize| pixels[4 * (y * width + x) + 3] != 0;
    let row = |y: &usize| (0..width).any(|x| is_seen(x, *y));
    let column = |x: &usize| (0..height).any(|y| is_seen(*x, y));
    let (top, bottom) = ((0..height).find(row)?, (0..height).rfind(row)? + 1);
    let (left, right) = ((0..width).find(column)?, (0..width).rfind(column)? + 1);
    let rows = (top..bottom).map(|y| &pixels[4 * (y * width + left)..4 * (y * width + right)]);
    let cut: Vec<u8> = rows.flatten().copied().collect();
    let mut png = Vec::new();
    image::ImageEncoder::write_image(
        image::codecs::png::PngEncoder::new(&mut png),
        &cut,
        (right - left) as u32,
        (bottom - top) as u32,
        image::ExtendedColorType::Rgba8,
    )
    .ok()?;
    Some(Look::Picture {
        png,
        left: left as i16 - origin.0 as i16,
        bottom: origin.1 as i16 - bottom as i16,
    })
}

/// Whether a character shows nothing itself, but does something to others.
fn is_unseen(c: char) -> bool {
    matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}'
        | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{e0000}'..='\u{e0fff}')
}

/// What one is made of, without what only says whether it's in color. (Fonts leave that out, too.)
fn parts(cluster: &str) -> Vec<char> {
    let is_part = |c: &char| !matches!(c, '\u{fe00}'..='\u{fe0f}');
    cluster.chars().filter(is_part).collect()
}

/// Whether a letter looks different where others are next to it.
fn joins(c: char) -> bool {
    matches!(c, '\u{620}'..='\u{63f}' | '\u{641}'..='\u{64a}' | '\u{66e}'..='\u{66f}'
        | '\u{671}'..='\u{6d3}' | '\u{6fa}'..='\u{6ff}' | '\u{712}'..='\u{72f}'
        | '\u{74d}'..='\u{77f}' | '\u{8a0}'..='\u{8c9}')
}

/// How to have a character drawn alone, and if it [`joins`] others, at the start, in the middle and
/// at the end of a word, too.
fn forms(c: char) -> Vec<String> {
    match joins(c) {
        true => vec![
            c.to_string(),
            format!("{c}{JOINER}"),
            format!("{JOINER}{c}{JOINER}"),
            format!("{JOINER}{c}"),
        ],
        false => vec![c.to_string()],
    }
}
