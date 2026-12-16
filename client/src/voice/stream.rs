//! The sound of what's shared: turning what's recorded into packets, and those into what the
//! speakers play.
//!
//! Packets are held back as those of voices are (see [`super::listen`]). But voices pause, and
//! can be cut where they repeat themselves, and music doesn't. So when it's held back for longer
//! than needed, or not long enough, it's played a little faster or slower, which nobody hears.

use super::listen::{SEAM, go_on};
use bytes::Bytes;
use koeyo_common::{
    sound::{CHANNELS, FRAME, MAX_OPUS, Packet},
    voice::RATE,
};
use ropus::{Application, Bitrate, Channels, DecodeMode, Decoder, Encoder};
use std::{
    collections::{BTreeMap, VecDeque},
    mem,
};

/// In bits per second. Music sounds as it did with that, to most people.
const BITRATE: u32 = 128_000;

/// With more than this share of packets lost, each has the one before it too.
const LOSSY: f32 = 0.002;

/// After so many silent frames, nothing is sent.
const SILENT_FRAMES: u32 = 20;

/// Nobody hears what's not louder than this.
const SILENT: f32 = 1e-5;

/// Turns what's recorded into packets.
pub struct Recorder {
    encoder: Encoder,
    /// Left and right in turn.
    frame: Vec<f32>,
    time: u16,
    before: Bytes,
    /// How many silent ones there were in a row.
    silent: u32,
}

impl Recorder {
    pub fn new() -> Self {
        let encoder = Encoder::builder(RATE as u32, Channels::Stereo, Application::Audio)
            .bitrate(Bitrate::try_bits(BITRATE).expect("Opus has this bitrate"))
            .build()
            .expect("these settings go together");
        Self {
            encoder,
            frame: Vec::with_capacity(FRAME * CHANNELS),
            time: 0,
            before: Bytes::new(),
            silent: SILENT_FRAMES,
        }
    }

    /// Takes samples, left and right in turn, and passes the packets that they fill to `send`.
    /// This share of packets gets `lost`.
    pub fn hear(&mut self, mut samples: &[f32], lost: f32, mut send: impl FnMut(Packet)) {
        while !samples.is_empty() {
            let room = FRAME * CHANNELS - self.frame.len();
            let (some, rest) = samples.split_at(room.min(samples.len()));
            self.frame.extend(some);
            samples = rest;
            if self.frame.len() < FRAME * CHANNELS {
                return;
            }
            let packet = self.encode(lost);
            self.frame.clear();
            packet.map(&mut send);
        }
    }

    /// Encodes the frame, unless it has been silent for a while.
    fn encode(&mut self, lost: f32) -> Option<Packet> {
        let time = self.time;
        self.time = time.wrapping_add(1);
        let is_silent = self.frame.iter().all(|sample| sample.abs() <= SILENT);
        self.silent = if is_silent { self.silent + 1 } else { 0 };
        if self.silent > SILENT_FRAMES {
            self.before = Bytes::new();
            return None;
        }
        let mut opus = [0; MAX_OPUS];
        let length = self.encoder.encode_float(&self.frame, &mut opus);
        debug_assert!(length.is_ok(), "{length:?}");
        let opus = Bytes::copy_from_slice(&opus[..length.unwrap_or(0)]);
        let before = mem::replace(&mut self.before, opus.clone());
        Some(Packet {
            time,
            opus,
            before: if lost > LOSSY { before } else { Bytes::new() },
        })
    }
}

/// The packets that tell what the connection is like: the last 5 seconds.
const REMEMBERED: usize = 500;

/// How many of them may come too late: one. Music has no pauses in which nobody would notice.
const TOO_LATE: f32 = 0.002;

/// The packets that tell whether they're held back for as long as needed: the last second.
const RECENT: usize = 100;

/// The shortest and the longest that packets are held back on purpose.
const SHORTEST_DELAY: i64 = FRAME as i64;
const LONGEST_DELAY: i64 = RATE as i64 / 4;

/// The shortest until so many packets told what the connection is like.
const FIRST_DELAY: i64 = 4 * FRAME as i64;
const LEARNED: usize = 200;

/// They may be held back for twice this longer, before it's made up for...
const TOLERATED: i64 = FRAME as i64;

/// ...by playing this much faster or slower: twice as much if it's far from that.
const HURRY: f64 = 0.005;
const FAR: i64 = 4 * FRAME as i64;

/// How many missing packets in a row are made up for. It fades away meanwhile.
const MOST_CONCEALED: i64 = 3;

/// What's lost in a row before it counts as starting anew.
const LONGEST_GAP: i64 = 100;

/// Packets that may wait, such as while the speakers don't work.
const MOST_WAITING: usize = 100;

/// What's kept to go on from when a packet is missing.
const HEARD: usize = 4 * FRAME;

type Sample = [f32; CHANNELS];

/// Turns the packets into what's played.
pub struct Player {
    decoder: Decoder,
    /// How loud it's to be.
    pub volume: f32,
    /// What it's at now, which follows that without a crackle.
    loudness: f32,
    /// Packets by time, which doesn't start over here, and when each came.
    waiting: BTreeMap<i64, (Bytes, i64)>,
    latest: Option<i64>,
    /// The packet to play next, if it plays.
    next: Option<i64>,
    /// Packets before this aren't of use anymore, if it doesn't.
    from: i64,
    /// How many before the next were missing, in a row.
    missing: i64,
    /// What's to be played before that, the last one played first. It's played from this far
    /// after that one.
    ready: VecDeque<Sample>,
    at: f64,
    /// The last of what was ready, even if it's played: [`HEARD`] samples of each channel.
    heard: [Vec<f32>; CHANNELS],
    /// When each of the last packets came, less its own time; how long before they were needed
    /// they came; and how long they have to be held back.
    trips: VecDeque<i64>,
    early: VecDeque<i64>,
    delay: i64,
    /// Samples played so far, which is the only clock that matters here.
    clock: i64,
}

impl Player {
    pub fn new() -> Self {
        Self {
            decoder: Decoder::new(RATE as u32, Channels::Stereo).expect("Opus has this rate"),
            volume: 1.0,
            loudness: 1.0,
            waiting: BTreeMap::new(),
            latest: None,
            next: None,
            from: i64::MIN,
            missing: 0,
            ready: VecDeque::from([[0.0; CHANNELS]]),
            at: 0.0,
            heard: [vec![0.0; HEARD], vec![0.0; HEARD]],
            trips: VecDeque::new(),
            early: VecDeque::new(),
            delay: FIRST_DELAY,
            clock: 0,
        }
    }

    pub fn add(&mut self, packet: Packet) {
        // The time nearest to the last one's that's written like this.
        let latest = self.latest.unwrap_or(packet.time.into());
        let time = latest + i64::from(packet.time.wrapping_sub(latest as u16) as i16);
        self.latest = Some(time);
        self.learn(self.clock - time * FRAME as i64);

        let first = self.next.unwrap_or(self.from);
        if first.saturating_sub(time) > LONGEST_GAP {
            // It's not late: the other side started anew.
            self.waiting.clear();
            self.next = None;
            self.from = i64::MIN;
        }
        if let Some(next) = self.next {
            let early = (time - next) * FRAME as i64 + self.ready.len() as i64;
            push(&mut self.early, RECENT, early);
        }
        for (time, opus) in [(time - 1, packet.before), (time, packet.opus)] {
            if time >= self.next.unwrap_or(self.from) && !opus.is_empty() {
                let came = self.clock;
                self.waiting.entry(time).or_insert((opus, came));
            }
        }
        while self.waiting.len() > MOST_WAITING {
            self.waiting.pop_first();
        }
    }

    /// Finds out how long packets have to be held back.
    fn learn(&mut self, trip: i64) {
        let last = self.trips.back();
        if last.is_some_and(|last| (trip - last).abs() > RATE as i64) {
            // Nothing was sent for a while, or the other side started anew.
            self.trips.clear();
        }
        push(&mut self.trips, REMEMBERED, trip);
        let mut trips: Vec<_> = self.trips.iter().copied().collect();
        let in_time = ((trips.len() - 1) as f32 * (1.0 - TOO_LATE)).ceil() as usize;
        let (_, slow, _) = trips.select_nth_unstable(in_time);
        let fastest = self.trips.iter().min().expect("there's this one");
        let shortest = match self.trips.len() {
            ..LEARNED => FIRST_DELAY,
            _ => SHORTEST_DELAY,
        };
        self.delay = (*slow - fastest).clamp(shortest, LONGEST_DELAY);
    }

    /// Adds what's next to `out`.
    pub fn play(&mut self, out: &mut [Sample]) {
        let hurry = self.hurry();
        for out in out {
            // Between the second and the third of four samples.
            while self.ready.len() < 4 && self.prepare() {}
            if self.ready.len() < 4 {
                break;
            }
            self.loudness += (self.volume - self.loudness) * 0.001;
            let [a, b, c, d] = [0, 1, 2, 3].map(|i| self.ready[i]);
            for (channel, out) in out.iter_mut().enumerate() {
                let [a, b, c, d] = [a, b, c, d].map(|sample| sample[channel]);
                *out += between([a, b, c, d], self.at as f32) * self.loudness;
            }
            // Once there's no hurry, it goes on until nothing between samples is made up.
            let is_done = hurry == 0.0;
            let hurry = if is_done && self.at > 0.0 {
                HURRY
            } else {
                hurry
            };
            self.at += 1.0 + hurry;
            while self.at >= 1.0 {
                self.ready.pop_front();
                self.at -= 1.0;
            }
            if is_done && self.at < HURRY {
                self.at = 0.0;
            }
        }
    }

    /// Counts what was played: so many samples.
    pub fn played(&mut self, samples: usize) {
        self.clock += samples as i64;
    }

    /// How much faster it's to be played, to be held back as long as needed.
    fn hurry(&self) -> f64 {
        let (Some(early), true) = (self.early.iter().max(), self.early.len() == RECENT) else {
            return 0.0;
        };
        match early - self.delay - TOLERATED {
            spare if spare > FAR => 2.0 * HURRY,
            spare if spare > TOLERATED => HURRY,
            spare if spare < -FAR => -2.0 * HURRY,
            spare if spare < -TOLERATED => -HURRY,
            _ => 0.0,
        }
    }

    /// Gets more ready. `false` if there's nothing to play now.
    fn prepare(&mut self) -> bool {
        let Some(next) = self.next else {
            return self.start();
        };
        let packet = self.waiting.remove(&next);
        self.next = Some(next + 1);
        if let Some(frame) = packet.and_then(|(opus, _)| self.decode(&opus)) {
            let missing = mem::take(&mut self.missing);
            self.get_ready(frame, missing > 0);
            return true;
        }
        let following = self.waiting.first_key_value().map(|(time, _)| *time);
        let is_over = match following {
            Some(following) => following - next > LONGEST_GAP,
            None => self.missing >= MOST_CONCEALED,
        };
        if is_over {
            // It's silent by now. If what's missing still comes, it goes on with that.
            self.next = None;
            self.from = next - self.missing;
            return false;
        }
        let left = (MOST_CONCEALED - self.missing).max(0) as f32;
        self.missing += 1;
        let made_up = self.heard.each_ref().map(|heard| match left {
            0.0 => vec![0.0; FRAME],
            _ => go_on(heard, FRAME),
        });
        // Each starts as loud as the one before ended.
        let fade = |i: usize| (1.0 - i as f32 / FRAME as f32 / left.max(1.0)).max(0.0);
        let frame = (0..FRAME).map(|i| [0, 1].map(|channel| made_up[channel][i] * fade(i)));
        self.get_ready(frame.collect(), false);
        true
    }

    /// Starts to play, once packets were held back for long enough.
    fn start(&mut self) -> bool {
        let Some((&first, _)) = self.waiting.first_key_value() else {
            return false;
        };
        // How early each would have been, starting now.
        let early = |(time, (_, came)): (&i64, &(Bytes, i64))| {
            (time - first) * FRAME as i64 + self.clock - came
        };
        let early: Vec<_> = self.waiting.iter().map(early).collect();
        if early.iter().max() < Some(&self.delay) {
            return false;
        }
        self.early.clear();
        // It begins from silence.
        for heard in &mut self.heard {
            heard.fill(0.0);
        }
        (self.next, self.missing) = (Some(first), 1);
        true
    }

    fn decode(&mut self, opus: &[u8]) -> Option<Vec<Sample>> {
        let mut frame = [0.0; FRAME * CHANNELS];
        let decoded = (self.decoder).decode_float(opus, &mut frame, DecodeMode::Normal);
        let (samples, _) = frame.as_chunks::<CHANNELS>();
        matches!(decoded, Ok(FRAME)).then(|| samples.to_vec())
    }

    /// Plays this next; after something made up if `mend`, which it goes on from.
    fn get_ready(&mut self, mut frame: Vec<Sample>, mend: bool) {
        for (channel, heard) in self.heard.iter_mut().enumerate() {
            if mend {
                for (i, made_up) in go_on(heard, SEAM).into_iter().enumerate() {
                    let real = i as f32 / SEAM as f32;
                    let sample = &mut frame[i][channel];
                    *sample = made_up * (1.0 - real) + *sample * real;
                }
            }
            heard.extend(frame.iter().map(|sample| sample[channel]));
            heard.drain(..heard.len() - HEARD);
        }
        self.ready.extend(frame);
    }
}

fn push(last: &mut VecDeque<i64>, most: usize, value: i64) {
    if last.len() == most {
        last.pop_front();
    }
    last.push_back(value);
}

/// What's between `b` and `c`, `at` of the way: a curve through all four (Catmull and Rom's).
fn between([a, b, c, d]: [f32; 4], at: f32) -> f32 {
    if at == 0.0 {
        return b;
    }
    let slope = (c - a) * 0.5;
    let square = a - 2.5 * b + 2.0 * c - 0.5 * d;
    let cube = (d - a) * 0.5 + (b - c) * 1.5;
    ((cube * at + square) * at + slope) * at + b
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 440 Hz on the left, 660 on the right, for so many frames.
    fn tones(frames: usize) -> Vec<f32> {
        let tone = |i: usize, hz: f64| {
            let turns = i as f64 * hz / RATE as f64;
            (turns * std::f64::consts::TAU).sin() as f32
        };
        (0..frames * FRAME)
            .flat_map(|i| [tone(i, 440.0) * 0.5, tone(i, 660.0) * 0.5])
            .collect()
    }

    fn packets(samples: &[f32], lost: f32) -> Vec<Packet> {
        let mut packets = Vec::new();
        // In pieces as they may come.
        let mut recorder = Recorder::new();
        for piece in samples.chunks(334) {
            recorder.hear(piece, lost, |packet| packets.push(packet));
        }
        packets
    }

    /// Plays packets that come at these times, in samples; returns all that was played.
    fn play(player: &mut Player, mut packets: Vec<(i64, Packet)>, samples: i64) -> Vec<Sample> {
        packets.sort_by_key(|(at, _)| *at);
        let mut packets = packets.into_iter().peekable();
        let mut played = Vec::new();
        for now in (0..samples).step_by(480) {
            while let Some((_, packet)) = packets.next_if(|(at, _)| *at <= now) {
                player.add(packet);
            }
            let mut out = [[0.0; CHANNELS]; 480];
            player.play(&mut out);
            player.played(out.len());
            played.extend(out);
        }
        played
    }

    /// The largest step from one sample to the next, on either side.
    fn roughest(played: &[Sample]) -> f32 {
        let steps = played.windows(2).map(|pair| {
            (pair[1][0] - pair[0][0])
                .abs()
                .max((pair[1][1] - pair[0][1]).abs())
        });
        steps.fold(0.0, f32::max)
    }

    /// How many turns there are in a second of one side.
    fn pitch(played: &[Sample], side: usize) -> usize {
        let up = |pair: &&[Sample]| pair[0][side] < 0.0 && pair[1][side] >= 0.0;
        played.windows(2).filter(up).count() * RATE / played.len()
    }

    const FRAME_I: i64 = FRAME as i64;

    #[test]
    fn what_is_recorded_is_played() {
        let packets = packets(&tones(800), 0.0);
        assert_eq!(packets.len(), 800);
        assert!(packets.iter().all(|packet| packet.before.is_empty()));
        let sent = (1..).map(|i| i * FRAME_I).zip(packets).collect();
        let mut player = Player::new();
        let played = play(&mut player, sent, 800 * FRAME_I);
        // It's there within 60 ms.
        let begins = played
            .iter()
            .position(|sample| sample[0].abs() > 0.1)
            .unwrap();
        assert!(begins < 6 * FRAME, "{begins}");
        // Later, it isn't held back that long.
        let waits = player.waiting.len() * FRAME + player.ready.len();
        assert!(waits <= 3 * FRAME, "{waits}");
        let middle = &played[RATE..2 * RATE];
        assert!(
            (438..=442).contains(&pitch(middle, 0)),
            "{}",
            pitch(middle, 0)
        );
        assert!(
            (657..=663).contains(&pitch(middle, 1)),
            "{}",
            pitch(middle, 1)
        );
        assert!(roughest(middle) < 0.06, "{}", roughest(middle));
        assert_eq!(player.at, 0.0, "nothing is made up");
    }

    #[test]
    fn losses_and_jitter_are_not_heard() {
        let packets = packets(&tones(1000), 0.05);
        assert!(packets[1..].iter().all(|packet| !packet.before.is_empty()));
        // Every seventh is lost, and all take up to 25 ms longer, but stay in order.
        let mut last = 0;
        let sent = (1..).map(|i| i * FRAME_I).zip(packets).enumerate();
        let sent = sent.filter(|(i, _)| i % 7 != 3).map(|(i, (at, packet))| {
            last = last.max(at + (i as i64 * 7919) % 1200);
            (last, packet)
        });
        let played = play(&mut Player::new(), sent.collect(), 1000 * FRAME_I);
        let settled = &played[4 * RATE..9 * RATE];
        assert!(roughest(settled) < 0.08, "{}", roughest(settled));
        assert!((437..=443).contains(&pitch(settled, 0)));
    }

    #[test]
    fn it_catches_up_after_a_delay() {
        let packets = packets(&tones(2500), 0.0);
        // Nothing comes for 150 ms, then all at once.
        let late = |i: i64| if (300..315).contains(&i) { 315 } else { i };
        let sent = (1..).map(|i| late(i) * FRAME_I).zip(packets).collect();
        let mut player = Player::new();
        let played = play(&mut player, sent, 2490 * FRAME_I);
        let waits = (player.waiting.len() * FRAME + player.ready.len()) as i64;
        assert!(waits <= 5 * FRAME_I, "{waits} samples");
        assert!(roughest(&played[5 * RATE..24 * RATE]) < 0.08);
    }

    #[test]
    fn clocks_that_differ_do_no_harm() {
        // The sharer's is 0.02 % fast, and then slow.
        for share in [0.9998, 1.0002] {
            let sent = (1..).map(|i| (i as f64 * 480.0 * share) as i64);
            let sent = sent.zip(packets(&tones(6000), 0.0)).collect();
            let played = play(&mut Player::new(), sent, 5900 * FRAME_I);
            let rough = roughest(&played[RATE..]);
            assert!(rough < 0.06, "{rough} with {share}");
        }
    }

    #[test]
    fn silence_is_not_sent() {
        let mut sound = tones(10);
        sound.extend(vec![0.0; 100 * FRAME * CHANNELS]);
        sound.extend(tones(10));
        let packets = packets(&sound, 0.0);
        assert_eq!(packets.len(), 10 + SILENT_FRAMES as usize + 10);
        assert_eq!(packets.last().unwrap().time, 119);
        // It goes on after it.
        let sent = packets
            .into_iter()
            .map(|p| ((i64::from(p.time) + 1) * FRAME_I, p));
        let played = play(&mut Player::new(), sent.collect(), 130 * FRAME_I);
        let is_loud = |from: usize| played[from * FRAME..][..FRAME].iter().any(|s| s[0] > 0.3);
        assert!(is_loud(5) && !is_loud(60) && is_loud(117));
    }

    #[test]
    fn nonsense_is_silent() {
        let mut player = Player::new();
        for i in 0..200_u16 {
            let opus = Bytes::copy_from_slice(&[i as u8; 40][..usize::from(i % 40)]);
            let packet = Packet {
                time: i.wrapping_mul(7919),
                before: opus.clone(),
                opus,
            };
            player.add(packet);
            player.play(&mut [[0.0; CHANNELS]; 480]);
            player.played(480);
            assert!(player.waiting.len() <= MOST_WAITING);
        }
    }
}
