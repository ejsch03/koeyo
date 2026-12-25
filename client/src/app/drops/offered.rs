//! What Wayland tells of what's dragged. Programs offer it as one or more kinds of data (by their
//! MIME types), of which koeyo asks for the one that it can make the most of.

use super::Drag;
use crate::app::files::{self, Unread, too_large};
use anyhow::{Context, Result};
use koeyo_common::proto::MAX_FILE;
use std::{
    ffi::OsString,
    io::{Cursor, PipeReader, Read},
    os::unix::ffi::OsStringExt,
    path::PathBuf,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};
use tracing::{debug, warn};
use zbus::{blocking::Connection, zvariant::Value};

/// Where files are, one in each line. (Or websites.)
const PLACES: &str = "text/uri-list";

/// A key to files that the desktop makes available to apps in a sandbox.
const KEYS: [&str; 2] = [
    "application/vnd.portal.filetransfer",
    "application/vnd.portal.files",
];

/// What Chrome's pictures come as, and others' that aren't on the disk. Their name follows.
const INSIDE: &str = "application/octet-stream;name=";

/// Pictures without a name, with what they're called then.
const PICTURES: [(&str, &str); 4] = [
    ("image/png", "picture.png"),
    ("image/gif", "picture.gif"),
    ("image/webp", "picture.webp"),
    ("image/jpeg", "picture.jpg"),
];

/// The most that's read of anything but files' own content.
const LIST: u64 = 1 << 20;

/// What a program offers, as the desktop passes it on.
pub trait Offer: Send + Sync + 'static {
    fn kinds(&self) -> &[String];

    /// Has the program write it as one of those.
    fn receive(&self, kind: &str) -> Result<PipeReader>;

    /// Says that koeyo would take that kind of it, or none.
    fn answer(&self, kind: Option<&str>);

    /// All that was dropped is here.
    fn finish(&self);
}

/// How files are offered.
#[derive(Clone, Debug, PartialEq)]
enum Way {
    /// By where they are.
    Places,
    /// By a key to them, of this kind.
    Key(&'static str),
    /// One's content is what's offered, of this kind. That's its name.
    Content(String, String),
}

impl Way {
    fn kind(&self) -> &str {
        match self {
            Self::Places => PLACES,
            Self::Key(kind) => kind,
            Self::Content(kind, _) => kind,
        }
    }
}

/// Something that's over the window.
pub struct Dragged<O> {
    offer: O,
    /// How there may be files in it, the best way first.
    ways: Mutex<Vec<Way>>,
    /// Whether it's known that the places that are offered are files', if they're still there.
    known: AtomicBool,
    /// Whether the app is being asked.
    asks: AtomicBool,
    taken: AtomicBool,
}

impl<O: Offer> Dragged<O> {
    pub fn new(offer: O) -> Arc<Self> {
        let is_sandboxed = std::env::var_os("FLATPAK_ID").is_some();
        Arc::new(Self {
            ways: Mutex::new(ways(offer.kinds(), is_sandboxed)),
            offer,
            known: AtomicBool::new(false),
            asks: AtomicBool::new(false),
            taken: AtomicBool::new(false),
        })
    }

    /// The best way there is, now that it's known whether the places are files'.
    fn way(&self) -> Option<Way> {
        let mut ways = self.ways.lock().unwrap_or_else(PoisonError::into_inner);
        if ways.first() == Some(&Way::Places) && !self.known.swap(true, Ordering::Relaxed) {
            let places = self
                .places()
                .inspect_err(|e| debug!("there's no telling what's dragged: {e:#}"));
            if places.is_ok_and(|places| places.is_empty()) {
                ways.remove(0);
            }
        }
        ways.first().cloned()
    }

    fn places(&self) -> Result<Vec<PathBuf>> {
        let mut list = String::new();
        let from = self.offer.receive(PLACES)?;
        from.take(LIST).read_to_string(&mut list)?;
        Ok(paths(&list))
    }

    /// It's over the window, or moved there: says whether it's taken, once the app has said so.
    pub fn over(self: &Arc<Self>) {
        if self.asks.swap(true, Ordering::Relaxed) {
            return;
        }
        let this = self.clone();
        let ask = move || {
            let way = this.way();
            let asked = slint::invoke_from_event_loop(move || {
                let taken = way.is_some() && files::take(Drag::Over);
                if this.taken.swap(taken, Ordering::Relaxed) != taken {
                    this.offer
                        .answer(way.as_ref().filter(|_| taken).map(Way::kind));
                }
                this.asks.store(false, Ordering::Relaxed);
            });
            if let Err(e) = asked {
                debug!("koeyo is about to quit: {e}");
            }
        };
        // (The other program may take its time.)
        if let Err(e) = thread::Builder::new().name("drag".into()).spawn(ask) {
            warn!("there's no telling what's dragged: {e}");
        }
    }

    /// It's dropped on the window.
    pub fn drop(self: Arc<Self>) {
        let take = move || {
            let files = match self.taken.load(Ordering::Relaxed) {
                true => self.files(),
                false => None,
            };
            let dropped = slint::invoke_from_event_loop(move || {
                files::take(Drag::Gone);
                if let Some(files) = files {
                    files::take(Drag::Dropped(files));
                }
            });
            if let Err(e) = dropped {
                debug!("koeyo is about to quit: {e}");
            }
        };
        if let Err(e) = thread::Builder::new().name("drop".into()).spawn(take) {
            warn!("what's dropped can't be read: {e}");
        }
    }

    fn files(&self) -> Option<Unread> {
        let way = self.way()?;
        let files = match &way {
            Way::Places => self.places().map(|places| files::open(&places)),
            Way::Key(kind) => self.unlock(kind).map(|places| files::open(&places)),
            Way::Content(kind, name) => self.content(kind, name),
        };
        // (What's open can be read whatever becomes of it.)
        self.offer.finish();
        Some(
            files.unwrap_or_else(|e| {
                vec![(String::new(), Err(format!("That can't be read: {e:#}.")))]
            }),
        )
    }

    fn content(&self, kind: &str, name: &str) -> Result<Unread> {
        let mut content = Vec::new();
        let from = self.offer.receive(kind)?;
        from.take(MAX_FILE + 1).read_to_end(&mut content)?;
        anyhow::ensure!(!content.is_empty(), "there's nothing in it");
        let content = match content.len() as u64 > MAX_FILE {
            true => Err(too_large(name)),
            false => Ok(Box::new(Cursor::new(content)) as _),
        };
        Ok(vec![(name.to_owned(), content)])
    }

    /// Has the desktop make the files available that a key is for.
    fn unlock(&self, kind: &str) -> Result<Vec<PathBuf>> {
        const NAME: &str = "org.freedesktop.portal.Documents";
        const PATH: &str = "/org/freedesktop/portal/documents";
        let mut key = String::new();
        self.offer
            .receive(kind)?
            .take(LIST)
            .read_to_string(&mut key)?;
        let options = std::collections::HashMap::<&str, Value>::new();
        let bus = Connection::session()?;
        let transfer = Some("org.freedesktop.portal.FileTransfer");
        let key = key.trim_end_matches('\0');
        let files = bus.call_method(Some(NAME), PATH, transfer, "RetrieveFiles", &(key, options));
        let files = files.context("the desktop doesn't hand it over")?;
        let files: Vec<String> = files.body().deserialize()?;
        Ok(files.into_iter().map(Into::into).collect())
    }
}

/// It left the window.
pub fn go() {
    let _ = slint::invoke_from_event_loop(|| {
        files::take(Drag::Gone);
    });
}

/// The ways that there may be files in what's offered as those kinds, the best first.
fn ways(kinds: &[String], is_sandboxed: bool) -> Vec<Way> {
    let has = |kind: &str| kinds.iter().any(|it| it == kind);
    let mut ways = Vec::new();
    // (In a sandbox, koeyo wouldn't find them where they are.)
    let key = KEYS.into_iter().find(|kind| is_sandboxed && has(kind));
    ways.extend(key.map(Way::Key));
    ways.extend(has(PLACES).then_some(Way::Places));
    ways.extend(kinds.iter().find_map(|kind| {
        let name = kind.strip_prefix(INSIDE)?;
        Some(Way::Content(kind.clone(), named(name)))
    }));
    ways.extend(
        PICTURES.iter().find_map(|(kind, name)| {
            has(kind).then(|| Way::Content((*kind).into(), (*name).into()))
        }),
    );
    ways
}

/// A name that's between quotes, where some characters have a backslash before them. (Nobody knows
/// what's before the last slash.)
fn named(quoted: &str) -> String {
    let inside = quoted.strip_prefix('"').unwrap_or(quoted);
    let inside = inside.strip_suffix('"').unwrap_or(inside);
    let mut name = String::new();
    let mut letters = inside.chars();
    while let Some(letter) = letters.next() {
        name.extend(match letter {
            '\\' => letters.next(),
            other => Some(other),
        });
    }
    let name = name.rsplit('/').next().unwrap_or_default();
    match name {
        "" => "file".into(),
        name => name.into(),
    }
}

/// The files in a list of places.
fn paths(list: &str) -> Vec<PathBuf> {
    let lines = list.lines().map(str::trim);
    lines
        .filter(|line| !line.starts_with('#'))
        .filter_map(path)
        .collect()
}

fn path(place: &str) -> Option<PathBuf> {
    // (The computer that it's on may come first: this one.)
    let rest = place.strip_prefix("file://")?;
    let escaped = &rest.as_bytes()[rest.find('/')?..];
    let mut path = Vec::with_capacity(escaped.len());
    let mut at = 0;
    while let Some(&byte) = escaped.get(at) {
        let hex = |i: usize| char::from(*escaped.get(at + i)?).to_digit(16);
        match (byte, hex(1).zip(hex(2))) {
            (b'%', Some((high, low))) => {
                path.push((high * 16 + low) as u8);
                at += 3;
            }
            _ => {
                path.push(byte);
                at += 1;
            }
        }
    }
    Some(OsString::from_vec(path).into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn places_are_files_unless_they_are_websites() {
        let list = "# dragged\r\nfile:///home/zoe/a%20b%c3%a9.png\r\nhttps://koeyo.example/a.png\r\n\
                    file://zoes-pc/tmp/100%\r\n";
        let expected = ["/home/zoe/a bé.png", "/tmp/100%"];
        assert_eq!(paths(list), expected.map(PathBuf::from));
        assert_eq!(paths("file:nothing\n"), Vec::<PathBuf>::new());
    }

    #[test]
    fn names_come_out_as_they_were() {
        assert_eq!(named(r#""my \"cat\".png""#), r#"my "cat".png"#);
        assert_eq!(named(r#""../../.bashrc""#), ".bashrc");
        assert_eq!(named(r#""""#), "file");
    }

    #[test]
    fn a_sandbox_asks_for_a_key() {
        let kinds = ["text/uri-list", KEYS[0], "text/plain"].map(String::from);
        assert_eq!(ways(&kinds, true), [Way::Key(KEYS[0]), Way::Places]);
        assert_eq!(ways(&kinds, false), [Way::Places]);
        assert_eq!(ways(&["text/plain".into()], false), []);
    }

    /// A program that has all of these.
    struct Program(Vec<String>, Vec<&'static [u8]>);

    impl Offer for Program {
        fn kinds(&self) -> &[String] {
            &self.0
        }

        fn receive(&self, kind: &str) -> Result<PipeReader> {
            let at = self.0.iter().position(|it| it == kind);
            let (from, mut to) = std::io::pipe()?;
            to.write_all(self.1[at.context("it wasn't offered")?])?;
            Ok(from)
        }

        fn answer(&self, _: Option<&str>) {}

        fn finish(&self) {}
    }

    fn read(offered: &[(&str, &'static [u8])]) -> Option<files::Read> {
        let (kinds, contents) = offered
            .iter()
            .map(|(kind, it)| (kind.to_string(), *it))
            .unzip();
        Dragged::new(Program(kinds, contents))
            .files()
            .map(files::read)
    }

    #[test]
    fn pictures_of_websites_are_taken_as_they_are() {
        let chrome: &[(&str, &[u8])] = &[
            ("text/uri-list", b"https://koeyo.example/cat.png"),
            ("text/html", b"<img>"),
            (r#"application/octet-stream;name="cat.png""#, b"a cat"),
        ];
        let cat = (String::from("cat.png"), Ok(b"a cat".to_vec()));
        assert_eq!(read(chrome), Some(vec![cat]));
        let nameless = read(&[("image/png", b"a dog")]);
        assert_eq!(nameless.unwrap()[0].0, "picture.png");
        // A link isn't a file.
        assert_eq!(read(&chrome[..2]), None);
    }

    #[test]
    fn files_are_read_where_they_are() {
        let file = std::env::temp_dir().join("koeyo dragged.txt");
        std::fs::write(&file, "dragged").unwrap();
        let place = format!("file://{}\r\n", file.display()).replace(' ', "%20");
        let place: &'static [u8] = Box::leak(place.into_bytes().into_boxed_slice());
        // (Where it is says more than what it looks like.)
        let files = read(&[("image/png", b"an icon"), ("text/uri-list", place)]);
        let expected = (String::from("koeyo dragged.txt"), Ok(b"dragged".to_vec()));
        assert_eq!(files, Some(vec![expected]));
        std::fs::remove_file(file).unwrap();
    }
}
