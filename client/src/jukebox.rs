//! Beside the music channel: what the bot plays, and Spotify to look for more, with pages to
//! go back and forth between.

use crate::{
    TuneRow, Tunes,
    pictures::{COVER, Pictures},
};
use koeyo_common::proto::{ChannelId, Music, MusicKind, Queue, ToServer, UserId};
use slint::{Model, ModelRc, VecModel};
use std::{
    collections::HashMap,
    rc::Rc,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq)]
pub enum Page {
    Queue,
    Found(String),
    Opened(String),
}

/// Whether the user may move about in what plays, and if not, why.
#[derive(Default)]
pub struct Seeking {
    pub can: bool,
    pub tip: String,
}

pub struct Jukebox {
    queue: Option<Queue>,
    /// When the queue came, which is when it had played that long.
    since: Instant,
    /// What's next, as it shows. (It stays the same model, for a song to be dragged in it.)
    rows: Rc<VecModel<TuneRow>>,
    /// How often other songs were next, or in another order.
    changes: i32,
    pages: Vec<Page>,
    at: usize,
    found: HashMap<String, Result<Vec<Music>, String>>,
    opened: HashMap<String, Result<(Music, Vec<Music>), String>>,
}

impl Default for Jukebox {
    fn default() -> Self {
        Self {
            queue: None,
            since: Instant::now(),
            rows: Rc::default(),
            changes: 0,
            pages: vec![Page::Queue],
            at: 0,
            found: HashMap::new(),
            opened: HashMap::new(),
        }
    }
}

impl Jukebox {
    pub fn new(queue: Option<Queue>) -> Self {
        Self {
            queue,
            ..Self::default()
        }
    }

    /// What's next, which stays up to date.
    pub fn rows(&self) -> ModelRc<TuneRow> {
        ModelRc::from(self.rows.clone())
    }

    pub fn page(&self) -> &Page {
        &self.pages[self.at]
    }

    /// The server says what plays now.
    pub fn set_queue(&mut self, queue: Queue) {
        let before = self.queue.iter().flat_map(|q| &q.next).map(|m| &m.uri);
        if !before.eq(queue.next.iter().map(|m| &m.uri)) {
            self.changes = self.changes.wrapping_add(1);
        }
        self.queue = Some(queue);
        self.since = Instant::now();
    }

    /// Who queued what plays.
    pub fn by(&self) -> Option<UserId> {
        self.queue.as_ref().filter(|q| q.playing.is_some())?.by
    }

    /// The user clicked so far along what plays: it shows there at once, and stays there until
    /// the server says it plays from there. Returns where that is, in milliseconds.
    pub fn seek(&mut self, fraction: f32) -> Option<u32> {
        let queue = self.queue.as_mut()?;
        let length = queue.playing.as_ref()?.length_ms;
        // (Not quite at the end, which would be no song.)
        let to = (fraction.clamp(0.0, 1.0) as f64 * length as f64) as u64;
        let to = to.min(length.saturating_sub(1000));
        (queue.played_ms, queue.loading, self.since) = (to, true, Instant::now());
        u32::try_from(to).ok()
    }

    /// Where the bot plays, if it does.
    pub fn channel(&self) -> Option<ChannelId> {
        self.queue.as_ref()?.channel
    }

    /// What plays, as a few words.
    pub fn playing(&self) -> Option<&Music> {
        self.queue.as_ref()?.playing.as_ref()
    }

    fn go(&mut self, page: Page) {
        if *self.page() == page {
            return;
        }
        // Looking for something else as it's typed doesn't make pages of every word.
        let replaces = matches!((self.page(), &page), (Page::Found(_), Page::Found(_)));
        self.pages.truncate(self.at + 1);
        if replaces {
            self.pages[self.at] = page;
        } else {
            self.pages.push(page);
            self.at += 1;
        }
    }

    /// Looks for that: what to ask the server, unless it's known.
    pub fn search(&mut self, words: &str) -> Option<ToServer> {
        let words = words.trim();
        if words.is_empty() {
            self.home();
            return None;
        }
        self.go(Page::Found(words.to_owned()));
        self.ask()
    }

    /// Opens an album, a playlist or an artist.
    pub fn open(&mut self, uri: &str) -> Option<ToServer> {
        self.go(Page::Opened(uri.to_owned()));
        self.ask()
    }

    pub fn home(&mut self) {
        self.go(Page::Queue);
    }

    pub fn back(&mut self) -> Option<ToServer> {
        self.at = self.at.saturating_sub(1);
        self.ask()
    }

    pub fn forward(&mut self) -> Option<ToServer> {
        self.at = (self.at + 1).min(self.pages.len() - 1);
        self.ask()
    }

    /// What the page needs from the server, if it isn't known (or went wrong before).
    fn ask(&self) -> Option<ToServer> {
        match self.page() {
            Page::Queue => None,
            Page::Found(words) => match self.found.get(words) {
                Some(Ok(_)) => None,
                _ => Some(ToServer::Search(words.clone())),
            },
            Page::Opened(uri) => match self.opened.get(uri) {
                Some(Ok(_)) => None,
                _ => Some(ToServer::Browse(uri.clone())),
            },
        }
    }

    /// The words that the search shows, if it does.
    pub fn words(&self) -> &str {
        match self.page() {
            Page::Found(words) => words,
            _ => "",
        }
    }

    pub fn found(&mut self, words: String, found: Result<Vec<Music>, String>) {
        self.found.insert(words, found);
    }

    pub fn browsed(&mut self, uri: String, found: Result<(Music, Vec<Music>), String>) {
        self.opened.insert(uri, found);
    }

    /// Shows all of it.
    pub fn show(&self, tunes: &Tunes, pictures: &mut Pictures, now: Instant, seeking: &Seeking) {
        self.show_playing(tunes, pictures, now, seeking);
        let row =
            |music: &Music, index: i32, pictures: &mut Pictures| tune_row(music, index, pictures);
        let (page, mut rows, mut opened, mut busy, mut note) =
            (0, Vec::new(), TuneRow::default(), false, String::new());
        let page = match self.page() {
            Page::Queue => {
                let next = self.queue.iter().flat_map(|q| &q.next).enumerate();
                let next: Vec<_> = next.map(|(i, m)| row(m, i as i32, pictures)).collect();
                for (i, row) in next.iter().enumerate() {
                    match self.rows.row_data(i) {
                        Some(before) if before == *row => {}
                        Some(_) => self.rows.set_row_data(i, row.clone()),
                        None => self.rows.push(row.clone()),
                    }
                }
                while self.rows.row_count() > next.len() {
                    self.rows.remove(next.len());
                }
                page
            }
            Page::Found(words) => {
                match self.found.get(words) {
                    Some(Ok(found)) => {
                        for (kind, heading) in [
                            (MusicKind::Song, "SONGS"),
                            (MusicKind::Artist, "ARTISTS"),
                            (MusicKind::Album, "ALBUMS"),
                            (MusicKind::Playlist, "PLAYLISTS"),
                        ] {
                            let these: Vec<_> = found.iter().filter(|m| m.kind == kind).collect();
                            if these.is_empty() {
                                continue;
                            }
                            rows.push(TuneRow {
                                heading: heading.into(),
                                index: -1,
                                ..Default::default()
                            });
                            rows.extend(these.into_iter().map(|m| row(m, -1, pictures)));
                        }
                    }
                    Some(Err(why)) => note = why.clone(),
                    None => busy = true,
                }
                1
            }
            Page::Opened(uri) => {
                match self.opened.get(uri) {
                    Some(Ok((music, within))) => {
                        opened = row(music, -1, pictures);
                        if music.kind == MusicKind::Artist && !within.is_empty() {
                            rows.push(TuneRow {
                                heading: "ALBUMS".into(),
                                index: -1,
                                ..Default::default()
                            });
                        }
                        rows.extend(within.iter().map(|m| row(m, -1, pictures)));
                    }
                    Some(Err(why)) => note = why.clone(),
                    None => busy = true,
                }
                2
            }
        };
        tunes.set_page(page);
        tunes.set_rows(ModelRc::new(VecModel::from(rows)));
        tunes.set_changes(self.changes);
        tunes.set_opened(opened);
        tunes.set_busy(busy);
        tunes.set_note(note.into());
        tunes.set_can_back(self.at > 0);
        tunes.set_can_forward(self.at + 1 < self.pages.len());
    }

    /// Shows what plays, and how far it is: every second, while it plays.
    pub fn show_playing(
        &self,
        tunes: &Tunes,
        pictures: &mut Pictures,
        now: Instant,
        seeking: &Seeking,
    ) {
        let queue = self.queue.as_ref();
        let playing = queue.and_then(|q| q.playing.as_ref());
        tunes.set_has_playing(playing.is_some());
        tunes.set_can_seek(seeking.can);
        tunes.set_seek_tip(seeking.tip.as_str().into());
        if let (Some(queue), Some(playing)) = (queue, playing) {
            // (It doesn't go on while it loads.)
            let elapsed = match queue.paused || queue.loading {
                true => Duration::ZERO,
                false => now.saturating_duration_since(self.since),
            };
            tunes.set_length_s(playing.length_ms as f32 / 1000.0);
            let played = (Duration::from_millis(queue.played_ms) + elapsed)
                .min(Duration::from_millis(playing.length_ms.max(1)));
            tunes.set_playing(tune_row(playing, -1, pictures));
            tunes.set_paused(queue.paused);
            tunes.set_played(minutes(played).into());
            tunes.set_length(minutes(Duration::from_millis(playing.length_ms)).into());
            tunes.set_progress(match playing.length_ms {
                0 => 0.0,
                length => played.as_millis() as f32 / length as f32,
            });
        }
        let (count, more) = queue.map_or((0, 0), |q| (q.next.len(), q.more));
        let total: u64 = queue.map_or(0, |q| q.next.iter().map(|m| m.length_ms).sum());
        tunes.set_summary(summary(count + more, total, more > 0).into());
    }

    /// Whether something plays that isn't paused, so how far it is changes every second.
    pub fn is_playing(&self) -> bool {
        self.queue
            .as_ref()
            .is_some_and(|q| q.playing.is_some() && !q.paused)
    }
}

fn tune_row(music: &Music, index: i32, pictures: &mut Pictures) -> TuneRow {
    TuneRow {
        heading: "".into(),
        uri: music.uri.as_str().into(),
        kind: match music.kind {
            MusicKind::Song => 0,
            MusicKind::Album => 1,
            MusicKind::Playlist => 2,
            MusicKind::Artist => 3,
        },
        title: music.title.as_str().into(),
        about: music.about.as_str().into(),
        length: match music.length_ms {
            0 => "".into(),
            ms => minutes(Duration::from_millis(ms)).into(),
        },
        picture: pictures.image(music.picture, COVER),
        index,
    }
}

/// How long, as `3:07`.
pub fn minutes(time: Duration) -> String {
    let seconds = time.as_secs();
    match seconds / 3600 {
        0 => format!("{}:{:02}", seconds / 60, seconds % 60),
        hours => format!("{hours}:{:02}:{:02}", seconds / 60 % 60, seconds % 60),
    }
}

/// What's next, as a few words.
fn summary(count: usize, total_ms: u64, more: bool) -> String {
    match count {
        0 => String::new(),
        1 => format!("1 song · {}", minutes(Duration::from_millis(total_ms))),
        _ if more => format!("{count} songs"),
        _ => format!(
            "{count} songs · {}",
            minutes(Duration::from_millis(total_ms))
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_go_back_and_forth() {
        let mut jukebox = Jukebox::default();
        assert_eq!(
            jukebox.search("daft"),
            Some(ToServer::Search("daft".into()))
        );
        // Typing on doesn't make a page of every word.
        assert_eq!(
            jukebox.search("daft punk"),
            Some(ToServer::Search("daft punk".into()))
        );
        jukebox.found("daft punk".into(), Ok(Vec::new()));
        assert_eq!(
            jukebox.open("spotify:artist:1"),
            Some(ToServer::Browse("spotify:artist:1".into()))
        );
        jukebox.browsed(
            "spotify:artist:1".into(),
            Err("Spotify doesn't answer.".into()),
        );
        assert_eq!(jukebox.back(), None, "what was found is known");
        assert_eq!(jukebox.words(), "daft punk");
        assert_eq!(jukebox.back(), None);
        assert_eq!(*jukebox.page(), Page::Queue);
        assert_eq!(jukebox.back(), None);
        assert_eq!(jukebox.forward(), None);
        // What went wrong is tried again.
        assert_eq!(
            jukebox.forward(),
            Some(ToServer::Browse("spotify:artist:1".into()))
        );
        assert_eq!(
            jukebox.forward(),
            Some(ToServer::Browse("spotify:artist:1".into()))
        );
        jukebox.home();
        assert_eq!(*jukebox.page(), Page::Queue);
        assert_eq!(jukebox.forward(), None, "going home ends what was ahead");
    }

    #[test]
    fn a_click_along_the_song_shows_at_once() {
        let mut jukebox = Jukebox::default();
        assert_eq!(jukebox.seek(0.5), None);
        let song = Music {
            uri: "spotify:track:x".into(),
            kind: MusicKind::Song,
            title: "x".into(),
            about: String::new(),
            length_ms: 200_000,
            picture: None,
        };
        jukebox.set_queue(Queue {
            playing: Some(song),
            played_ms: 5_000,
            by: Some(UserId(3)),
            ..Queue::default()
        });
        assert_eq!(jukebox.by(), Some(UserId(3)));
        assert_eq!(jukebox.seek(0.25), Some(50_000));
        // (Not at the very end.)
        assert_eq!(jukebox.seek(1.5), Some(199_000));
        let queue = jukebox.queue.as_ref().unwrap();
        assert!(queue.loading && queue.played_ms == 199_000);
    }

    #[test]
    fn it_is_known_when_other_songs_are_next() {
        let songs = |uris: &[&str]| {
            let song = |uri: &&str| Music {
                uri: (*uri).into(),
                kind: MusicKind::Song,
                title: (*uri).into(),
                about: String::new(),
                length_ms: 1000,
                picture: None,
            };
            uris.iter().map(song).collect::<Vec<_>>()
        };
        let mut jukebox = Jukebox::default();
        let mut changes = |next: &[&str], paused| {
            jukebox.set_queue(Queue {
                next: songs(next),
                paused,
                ..Queue::default()
            });
            jukebox.changes
        };
        assert_eq!(changes(&[], false), 0);
        assert_eq!(changes(&["a", "b"], false), 1);
        assert_eq!(changes(&["a", "b"], true), 1, "only paused");
        assert_eq!(changes(&["b", "a"], true), 2);
        assert_eq!(changes(&["b"], true), 3);
    }

    #[test]
    fn times_read_well() {
        assert_eq!(minutes(Duration::from_secs(210)), "3:30");
        assert_eq!(minutes(Duration::from_secs(3725)), "1:02:05");
        assert_eq!(summary(0, 0, false), "");
        assert_eq!(summary(1, 61_000, false), "1 song · 1:01");
        assert_eq!(summary(60, 0, true), "60 songs");
    }
}
