//! What the bot plays: the queue, and the music, 10 ms after 10 ms.

use super::{
    Library, Song,
    resample::{IN, OUT, Resampler},
    tape::{RATE, Sample, Tape},
};
use koeyo_common::{
    proto::UserId,
    sound::{CHANNELS, Packet, Recorder},
};
use rand::seq::SliceRandom;
use std::{collections::VecDeque, time::Duration};

/// Bits per second. What comes from Spotify was made smaller once already, and holds up better
/// the second time with more room.
const BITRATE: u32 = 192_000;

/// How loud songs are at most: they're far louder than voices.
const LOUDNESS: f32 = 0.5;

/// How long fading takes, in frames: out, or back in after a pause...
const FADE: f32 = 75.0;
/// ...and in at the start of a song...
const FADE_IN: f32 = 150.0;
/// ...and out and in again when it's moved about in: quickly, not to click.
const SEEK_FADE: f32 = 5.0;
const SEEK_FADE_IN: f32 = 20.0;

/// Silence between two songs, in frames. The next one loads meanwhile.
const GAP: u32 = 150;

/// How much has to be loaded before a song plays, or goes on after it ran dry: half a second.
/// Otherwise a slow download would be heard as many short gaps instead of one.
const PRIMED: usize = RATE / 2;

/// How long, in frames, a song may take to start, and to go on once it ran dry...
const LOAD_FOR: u32 = 30 * 100;
const DRY_FOR: u32 = 20 * 100;

/// ...and how many songs in a row may fail before it stops trying.
const MOST_FAILURES: u32 = 3;

/// A song in the queue.
struct Entry {
    song: Song,
    /// Once it loads.
    tape: Option<Tape>,
    /// Whether anything of it was played.
    heard: bool,
    /// How much of it was, in samples.
    played: u64,
    /// Where it loads from.
    from: Duration,
    /// Who queued it.
    by: Option<UserId>,
}

impl Drop for Entry {
    fn drop(&mut self) {
        if let Some(tape) = &self.tape {
            tape.close();
        }
    }
}

/// What happened while playing.
#[derive(Debug, PartialEq)]
pub enum Event {
    /// A song couldn't be played.
    Failed(Song),
    /// So many in a row couldn't that it's paused.
    GaveUp,
    /// It faded out, and is to leave.
    Left,
}

pub struct Deck {
    queue: VecDeque<Entry>,
    paused: bool,
    /// Songs to skip, once the one that plays has faded out.
    skips: usize,
    /// Where what plays is to play from, once it has faded out.
    seeking: Option<Duration>,
    leaving: bool,
    /// How loud it is, from 0 to 1, as one hears it, and how fast that rises.
    level: f32,
    rise: f32,
    /// Frames of silence before the next song.
    gap: u32,
    /// Whether enough is loaded to play.
    primed: bool,
    /// Frames in a row in which nothing could be played that was to be.
    starved: u32,
    /// Songs in a row that couldn't be played.
    failures: u32,
    resampler: Resampler,
    recorder: Recorder,
}

/// How many songs were added, and where.
#[derive(Debug, PartialEq)]
pub struct Added {
    /// Where the first one is: 0 if it plays now.
    pub at: usize,
    /// How many there are after the last one.
    pub after: usize,
}

impl Deck {
    pub fn new() -> Self {
        Self {
            queue: VecDeque::new(),
            paused: false,
            skips: 0,
            seeking: None,
            leaving: false,
            level: 0.0,
            rise: 1.0 / FADE_IN,
            gap: 0,
            primed: false,
            starved: 0,
            failures: 0,
            resampler: Resampler::new(),
            recorder: Recorder::new(BITRATE),
        }
    }

    /// Adds songs at the end, or after the one that plays, as queued by someone.
    pub fn add(&mut self, songs: Vec<Song>, next: bool, by: Option<UserId>) -> Added {
        // (What's to be skipped plays no more.)
        let at = if next {
            (1 + self.skips).min(self.queue.len())
        } else {
            self.queue.len()
        };
        let count = songs.len();
        let entries = songs.into_iter().map(|song| Entry {
            song,
            tape: None,
            heard: false,
            played: 0,
            from: Duration::ZERO,
            by,
        });
        let later: Vec<_> = self.queue.drain(at..).collect();
        self.queue.extend(entries);
        self.queue.extend(later);
        let after = self.queue.len() - at - count;
        if at == 0 {
            self.start();
        }
        Added {
            at: at.saturating_sub(self.skips),
            after,
        }
    }

    /// What plays, and what's next.
    pub fn queue(&self) -> impl Iterator<Item = &Song> {
        self.queue.iter().skip(self.skips).map(|entry| &entry.song)
    }

    /// What plays: `None` if it's paused, or there's nothing.
    pub fn playing(&self) -> Option<&Song> {
        self.queue().next().filter(|_| !self.paused)
    }

    /// How much of what plays was played: as far as it's moved to, if it is.
    pub fn played(&self) -> Duration {
        if let Some(to) = self.seeking {
            return to;
        }
        let samples = self.queue.get(self.skips).map_or(0, |entry| entry.played);
        Duration::from_secs_f64(samples as f64 / RATE as f64)
    }

    /// Who queued what plays.
    pub fn by(&self) -> Option<UserId> {
        self.queue.get(self.skips).and_then(|entry| entry.by)
    }

    /// Whether what plays stays where it is for now, as it loads.
    pub fn is_loading(&self) -> bool {
        let waits = self.skips > 0 || self.seeking.is_some() || self.gap > 0 || !self.primed;
        self.queue.len() > self.skips && waits
    }

    /// Plays what plays from so far into it, once it has faded out. Returns what that is.
    pub fn seek(&mut self, to: Duration) -> Option<&Song> {
        let skips = self.skips;
        let entry = self.queue.get_mut(skips)?;
        if skips > 0 || entry.tape.is_none() {
            // It isn't heard yet: it loads from there.
            if let Some(tape) = entry.tape.take() {
                tape.close();
            }
            (entry.from, entry.played) = (to, samples(to));
        } else {
            self.seeking = Some(to);
        }
        Some(&self.queue[skips].song)
    }

    /// What plays plays from there now.
    fn moved(&mut self, to: Duration) {
        if let Some(entry) = self.queue.front_mut() {
            if let Some(tape) = entry.tape.take() {
                tape.close();
            }
            (entry.from, entry.played) = (to, samples(to));
        }
        self.start();
        (self.rise, self.gap) = (1.0 / SEEK_FADE_IN, 0);
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Skips what plays. Returns what that is.
    pub fn skip(&mut self) -> Option<Song> {
        let song = self.queue().next().cloned();
        self.skips += usize::from(song.is_some());
        // (Where it was to be moved to is gone with it.)
        self.seeking = None;
        song
    }

    /// Removes the song at a place in the queue: 0 is the one that plays, which is skipped.
    pub fn remove(&mut self, at: usize) -> Option<Song> {
        if at == 0 {
            return self.skip();
        }
        let entry = self.queue.remove(at + self.skips)?;
        Some(entry.song.clone())
    }

    /// Moves a song among those that are next, from one place to another: 1 is the next one.
    /// Returns which it is, if there are such places.
    pub fn rearrange(&mut self, from: usize, to: usize) -> Option<Song> {
        let next = 1..self.queue.len().saturating_sub(self.skips);
        if !next.contains(&from) || !next.contains(&to) {
            return None;
        }
        let entry = self.queue.remove(self.skips + from)?;
        let song = entry.song.clone();
        self.queue.insert(self.skips + to, entry);
        self.unload(self.skips + 2);
        Some(song)
    }

    /// Lets go of what was loaded for songs from that place on: they aren't next anymore.
    fn unload(&mut self, from: usize) {
        for entry in self.queue.iter_mut().skip(from) {
            if let Some(tape) = entry.tape.take() {
                tape.close();
            }
        }
    }

    /// Takes out all but what plays. Returns whether there was anything.
    pub fn clear(&mut self) -> bool {
        let keep = (self.skips + 1).min(self.queue.len());
        let had = self.queue.len() > keep;
        self.queue.truncate(keep);
        had
    }

    /// Shuffles all but what plays.
    pub fn shuffle(&mut self) {
        let keep = (self.skips + 1).min(self.queue.len());
        let rest = self.queue.make_contiguous();
        rest[keep..].shuffle(&mut rand::rng());
        self.unload(keep);
    }

    /// Returns whether it was playing.
    pub fn pause(&mut self) -> bool {
        let was = !self.paused && self.queue().next().is_some();
        self.paused = true;
        was
    }

    /// Returns whether it was paused.
    pub fn resume(&mut self) -> bool {
        let was = self.paused;
        self.paused = false;
        self.failures = 0;
        self.rise = 1.0 / FADE;
        was
    }

    /// Fades out, then says [`Event::Left`].
    pub fn leave(&mut self) {
        self.leaving = true;
    }

    /// Whether there's anything to do 100 times a second, while someone listens or not.
    pub fn is_busy(&self, heard: bool) -> bool {
        let quiet = self.paused || !heard;
        self.leaving || self.skips > 0 || self.level > 0.0 || !quiet && !self.queue.is_empty()
    }

    /// A song starts.
    fn start(&mut self) {
        (self.level, self.rise, self.primed, self.starved) = (0.0, 1.0 / FADE_IN, false, 0);
    }

    /// The next 10 ms: what to send, and what happened. `heard` is whether anyone is there.
    pub fn frame(&mut self, library: &dyn Library, heard: bool) -> (Option<Packet>, Vec<Event>) {
        let mut events = Vec::new();
        let quiet =
            self.paused || self.skips > 0 || self.leaving || !heard || self.seeking.is_some();
        let before = self.level;
        if quiet {
            let fade = if self.seeking.is_some() {
                SEEK_FADE
            } else {
                FADE
            };
            self.level = (self.level - 1.0 / fade).max(0.0);
        }
        if quiet && before == 0.0 {
            if self.leaving {
                events.push(Event::Left);
                return (None, events);
            }
            if self.skips > 0 {
                self.queue.drain(..self.skips.min(self.queue.len()));
                (self.skips, self.gap) = (0, 0);
                self.start();
            }
            if let Some(to) = self.seeking.take() {
                self.moved(to);
            }
            if self.paused || !heard {
                return (self.silence(), events);
            }
        }
        let mut input = [[0.0; CHANNELS]; IN];
        let read = self.read(&mut input, library, &mut events);
        if read > 0 && !quiet {
            self.level = (self.level + self.rise).min(1.0);
        }
        // From where it was to where it is, smoothly.
        let (from, to) = (before * before, self.level * self.level);
        let mut output = self.resampler.frame(&input);
        for (i, sample) in output.iter_mut().enumerate() {
            let gain = LOUDNESS * (from + (to - from) * (i + 1) as f32 / OUT as f32);
            sample.iter_mut().for_each(|s| *s *= gain);
        }
        (self.encode(&output), events)
    }

    fn silence(&mut self) -> Option<Packet> {
        self.encode(&[[0.0; CHANNELS]; OUT])
    }

    fn encode(&mut self, output: &[Sample; OUT]) -> Option<Packet> {
        let mut packet = None;
        // (Each has the one before, in case that's lost.)
        self.recorder
            .hear(output.as_flattened(), 1.0, |made| packet = Some(made));
        packet
    }

    /// Reads what's next of what plays. Returns how much.
    fn read(
        &mut self,
        input: &mut [Sample; IN],
        library: &dyn Library,
        events: &mut Vec<Event>,
    ) -> usize {
        if self.gap > 0 {
            self.gap -= 1;
            self.load(1, library);
            return 0;
        }
        self.load(0, library);
        let Some(entry) = self.queue.front_mut() else {
            return 0;
        };
        let tape = entry.tape.clone().expect("it's loading");
        if !self.primed && (tape.ready() >= PRIMED || tape.is_over()) {
            self.primed = true;
        }
        let read = if self.primed { tape.read(input) } else { 0 };
        if read > 0 {
            (entry.heard, self.starved, self.failures) = (true, 0, 0);
            entry.played += read as u64;
        }
        let heard = entry.heard;
        if tape.is_over() {
            // What comes after it loads while it's played to the end.
            self.load(1, library);
        }
        if read == IN {
            return read;
        }
        if tape.is_done() {
            let entry = self.queue.pop_front().expect("it's there");
            if !entry.heard {
                events.push(Event::Failed(entry.song.clone()));
                self.failures += 1;
                if self.failures >= MOST_FAILURES {
                    (self.paused, self.failures) = (true, 0);
                    events.push(Event::GaveUp);
                }
            }
            self.start();
            self.gap = if entry.heard && !self.queue.is_empty() {
                GAP
            } else {
                0
            };
            return read;
        }
        // It ran dry, or it's still loading.
        self.primed = false;
        self.starved += 1;
        let patience = if heard { DRY_FOR } else { LOAD_FOR };
        if self.starved > patience {
            tracing::warn!("nothing more came of a song for too long");
            tape.give_up();
            tape.end();
        }
        read
    }

    /// Starts loading the song at that place in the queue, if it isn't yet.
    fn load(&mut self, at: usize, library: &dyn Library) {
        if let Some(entry) = self.queue.get_mut(at)
            && entry.tape.is_none()
        {
            entry.tape = Some(library.load(&entry.song, entry.from));
        }
    }
}

/// How many samples are in so long.
fn samples(time: Duration) -> u64 {
    (time.as_secs_f64() * RATE as f64) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::music::Finding;
    use std::{sync::Mutex, time::Duration};

    /// Songs that are as many seconds long as their names say, of a tone. Those named "broken"
    /// never load.
    #[derive(Default)]
    struct Tones {
        loaded: Mutex<Vec<String>>,
        /// Where each was loaded from.
        from: Mutex<Vec<Duration>>,
    }

    impl Library for Tones {
        fn find<'a>(&'a self, _: &'a str) -> Finding<'a> {
            unimplemented!()
        }

        fn load(&self, song: &Song, from: Duration) -> Tape {
            self.loaded.lock().unwrap().push(song.title.clone());
            self.from.lock().unwrap().push(from);
            let tape = Tape::new();
            if let Ok(seconds) = song.title.parse::<usize>() {
                let left = (seconds * RATE).saturating_sub(samples(from) as usize);
                tape.write(&vec![[0.5, -0.5]; left]);
                tape.end();
            }
            tape
        }
    }

    fn song(title: &str) -> Song {
        Song {
            id: title.into(),
            title: title.into(),
            artist: None,
            length: Duration::ZERO,
            link: None,
            cover: None,
        }
    }

    /// Plays so many frames; returns how many were loud, and what happened.
    fn play(deck: &mut Deck, tones: &Tones, frames: usize) -> (usize, Vec<Event>) {
        let (mut loud, mut events) = (0, Vec::new());
        for _ in 0..frames {
            let (packet, mut happened) = deck.frame(tones, true);
            loud += usize::from(packet.is_some_and(|p| p.opus.len() > 10) && deck.level > 0.5);
            events.append(&mut happened);
        }
        (loud, events)
    }

    fn titles(deck: &Deck) -> Vec<&str> {
        deck.queue().map(|song| song.title.as_str()).collect()
    }

    #[test]
    fn songs_play_one_after_another() {
        let (mut deck, tones) = (Deck::new(), Tones::default());
        let added = deck.add(vec![song("2"), song("1")], false, None);
        assert_eq!(added, Added { at: 0, after: 0 });
        assert_eq!(
            deck.add(vec![song("3")], true, None),
            Added { at: 1, after: 1 }
        );
        assert_eq!(titles(&deck), ["2", "3", "1"]);
        let (loud, events) = play(&mut deck, &tones, 1000);
        assert!(events.is_empty() && titles(&deck).is_empty(), "{events:?}");
        // All but the fades in, and the gaps between.
        assert!((330..420).contains(&loud), "{loud}");
        assert!(!deck.is_busy(true));
    }

    #[test]
    fn skipping_fades_out_first() {
        let (mut deck, tones) = (Deck::new(), Tones::default());
        deck.add(vec![song("5"), song("5"), song("5")], false, None);
        play(&mut deck, &tones, 300);
        assert_eq!(deck.skip().unwrap().title, "5");
        assert_eq!(deck.skip().unwrap().title, "5");
        assert_eq!(titles(&deck), ["5"]);
        let level = deck.level;
        play(&mut deck, &tones, 1);
        assert!(deck.level < level && deck.level > 0.9, "{}", deck.level);
        play(&mut deck, &tones, 80);
        assert_eq!(deck.queue.len(), 1);
    }

    #[test]
    fn pausing_holds_the_song() {
        let (mut deck, tones) = (Deck::new(), Tones::default());
        deck.add(vec![song("3")], false, None);
        play(&mut deck, &tones, 100);
        assert!(deck.pause());
        play(&mut deck, &tones, 100);
        assert!(!deck.is_busy(true) && deck.playing().is_none());
        let left = deck.queue[0].tape.as_ref().unwrap().ready();
        assert!(deck.resume());
        let (loud, _) = play(&mut deck, &tones, 400);
        assert!(loud > 60 && titles(&deck).is_empty(), "{loud}");
        assert!(left > RATE, "{left}");
    }

    #[test]
    fn songs_that_fail_are_told_and_then_it_stops() {
        let (mut deck, tones) = (Deck::new(), Tones::default());
        let broken: Vec<_> = (0..4).map(|_| song("broken")).collect();
        deck.add(broken, false, None);
        let (_, events) = play(&mut deck, &tones, (LOAD_FOR as usize + 10) * 3);
        let failed = Event::Failed(song("broken"));
        assert_eq!(
            events,
            [
                failed,
                Event::Failed(song("broken")),
                Event::Failed(song("broken")),
                Event::GaveUp
            ]
        );
        assert!(deck.is_paused() && deck.queue.len() == 1);
    }

    #[test]
    fn the_queue_changes() {
        let (mut deck, tones) = (Deck::new(), Tones::default());
        let songs = ["1", "2", "3", "4", "5", "6"].map(song).to_vec();
        deck.add(songs, false, None);
        play(&mut deck, &tones, 5);
        assert_eq!(deck.remove(2).unwrap().title, "3");
        assert!(deck.remove(9).is_none());
        deck.shuffle();
        assert_eq!(titles(&deck)[0], "1");
        assert!(deck.clear());
        assert_eq!(titles(&deck), ["1"]);
        assert!(!deck.clear());
        deck.leave();
        let (_, events) = play(&mut deck, &tones, 100);
        // (Until the bot lets go of it.)
        assert_eq!(events.first(), Some(&Event::Left));
        // (What was next loaded as soon as all of the first one was.)
        assert_eq!(*tones.loaded.lock().unwrap(), ["1", "2"]);
    }

    #[test]
    fn removing_what_is_next_leaves_what_plays() {
        let (mut deck, tones) = (Deck::new(), Tones::default());
        deck.add(["5", "4", "3"].map(song).to_vec(), false, None);
        play(&mut deck, &tones, 300);
        let played = deck.played();
        // (1 is next, as the queue numbers it.)
        assert_eq!(deck.remove(1).unwrap().title, "4");
        assert_eq!(titles(&deck), ["5", "3"]);
        let (loud, _) = play(&mut deck, &tones, 10);
        assert!(loud == 10 && deck.played() > played, "{loud}");
    }

    #[test]
    fn songs_move_among_what_is_next() {
        let (mut deck, tones) = (Deck::new(), Tones::default());
        deck.add(["1", "2", "3", "4"].map(song).to_vec(), false, None);
        // All of the first one is loaded, and what's next.
        play(&mut deck, &tones, 20);
        assert_eq!(*tones.loaded.lock().unwrap(), ["1", "2"]);
        assert_eq!(deck.rearrange(3, 1).unwrap().title, "4");
        assert_eq!(titles(&deck), ["1", "4", "2", "3"]);
        assert!(deck.queue[2].tape.is_none(), "it isn't next anymore");
        assert_eq!(deck.rearrange(1, 2).unwrap().title, "4");
        assert_eq!(titles(&deck), ["1", "2", "4", "3"]);
        // What plays stays where it is, and there's nothing past the end.
        for (from, to) in [(0, 1), (1, 0), (4, 1), (1, 4)] {
            assert!(deck.rearrange(from, to).is_none(), "{from} {to}");
        }
        assert_eq!(titles(&deck), ["1", "2", "4", "3"]);
        // What's next now is what plays next.
        deck.rearrange(3, 1);
        play(&mut deck, &tones, 150);
        assert_eq!(titles(&deck), ["3", "2", "4"]);
        // While one is skipped, places count from what plays then.
        deck.skip();
        assert_eq!(titles(&deck), ["2", "4"]);
        assert!(deck.rearrange(2, 1).is_none());
        assert_eq!(deck.rearrange(1, 1).unwrap().title, "4");
        assert!(Deck::new().rearrange(1, 1).is_none());
    }

    #[test]
    fn seeking_moves_about_in_what_plays() {
        let (mut deck, tones) = (Deck::new(), Tones::default());
        deck.add(vec![song("5")], false, Some(UserId(7)));
        deck.add(vec![song("1")], false, Some(UserId(8)));
        play(&mut deck, &tones, 100);
        assert_eq!(deck.by(), Some(UserId(7)));
        assert!(!deck.is_loading());
        assert_eq!(deck.seek(Duration::from_secs(3)).unwrap().title, "5");
        // It shows where it's going at once, and stays there while it fades and loads.
        assert_eq!(deck.played(), Duration::from_secs(3));
        assert!(deck.is_loading());
        // (These load at once.)
        let (loud, _) = play(&mut deck, &tones, 6);
        assert_eq!(loud, 0);
        assert_eq!(
            tones.from.lock().unwrap().last(),
            Some(&Duration::from_secs(3))
        );
        // Two seconds were left of it.
        let (loud, _) = play(&mut deck, &tones, 190);
        assert!(
            !deck.is_loading() && loud > 150 && deck.played() > Duration::from_millis(4500),
            "{loud}"
        );
        play(&mut deck, &tones, 20);
        assert_eq!((titles(&deck), deck.by()), (vec!["1"], Some(UserId(8))));
    }

    #[test]
    fn seeking_what_is_yet_to_play_loads_it_from_there() {
        let (mut deck, tones) = (Deck::new(), Tones::default());
        deck.add(["5", "4"].map(song).to_vec(), false, None);
        play(&mut deck, &tones, 100);
        deck.skip();
        // What's next plays now, as far as anyone sees.
        assert_eq!(deck.seek(Duration::from_secs(2)).unwrap().title, "4");
        assert_eq!(deck.played(), Duration::from_secs(2));
        play(&mut deck, &tones, 300);
        assert_eq!(
            tones.from.lock().unwrap().last(),
            Some(&Duration::from_secs(2))
        );
        assert!(titles(&deck).is_empty());
        // Nothing to move about in.
        assert!(deck.seek(Duration::from_secs(1)).is_none());
    }
}
