//! The colors of code: what each part of it is, as the grammars tell that editors have. They take a
//! moment to be ready for a language, and memory once they are. So that's done beside everything
//! else, only when there's something new; and until it's done, code shows without them.

// (In a browser, a worker does it.)
#[cfg_attr(target_arch = "wasm32", path = "web/ink.rs")]
pub mod looks;

use koeyo_common::time::{Duration, Instant};
use looks::Looks;
#[cfg(target_arch = "wasm32")]
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, ops::Range, sync::Arc};
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};

/// How much is known at once.
const MOST: usize = 256;
/// How long the grammars stay in memory once nobody asks for them, and of how many languages. (One
/// that's ready takes from 10 MB to 90 MB, and a moment to be ready again.)
pub const IDLE: Duration = Duration::from_secs(5);
const READY: usize = 4;
/// How long one text may take: what's after that has no colors.
const LONGEST: Duration = Duration::from_secs(3);

/// What languages go by whose grammars don't know it.
const CALLED: &[(&str, &str)] = &[
    ("asm", "x86_64 Assembly"),
    ("assembly", "x86_64 Assembly"),
    ("cmd", "bat"),
    ("console", "sh"),
    ("cplusplus", "cpp"),
    ("csharp", "cs"),
    ("docker", "dockerfile"),
    ("fsharp", "fs"),
    ("golang", "go"),
    ("hcl", "tf"),
    ("json5", "json"),
    ("jsonc", "json"),
    ("jsx", "tsx"),
    ("node", "js"),
    ("objc", "Objective-C"),
    ("patch", "diff"),
    ("protobuf", "proto"),
    ("py3", "py"),
    ("python3", "py"),
    ("shell", "sh"),
    ("shellsession", "sh"),
    ("svg", "xml"),
    ("viml", "vim"),
];

/// What languages mostly go by, besides those.
const COMMON: &[&str] = &[
    "bash",
    "c",
    "c#",
    "c++",
    "cmake",
    "cpp",
    "cs",
    "css",
    "dart",
    "diff",
    "glsl",
    "go",
    "haskell",
    "html",
    "ini",
    "java",
    "javascript",
    "js",
    "json",
    "kotlin",
    "kt",
    "lua",
    "makefile",
    "markdown",
    "md",
    "nix",
    "php",
    "py",
    "python",
    "r",
    "rb",
    "rs",
    "ruby",
    "rust",
    "scss",
    "sh",
    "sql",
    "swift",
    "tex",
    "toml",
    "ts",
    "tsx",
    "typescript",
    "xml",
    "yaml",
    "yml",
    "zig",
    "zsh",
];

/// Whether that's what people call a language, as far as it's known without the grammars.
pub fn is_language(word: &str) -> bool {
    let is_it = |name: &&str| name.eq_ignore_ascii_case(word);
    COMMON.iter().any(is_it) || CALLED.iter().any(|(name, _)| is_it(name))
}

/// What a part of code is. What's none of these shows as text does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", derive(Serialize, Deserialize))]
pub enum Part {
    Comment,
    Keyword,
    Text,
    Number,
    Function,
    Type,
    /// Of a tag, an attribute, or a setting.
    Name,
    Added,
    Removed,
}

impl Part {
    /// As `0xrrggbb`, to be read on light themes, or on dark ones.
    pub fn color(self, light: bool) -> u32 {
        let (on_light, on_dark) = match self {
            Self::Comment => (0x5f6673, 0x8b92a8),
            Self::Keyword => (0x9b2393, 0xc99bf5),
            Self::Text => (0x2b6e2f, 0x9fd38b),
            Self::Number => (0x9a4a00, 0xf5b078),
            Self::Function => (0x2450b8, 0x82b1ff),
            Self::Type => (0x785700, 0xe8c66a),
            Self::Name => (0xb0302a, 0xf28b82),
            Self::Added => (0x1a6f35, 0x5fd694),
            Self::Removed => (0xb3261e, 0xff8a8a),
        };
        if light { on_light } else { on_dark }
    }
}

/// What the scopes of grammars are, by what they start with: `None` for what looks like the rest.
const SCOPES: &[(&str, Option<Part>)] = &[
    ("comment", Some(Part::Comment)),
    ("constant", Some(Part::Number)),
    ("constant.other.color", Some(Part::Number)),
    ("entity.name", Some(Part::Type)),
    ("entity.name.function", Some(Part::Function)),
    ("entity.name.macro", Some(Part::Function)),
    ("entity.name.tag", Some(Part::Name)),
    ("entity.other.attribute-name", Some(Part::Type)),
    ("entity.other.inherited-class", Some(Part::Type)),
    ("keyword", Some(Part::Keyword)),
    ("markup.deleted", Some(Part::Removed)),
    ("markup.heading", Some(Part::Keyword)),
    ("markup.inserted", Some(Part::Added)),
    ("markup.raw", Some(Part::Text)),
    ("meta.annotation", Some(Part::Type)),
    ("meta.diff.header", Some(Part::Comment)),
    ("meta.diff.range", Some(Part::Number)),
    ("meta.embedded", None),
    ("meta.interpolation", None),
    ("punctuation", None),
    ("punctuation.definition.comment", Some(Part::Comment)),
    ("punctuation.definition.deleted", Some(Part::Removed)),
    ("punctuation.definition.inserted", Some(Part::Added)),
    ("punctuation.definition.string", Some(Part::Text)),
    ("source", None),
    ("storage", Some(Part::Keyword)),
    ("string", Some(Part::Text)),
    ("support.class", Some(Part::Type)),
    ("support.constant", Some(Part::Number)),
    ("support.function", Some(Part::Function)),
    ("support.macro", Some(Part::Function)),
    ("support.type", Some(Part::Type)),
    ("support.type.property-name", Some(Part::Name)),
    ("variable", None),
    ("variable.annotation", Some(Part::Type)),
    ("variable.function", Some(Part::Function)),
    ("variable.language", Some(Part::Keyword)),
];

/// Some code, and what language it's said to be in.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(target_arch = "wasm32", derive(Serialize, Deserialize))]
pub struct Code {
    pub language: String,
    pub code: String,
}

/// Where the parts of a code are, in order.
pub type Parts = Vec<(Range<usize>, Part)>;

#[cfg(target_arch = "wasm32")]
pub use crate::web::fonts::code as font;

/// The font that the system has for code.
#[cfg(not(target_arch = "wasm32"))]
pub fn font() -> Option<String> {
    let mut fonts = slint::fontique_012::shared_collection();
    let family = slint::fontique_012::fontique::GenericFamily::Monospace;
    let family = fonts.generic_families(family).next()?;
    fonts.family_name(family).map(str::to_owned)
}

/// Hears what the parts of a code are, wherever that's found out.
pub type Found = Arc<dyn Fn(Code, Parts) + Send + Sync>;

/// What's known of code.
pub struct Ink {
    /// `None` while it's being looked at. With when it was last asked for.
    known: HashMap<Code, (Option<Arc<Parts>>, u64)>,
    asked: u64,
    /// Hears what's found.
    found: Found,
    looks: Option<Looks>,
}

impl Ink {
    pub fn new(found: impl Fn(Code, Parts) + Send + Sync + 'static) -> Self {
        Self {
            known: HashMap::new(),
            asked: 0,
            found: Arc::new(found),
            looks: None,
        }
    }

    /// The parts of a code. `None` as long as they aren't known: they'll be told.
    pub fn parts(&mut self, code: &Code) -> Option<Arc<Parts>> {
        if code.language.is_empty() {
            return Some(Arc::default());
        }
        self.asked += 1;
        if let Some((parts, asked)) = self.known.get_mut(code) {
            *asked = self.asked;
            return parts.clone();
        }
        if self.known.len() >= MOST {
            // What was asked for the longest ago is the least likely to show.
            let since = self.asked.saturating_sub(MOST as u64 / 2);
            self.known.retain(|_, (_, asked)| *asked >= since);
        }
        let looks = self.looks.get_or_insert_with(|| {
            // (There may never be any code.)
            Looks::start(self.found.clone())
        });
        self.known.insert(code.clone(), (None, self.asked));
        looks.at(code.clone());
        None
    }

    /// That's what the parts of a code are.
    pub fn is(&mut self, code: Code, parts: Parts) {
        let asked = self.asked;
        self.known.insert(code, (Some(Arc::new(parts)), asked));
    }
}

/// Who looks at codes.
pub struct Looker {
    rules: Vec<(Scope, Option<Part>)>,
    grammars: Option<SyntaxSet>,
    /// The languages that those are ready for.
    ready: Vec<String>,
}

impl Looker {
    pub fn new() -> Self {
        Self {
            rules: rules(),
            grammars: None,
            ready: Vec::new(),
        }
    }

    /// Nobody asked for so long that what's ready isn't worth its memory.
    pub fn rest(&mut self) {
        self.grammars = None;
    }

    pub fn look(&mut self, code: &Code) -> Parts {
        if self.ready.len() >= READY && !self.ready.contains(&code.language) {
            self.grammars = None;
        }
        if self.grammars.is_none() {
            self.ready.clear();
        }
        if !self.ready.contains(&code.language) {
            self.ready.push(code.language.clone());
        }
        let grammars = self
            .grammars
            .get_or_insert_with(two_face::syntax::extra_newlines);
        parts(grammars, &self.rules, code)
    }
}

fn rules() -> Vec<(Scope, Option<Part>)> {
    let rule = |(scope, part): &(&str, Option<Part>)| Some((Scope::new(scope).ok()?, *part));
    SCOPES.iter().filter_map(rule).collect()
}

/// The grammar of a language, by what people call it: its name, or how its files end.
fn grammar<'a>(grammars: &'a SyntaxSet, language: &str) -> Option<&'a SyntaxReference> {
    // (As in `rust,ignore`, or `{.rust}`.)
    let word = |c: char| !c.is_alphanumeric() && !"+#-_./ ".contains(c);
    let mut words = language.split(word).filter(|word| !word.is_empty());
    let name = words.next()?.trim_start_matches('.').to_lowercase();
    let called = CALLED.iter().find(|(called, _)| *called == name);
    grammars.find_syntax_by_token(called.map_or(&name, |(_, grammar)| grammar))
}

fn parts(grammars: &SyntaxSet, rules: &[(Scope, Option<Part>)], code: &Code) -> Parts {
    let mut parts: Parts = Vec::new();
    let Some(grammar) = grammar(grammars, &code.language) else {
        return parts;
    };
    let started = Instant::now();
    let (mut state, mut scopes) = (ParseState::new(grammar), ScopeStack::new());
    let mut start = 0;
    // (The grammars want each line to end.)
    let text = format!("{}\n", code.code);
    for line in text.split_inclusive('\n') {
        let Ok(changes) = state.parse_line(line, grammars) else {
            break;
        };
        let mut from = 0;
        let ends = [(line.len(), None)];
        let changes = changes.into_iter().map(|(at, change)| (at, Some(change)));
        for (at, change) in changes.chain(ends) {
            let word = line.get(from..at).unwrap_or_default();
            if let Some(part) = part(scopes.as_slice(), rules, word) {
                let at = start + from..(start + at).min(code.code.len());
                match parts.last_mut() {
                    Some((last, same)) if *same == part && last.end == at.start => {
                        last.end = at.end;
                    }
                    _ if at.is_empty() => {}
                    _ => parts.push((at, part)),
                }
            }
            from = at.max(from);
            if change.is_some_and(|change| scopes.apply(&change).is_err()) {
                return parts;
            }
        }
        start += line.len();
        if started.elapsed() > LONGEST {
            break;
        }
    }
    parts
}

/// What a word in these scopes is, the last of which say the most.
fn part(scopes: &[Scope], rules: &[(Scope, Option<Part>)], word: &str) -> Option<Part> {
    if word.trim().is_empty() {
        return None;
    }
    let is_key = |scope: &Scope| scope.build_string().starts_with("meta.mapping.key");
    let found = scopes.iter().rev().find_map(|scope| {
        let rules = rules.iter().filter(|(of, _)| of.is_prefix_of(*scope));
        rules.max_by_key(|(of, _)| of.len()).map(|(_, part)| *part)
    });
    match found.flatten()? {
        // Signs are none, though they're called that.
        Part::Keyword if !word.contains(char::is_alphanumeric) => None,
        // JSON's names are texts otherwise.
        Part::Text if scopes.iter().any(is_key) => Some(Part::Name),
        part => Some(part),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn inked(grammars: &SyntaxSet, language: &str, code: &str) -> Vec<(String, Part)> {
        let code = Code {
            language: language.into(),
            code: code.into(),
        };
        let parts = parts(grammars, &rules(), &code);
        let text = |(at, part): (Range<usize>, Part)| (code.code[at].trim().to_owned(), part);
        parts.into_iter().map(text).collect()
    }

    #[test]
    fn code_has_colors() {
        use Part::*;
        let grammars = two_face::syntax::extra_newlines();
        for (language, code, expected) in [
            (
                "rust",
                "// é\npub fn go(a: u8) -> Vec<u8> {\n    let b = \"c\";\n    a.go(1)\n}",
                &[
                    ("// é", Comment),
                    ("pub", Keyword),
                    ("fn", Keyword),
                    ("go", Function),
                    ("let", Keyword),
                    ("\"c\"", Text),
                    ("1", Number),
                ][..],
            ),
            (
                "py",
                "def go(a):\n    return a and None # no",
                &[
                    ("def", Keyword),
                    ("go", Function),
                    ("return", Keyword),
                    ("and", Keyword),
                    ("None", Number),
                    ("# no", Comment),
                ],
            ),
            (
                "ts",
                "const a: string = `b${c}`;",
                &[("const", Keyword), ("`b", Text), ("`", Text)],
            ),
            (
                "json",
                "{\"a\": \"b\"}",
                &[("\"a\"", Name), ("\"b\"", Text)],
            ),
            ("toml", "[a]\nb = 1", &[("1", Number)]),
            (
                "html",
                "<a href=\"b\">c</a>",
                &[("a", Name), ("\"b\"", Text)],
            ),
            ("diff", "+a\n-b\n c", &[("+a", Added), ("-b", Removed)]),
            ("sh", "echo \"a\" # b", &[("\"a\"", Text), ("# b", Comment)]),
        ] {
            let parts = inked(&grammars, language, code);
            for (text, part) in expected {
                let found = parts.iter().any(|(t, p)| t == text && p == part);
                assert!(found, "{language}: {text} is no {part:?} in {parts:?}");
            }
        }
        assert_eq!(inked(&grammars, "nothing", "fn a"), []);
        assert_eq!(inked(&grammars, "rust,ignore", "fn")[0].1, Keyword);
        assert_eq!(inked(&grammars, "rust", ""), []);
    }

    #[test]
    fn languages_are_known_by_what_they_are_called() {
        let grammars = two_face::syntax::extra_newlines();
        for name in CALLED.iter().map(|(name, _)| name).chain(COMMON) {
            assert!(grammar(&grammars, name).is_some(), "{name}");
        }
        for scope in SCOPES {
            assert!(Scope::new(scope.0).is_ok(), "{}", scope.0);
        }
    }

    #[test]
    fn colors_come_once_they_are_known() {
        let (found, finds) = mpsc::channel();
        let mut ink = Ink::new(move |code, parts| {
            let _ = found.send((code, parts));
        });
        let code = Code {
            language: "json".into(),
            code: "1".into(),
        };
        assert_eq!(ink.parts(&code), None);
        // (Nobody looks twice.)
        assert_eq!(ink.parts(&code), None);
        let (of, parts) = finds.recv_timeout(Duration::from_secs(60)).unwrap();
        assert_eq!(
            (&of, parts.as_slice()),
            (&code, &[(0..1, Part::Number)][..])
        );
        ink.is(of, parts);
        assert_eq!(ink.parts(&code).unwrap().len(), 1);
        assert!(finds.try_recv().is_err());
        // Without a language, there's nothing to look for.
        let plain = Code {
            language: String::new(),
            code: "1".into(),
        };
        assert_eq!(ink.parts(&plain), Some(Arc::default()));
    }

    /// The grammars have licenses of their own, which `website/licenses.mjs` puts among the others.
    /// (With `KOEYO_WRITE=1`, this writes them.)
    #[test]
    fn licenses_of_the_grammars_are_there() {
        let mut whose: std::collections::BTreeMap<String, Vec<String>> = Default::default();
        for license in two_face::acknowledgement::listing().for_syntaxes() {
            let of = license.rel_path.parent().unwrap_or(&license.rel_path);
            let of = of.to_string_lossy().replace('\\', "/");
            let text = license.text.replace("\r\n", "\n");
            let lines: Vec<_> = text.lines().map(str::trim_end).collect();
            let text = lines.join("\n").trim().to_owned();
            whose.entry(text).or_default().push(of);
        }
        let line = "=".repeat(80);
        let mut texts: Vec<_> = whose.into_iter().map(|(text, of)| (of, text)).collect();
        texts.sort();
        let texts = texts.into_iter().map(|(of, text)| {
            let of = of.join(", ");
            format!("{line}\nGrammars that code is read with: {of}\n{line}\n\n{text}\n")
        });
        let all = texts.collect::<Vec<_>>().join("\n");
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../website/grammars.txt");
        if std::env::var_os("KOEYO_WRITE").is_some() {
            std::fs::write(path, &all).unwrap();
        }
        let kept = std::fs::read_to_string(path).unwrap_or_default();
        assert!(
            kept.replace("\r\n", "\n") == all,
            "{path} is of other grammars"
        );
    }

    #[test]
    fn colors_can_be_read() {
        let light = |c: u32| {
            let part = |shift: u32| {
                let c = f64::from((c >> shift) & 0xff) / 255.0;
                match c <= 0.04045 {
                    true => c / 12.92,
                    false => ((c + 0.055) / 1.055).powf(2.4),
                }
            };
            0.2126 * part(16) + 0.7152 * part(8) + 0.0722 * part(0)
        };
        use Part::*;
        for part in [
            Comment, Keyword, Text, Number, Function, Type, Name, Added, Removed,
        ] {
            // (On about what's behind code, in a light theme and a dark one.)
            for (is_light, behind) in [(true, 0xeceef2), (false, 0x1e2029)] {
                let (a, b) = (light(part.color(is_light)), light(behind));
                let contrast = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                assert!(contrast >= 4.5, "{part:?}, {is_light}: {contrast:.2}");
            }
        }
    }
}
