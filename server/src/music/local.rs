//! Songs from files on the server, as kun-bot plays them: `./name` is one, found by its name
//! anywhere in the media folder (or by its path there), and `/folder` is all of a folder's.

use super::{
    Covers, Finding, Found, Library, Looking, Song, Sorry,
    tape::{RATE, Sample, Tape},
};
use koeyo_common::proto::{Music, PictureId};
use std::{
    ffi::OsStr,
    fs,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use symphonia::core::{
    audio::SampleBuffer,
    codecs::DecoderOptions,
    formats::{FormatOptions, SeekMode, SeekTo},
    io::MediaSourceStream,
    meta::{MetadataOptions, StandardTagKey},
    probe::Hint,
};

/// How deep the search for a file goes.
const DEEPEST: usize = 8;

/// Files that are songs.
const SONGS: [&str; 10] = [
    "mp3", "flac", "wav", "ogg", "oga", "opus", "mka", "mkv", "webm", "m4a",
];

/// Pictures beside them, which are their covers.
const COVERS: [&str; 4] = ["jpg", "jpeg", "png", "webp"];

/// What a message wraps names in: quotes, or code.
const WRAPPERS: [char; 5] = ['<', '>', '"', '\'', '`'];

/// Songs from a folder, and from another library for anything else.
pub struct Local {
    root: PathBuf,
    other: Arc<dyn Library>,
}

impl Local {
    pub fn new(root: PathBuf, other: Arc<dyn Library>) -> Self {
        Self { root, other }
    }
}

/// What a query names on disk.
#[derive(Debug, PartialEq)]
enum Query<'a> {
    File(&'a str),
    Folder(&'a str),
}

fn query(what: &str) -> Option<Query<'_>> {
    let what = what.trim().trim_matches(WRAPPERS);
    match what.strip_prefix("./") {
        Some(name) => Some(Query::File(name)),
        None => what.strip_prefix('/').map(Query::Folder),
    }
}

impl Library for Local {
    fn find<'a>(&'a self, what: &'a str) -> Finding<'a> {
        let Some(query) = query(what) else {
            return self.other.find(what);
        };
        let root = self.root.clone();
        let query = match query {
            Query::File(name) => Ok(name.to_owned()),
            Query::Folder(path) => Err(path.to_owned()),
        };
        Box::pin(async move {
            let found = tokio::task::spawn_blocking(move || match query {
                Ok(name) => file(&root, &name),
                Err(path) => folder(&root, &path),
            });
            found
                .await
                .map_err(|_| Sorry("Something went wrong.".into()))?
        })
    }

    fn load(&self, song: &Song, from: Duration) -> Tape {
        let Some(path) = song.id.strip_prefix("file:") else {
            return self.other.load(song, from);
        };
        let tape = Tape::new();
        let (path, writing) = (self.root.join(path), tape.clone());
        std::thread::spawn(move || {
            if let Err(e) = decode(&path, &writing, from) {
                tracing::warn!("can't play {}: {e}", path.display());
            }
            writing.end();
        });
        tape
    }

    fn search<'a>(&'a self, words: &'a str, covers: &'a Covers) -> Looking<'a, Vec<Music>> {
        self.other.search(words, covers)
    }

    fn browse<'a>(&'a self, uri: &'a str, covers: &'a Covers) -> Looking<'a, (Music, Vec<Music>)> {
        self.other.browse(uri, covers)
    }

    fn cover<'a>(&'a self, song: &'a Song, covers: &'a Covers) -> Looking<'a, PictureId> {
        if !song.id.starts_with("file:") {
            return self.other.cover(song, covers);
        }
        Box::pin(async move {
            let none = || Sorry(String::new());
            let cover = song.cover.as_deref().ok_or_else(none)?;
            if let Some(known) = covers.known(cover) {
                return Ok(known);
            }
            let content = tokio::fs::read(self.root.join(cover))
                .await
                .map_err(|_| none())?;
            covers.keep_from(cover, content).ok_or_else(none)
        })
    }

    fn list<'a>(&'a self, folder: &'a str) -> Looking<'a, (String, Vec<String>)> {
        let (root, folder) = (
            self.root.clone(),
            folder
                .trim()
                .trim_matches(WRAPPERS)
                .trim_matches('/')
                .to_owned(),
        );
        Box::pin(async move {
            let listed = tokio::task::spawn_blocking(move || {
                let dir = within(&root, &parts(&folder)?).filter(|dir| dir.is_dir());
                let dir = dir.ok_or_else(|| Sorry("No folder by that name.".into()))?;
                let names = songs_in(&dir)
                    .iter()
                    .filter_map(|song| Some(song.file_name()?.to_str()?.to_owned()))
                    .collect();
                Ok((name_of(&dir), names))
            });
            listed
                .await
                .map_err(|_| Sorry("Something went wrong.".into()))?
        })
    }
}

/// The parts of a name, none of which leaves the folder.
fn parts(name: &str) -> Result<Vec<&str>, Sorry> {
    let parts: Vec<&str> = name
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .collect();
    let fine = |part: &&str| {
        !matches!(*part, "." | "..")
            && Path::new(part)
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
    };
    match parts.iter().all(fine) {
        true => Ok(parts),
        false => Err(Sorry("That isn't a name I know.".into())),
    }
}

/// What's at these parts in `root`, if anything is.
fn within(root: &Path, parts: &[&str]) -> Option<PathBuf> {
    let path = parts
        .iter()
        .fold(root.to_path_buf(), |path, part| path.join(part));
    path.exists().then_some(path)
}

fn file(root: &Path, name: &str) -> Result<Found, Sorry> {
    let parts = parts(name)?;
    let Some((last, dirs)) = parts.split_last() else {
        return Err(Sorry("Name a file after `./`.".into()));
    };
    let path = match dirs.is_empty() {
        // A name alone is looked for everywhere: all of it, then without what it ends with.
        true => search(root, last, 0, Path::file_name)
            .or_else(|| search(root, last, 0, Path::file_stem)),
        false => within(root, &parts)
            .filter(|path| is_song(path))
            .or_else(|| {
                let dir = within(root, dirs)?;
                songs_in(&dir)
                    .into_iter()
                    .find(|song| song.file_stem() == Some(OsStr::new(last)))
            }),
    };
    let path =
        path.ok_or_else(|| Sorry(format!("No file named '{}' was found.", super::plain(name))))?;
    let cover = path.parent().and_then(cover_in);
    let song = song(root, &path, cover).ok_or_else(|| Sorry("I can't play that file.".into()))?;
    Ok(Found {
        songs: vec![song],
        title: None,
    })
}

fn folder(root: &Path, path: &str) -> Result<Found, Sorry> {
    let dir = within(root, &parts(path)?).filter(|dir| dir.is_dir());
    let dir = dir.ok_or_else(|| {
        Sorry(format!(
            "No folder named '{}' was found.",
            super::plain(path)
        ))
    })?;
    let cover = cover_in(&dir);
    let mut songs: Vec<(Option<u32>, Song)> = songs_in(&dir)
        .iter()
        .filter_map(|file| Some((track_number(file), song(root, file, cover.clone())?)))
        .collect();
    if songs.is_empty() {
        return Err(Sorry(format!(
            "'{}' has no songs in it.",
            super::plain(&name_of(&dir))
        )));
    }
    // As the album goes, if it says.
    songs.sort_by(|(a, x), (b, y)| {
        a.unwrap_or(u32::MAX)
            .cmp(&b.unwrap_or(u32::MAX))
            .then(x.id.cmp(&y.id))
    });
    Ok(Found {
        songs: songs.into_iter().map(|(_, song)| song).collect(),
        title: Some(name_of(&dir)),
    })
}

/// A file named so, in `dir` or below it.
fn search(
    dir: &Path,
    name: &str,
    depth: usize,
    part: fn(&Path) -> Option<&OsStr>,
) -> Option<PathBuf> {
    let songs = songs_in(dir);
    let named = |song: &&PathBuf| {
        part(song)
            .and_then(OsStr::to_str)
            .is_some_and(|it| it.eq_ignore_ascii_case(name))
    };
    if let Some(song) = songs.iter().find(named) {
        return Some(song.clone());
    }
    if depth >= DEEPEST {
        return None;
    }
    let mut dirs: Vec<PathBuf> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs.iter()
        .find_map(|dir| search(dir, name, depth + 1, part))
}

fn songs_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut songs: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|p| is_song(p))
        .collect();
    songs.sort();
    songs
}

fn is_song(path: &Path) -> bool {
    path.is_file() && has_extension(path, &SONGS)
}

fn has_extension(path: &Path, these: &[&str]) -> bool {
    let extension = path.extension().and_then(OsStr::to_str).unwrap_or_default();
    these.iter().any(|it| it.eq_ignore_ascii_case(extension))
}

/// The smallest picture in a folder.
fn cover_in(dir: &Path) -> Option<PathBuf> {
    let pictures = fs::read_dir(dir).ok()?.flatten().map(|entry| entry.path());
    let pictures = pictures.filter(|p| p.is_file() && has_extension(p, &COVERS));
    pictures.min_by_key(|p| p.metadata().map_or(u64::MAX, |m| m.len()))
}

fn name_of(dir: &Path) -> String {
    dir.file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("media")
        .to_owned()
}

/// What a file is: what its tags say, or else its name.
fn song(root: &Path, path: &Path, cover: Option<PathBuf>) -> Option<Song> {
    let relative = |path: &Path| Some(path.strip_prefix(root).ok()?.to_str()?.replace('\\', "/"));
    let (title, artist, length) = tags(path).unwrap_or_default();
    let title = title.or_else(|| Some(path.file_stem()?.to_str()?.to_owned()))?;
    Some(Song {
        id: format!("file:{}", relative(path)?),
        title,
        artist,
        length,
        link: None,
        cover: cover.as_deref().and_then(relative),
    })
}

/// A file's title, artist and length, as far as it tells.
fn tags(path: &Path) -> Option<(Option<String>, Option<String>, Duration)> {
    let mut probed = probe(path)?;
    let track = probed.format.default_track()?;
    let params = &track.codec_params;
    let length = match (params.n_frames, params.sample_rate) {
        (Some(frames), Some(rate)) if rate > 0 => {
            Duration::from_secs_f64(frames as f64 / rate as f64)
        }
        _ => Duration::ZERO,
    };
    let (mut title, mut artist) = (None, None);
    let mut read = |tags: &[symphonia::core::meta::Tag]| {
        for tag in tags {
            match tag.std_key {
                Some(StandardTagKey::TrackTitle) => title = Some(tag.value.to_string()),
                Some(StandardTagKey::Artist) => artist = Some(tag.value.to_string()),
                _ => {}
            }
        }
    };
    if let Some(revision) = probed.format.metadata().current() {
        read(revision.tags());
    }
    if let Some(mut metadata) = probed.metadata.get()
        && let Some(revision) = metadata.skip_to_latest()
    {
        read(revision.tags());
    }
    let clean = |text: Option<String>| text.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty());
    Some((clean(title), clean(artist), length))
}

fn track_number(path: &Path) -> Option<u32> {
    let mut probed = probe(path)?;
    let revision = probed
        .format
        .metadata()
        .current()
        .cloned()
        .or_else(|| probed.metadata.get()?.skip_to_latest().cloned())?;
    let number = revision
        .tags()
        .iter()
        .find(|tag| tag.std_key == Some(StandardTagKey::TrackNumber))?;
    number
        .value
        .to_string()
        .split('/')
        .next()?
        .trim()
        .parse()
        .ok()
}

fn probe(path: &Path) -> Option<symphonia::core::probe::ProbeResult> {
    let file = fs::File::open(path).ok()?;
    let stream = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(extension) = path.extension().and_then(OsStr::to_str) {
        hint.with_extension(extension);
    }
    let options = (FormatOptions::default(), MetadataOptions::default());
    symphonia::default::get_probe()
        .format(&hint, stream, &options.0, &options.1)
        .ok()
}

/// Plays a file onto the tape, at its pace, until it ends or nobody listens.
fn decode(path: &Path, tape: &Tape, from: Duration) -> anyhow::Result<()> {
    let mut probed = probe(path).ok_or_else(|| anyhow::anyhow!("it's no song"))?;
    let track = probed
        .format
        .default_track()
        .ok_or_else(|| anyhow::anyhow!("it has no sound"))?;
    let (id, params) = (track.id, track.codec_params.clone());
    let mut decoder = symphonia::default::get_codecs().make(&params, &DecoderOptions::default())?;
    // Frames to leave out: from where it could go to, to where it was to go.
    let mut early = 0;
    if !from.is_zero() {
        let time = from.as_secs_f64().into();
        let to = probed.format.seek(
            SeekMode::Accurate,
            SeekTo::Time {
                time,
                track_id: Some(id),
            },
        )?;
        if let (Some(base), Some(rate)) = (params.time_base, params.sample_rate) {
            let off = base.calc_time(to.required_ts.saturating_sub(to.actual_ts));
            early = ((off.seconds as f64 + off.frac) * rate as f64) as usize;
        }
    }
    let mut resampler: Option<Linear> = None;
    let mut buffer: Option<SampleBuffer<f32>> = None;
    loop {
        let packet = match probed.format.next_packet() {
            Ok(packet) => packet,
            Err(symphonia::core::errors::Error::IoError(_)) => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        if packet.track_id() != id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(decoded) => decoded,
            // A bad packet is skipped.
            Err(symphonia::core::errors::Error::DecodeError(_)) => continue,
            Err(e) => return Err(e.into()),
        };
        let spec = *decoded.spec();
        let buffer = match &mut buffer {
            Some(buffer) if buffer.capacity() >= decoded.capacity() * spec.channels.count() => {
                buffer
            }
            _ => buffer.insert(SampleBuffer::new(decoded.capacity() as u64, spec)),
        };
        buffer.copy_interleaved_ref(decoded);
        let channels = spec.channels.count().max(1);
        let frames = buffer.samples().chunks_exact(channels);
        let left = early.min(frames.len());
        early -= left;
        let samples: Vec<Sample> = frames
            .skip(left)
            .map(|frame| [frame[0], *frame.get(1).unwrap_or(&frame[0])])
            .collect();
        let resampler = resampler.get_or_insert_with(|| Linear::new(spec.rate as usize));
        if !tape.write(&resampler.run(&samples)) {
            return Ok(());
        }
    }
}

/// From one rate to the tape's, by drawing straight lines between samples.
struct Linear {
    step: f64,
    at: f64,
    last: Sample,
}

impl Linear {
    fn new(rate: usize) -> Self {
        Self {
            step: rate as f64 / RATE as f64,
            at: 0.0,
            last: [0.0; 2],
        }
    }

    fn run(&mut self, samples: &[Sample]) -> Vec<Sample> {
        if (self.step - 1.0).abs() < f64::EPSILON {
            return samples.to_vec();
        }
        let mut out = Vec::with_capacity((samples.len() as f64 / self.step) as usize + 2);
        // `at` counts from the last sample of what came before.
        while self.at < samples.len() as f64 {
            let i = self.at.floor() as usize;
            let before = if i == 0 { self.last } else { samples[i - 1] };
            let after = samples[i];
            let t = (self.at - i as f64) as f32;
            out.push([
                before[0] + (after[0] - before[0]) * t,
                before[1] + (after[1] - before[1]) * t,
            ]);
            self.at += self.step;
        }
        self.at -= samples.len() as f64;
        if let Some(last) = samples.last() {
            self.last = *last;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_name_files_or_folders() {
        assert_eq!(
            query(" ./goon-fu-panda.mp3"),
            Some(Query::File("goon-fu-panda.mp3"))
        );
        assert_eq!(query("`/n2`"), Some(Query::Folder("n2")));
        assert_eq!(query("never gonna"), None);
        assert!(parts("../etc/passwd").is_err());
        assert!(parts("a/../../b").is_err());
        assert_eq!(parts("n2//n2-1").unwrap(), ["n2", "n2-1"]);
    }

    #[test]
    fn files_are_found_by_name_anywhere() {
        let root = std::env::temp_dir().join(format!("koeyo-local-{}", std::process::id()));
        let album = root.join("album");
        fs::create_dir_all(&album).unwrap();
        fs::write(root.join("top.mp3"), b"").unwrap();
        fs::write(album.join("02-two.flac"), b"").unwrap();
        fs::write(album.join("01-one.mp3"), b"").unwrap();
        fs::write(album.join("cover.jpg"), b"x").unwrap();
        fs::write(album.join("notes.txt"), b"").unwrap();
        assert_eq!(
            search(&root, "02-TWO", 0, Path::file_stem),
            Some(album.join("02-two.flac"))
        );
        assert_eq!(
            search(&root, "top.mp3", 0, Path::file_name),
            Some(root.join("top.mp3"))
        );
        assert_eq!(
            songs_in(&album),
            [album.join("01-one.mp3"), album.join("02-two.flac")]
        );
        assert_eq!(cover_in(&album), Some(album.join("cover.jpg")));
        let song = song(&root, &album.join("01-one.mp3"), cover_in(&album)).unwrap();
        assert_eq!(
            (song.id.as_str(), song.title.as_str(), song.cover.as_deref()),
            ("file:album/01-one.mp3", "01-one", Some("album/cover.jpg"))
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn files_play_at_the_tapes_rate() {
        // Half a second of a tone, at 48 kHz in mono, as a WAV file.
        let rate = 48_000u32;
        let samples: Vec<i16> = (0..rate / 2)
            .map(|i| ((i as f32 * 0.05).sin() * 10_000.0) as i16)
            .collect();
        let mut wav = Vec::new();
        let data = (samples.len() * 2) as u32;
        wav.extend(b"RIFF");
        wav.extend((36 + data).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(rate.to_le_bytes());
        wav.extend((rate * 2).to_le_bytes());
        wav.extend(2u16.to_le_bytes());
        wav.extend(16u16.to_le_bytes());
        wav.extend(b"data");
        wav.extend(data.to_le_bytes());
        samples.iter().for_each(|s| wav.extend(s.to_le_bytes()));
        let root = std::env::temp_dir().join(format!("koeyo-wav-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("tone.wav"), wav).unwrap();

        let found = file(&root, "tone").unwrap();
        let song = &found.songs[0];
        assert_eq!(
            (song.id.as_str(), song.title.as_str()),
            ("file:tone.wav", "tone")
        );
        assert_eq!(song.length, Duration::from_millis(500));
        let tape = Tape::new();
        decode(&root.join("tone.wav"), &tape, Duration::ZERO).unwrap();
        let mut out = vec![[0.0; 2]; RATE];
        let read = tape.read(&mut out);
        assert!((read as i64 - RATE as i64 / 2).abs() <= 2, "{read}");
        // Both sides, as loud as it was.
        let loudest = out[..read]
            .iter()
            .fold(0.0f32, |m, [l, r]| m.max(l.abs()).max(r.abs()));
        assert!((loudest - 10_000.0 / 32_768.0).abs() < 0.01, "{loudest}");
        // From further in, what's left.
        let tape = Tape::new();
        decode(&root.join("tone.wav"), &tape, Duration::from_millis(200)).unwrap();
        let read = tape.read(&mut out);
        assert!((read as i64 - RATE as i64 * 3 / 10).abs() <= 2, "{read}");
        assert!(out[..read].iter().all(|[l, r]| l == r));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn rates_are_changed_smoothly() {
        let mut twice = Linear::new(RATE * 2);
        let ramp: Vec<Sample> = (0..100).map(|i| [i as f32, -(i as f32)]).collect();
        let out = twice.run(&ramp);
        assert_eq!(out.len(), 50);
        // (One sample behind: the first step is from the one before.)
        assert!(
            out[1..]
                .windows(2)
                .all(|w| (w[1][0] - w[0][0] - 2.0).abs() < 1e-4)
        );
        assert_eq!(Linear::new(RATE).run(&ramp), ramp);
    }
}
