//! Turns the packets that others send into what the speakers play.
//!
//! Packets don't arrive as evenly as they're sent, and some don't arrive. So each person's
//! are held back for a while, as short as the connection allows. All of it goes by the number
//! of samples played so far, which is the only clock that matters here.

use koeyo_common::{
    proto::SessionId,
    voice::{FRAME, Packet, RATE},
};
use ropus::{Channels, DecodeMode, Decoder};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    ops::RangeInclusive,
};

/// The packets that tell what the connection is like: the last 5 seconds someone talked.
const REMEMBERED: usize = 250;

/// How many of them may come too late.
const TOO_LATE: f32 = 0.02;

/// The packets that tell how much longer than needed they're held back: the last second.
const RECENT: usize = 50;

/// The longest that packets are held back on purpose.
const LONGEST_DELAY: i64 = RATE as i64 / 4;

/// What's held back longer than needed, before it's made up for.
const SPARE: i64 = FRAME as i64 * 3 / 4;

/// How many missing packets in a row are made up for. It fades away meanwhile.
const MOST_CONCEALED: u32 = 5;

/// What's kept to go on from when a packet is missing.
const HEARD: usize = 2 * FRAME;

/// What's blended when something doesn't go on seamlessly: 5 ms.
pub const SEAM: usize = RATE / 200;

/// What's compared to find out how a voice repeats itself: 10 ms.
const COMPARED: usize = RATE / 100;

/// How fast that is at most: 400 times a second.
const SHORTEST: usize = RATE / 400;

/// What's lost in a row before it counts as starting anew.
const LONGEST_GAP: i64 = 50;

/// Packets that may wait, such as while the speakers don't work.
const MOST_WAITING: usize = 100;

/// Everyone who may be heard.
#[derive(Default)]
pub struct Listener {
    speakers: HashMap<SessionId, Speaker>,
    /// Samples played so far.
    clock: i64,
}

impl Listener {
    pub fn add(&mut self, from: SessionId, packet: Packet) {
        let speaker = self.speakers.entry(from).or_insert_with(Speaker::new);
        speaker.add(packet, self.clock);
    }

    /// What to multiply someone's voice with, who said something before.
    pub fn set_level(&mut self, who: SessionId, level: f32) {
        if let Some(speaker) = self.speakers.get_mut(&who) {
            speaker.set_level(level);
        }
    }

    pub fn forget(&mut self, who: SessionId) {
        self.speakers.remove(&who);
    }

    pub fn forget_all(&mut self) {
        self.speakers.clear();
    }

    /// The next samples to play.
    pub fn play(&mut self, out: &mut [f32]) {
        out.fill(0.0);
        for speaker in self.speakers.values_mut() {
            speaker.play(out, self.clock);
        }
        self.clock += out.len() as i64;
    }
}

/// Keeps several loud voices from being cut off at ±1: what's beyond 0.8 is bent.
pub fn limit(sample: f32) -> f32 {
    const KNEE: f32 = 0.8;
    let over = sample.abs() - KNEE;
    if over <= 0.0 {
        return sample;
    }
    let room = 1.0 - KNEE;
    (KNEE + room * (over / room).tanh()).copysign(sample)
}

struct Waiting {
    packet: Packet,
    /// When it came.
    came: i64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Silent,
    /// The first packets are held back.
    Starting,
    Playing {
        /// The time of the packet to play next.
        next: i64,
        /// How many before it were missing, in a row.
        missing: u32,
        /// How many of those were missing while nothing else was there, so they may still
        /// come.
        awaited: u32,
    },
}

struct Speaker {
    decoder: Decoder,
    /// By time, which doesn't start over here.
    waiting: BTreeMap<i64, Waiting>,
    /// The time of the packet that came last.
    latest: Option<i64>,
    /// The time from which on packets are still of use, if nothing plays.
    from: i64,
    phase: Phase,
    /// What's to be played before the next packet.
    ready: VecDeque<f32>,
    /// The last of what was ready, even if it's played: [`HEARD`] samples.
    heard: Vec<f32>,
    /// When each of the last packets came, less its own time.
    trips: VecDeque<i64>,
    /// How long before they were needed the last packets came.
    early: VecDeque<i64>,
    /// How long packets have to be held back.
    delay: i64,
    /// The share of packets that are missing when they're needed.
    loss: f32,
    /// What it's multiplied with now, and what with soon.
    level: f32,
    wanted_level: f32,
}

impl Speaker {
    fn new() -> Self {
        Self {
            decoder: Decoder::new(RATE as u32, Channels::Mono).expect("Opus has this rate"),
            waiting: BTreeMap::new(),
            latest: None,
            from: i64::MIN,
            phase: Phase::Silent,
            ready: VecDeque::new(),
            heard: vec![0.0; HEARD],
            trips: VecDeque::new(),
            early: VecDeque::new(),
            delay: FRAME as i64 * 2,
            loss: 0.0,
            level: 1.0,
            wanted_level: 1.0,
        }
    }

    fn add(&mut self, packet: Packet, now: i64) {
        // The time nearest to the last one's that's written like this.
        let latest = self.latest.unwrap_or(packet.time.into());
        let time = latest + i64::from(packet.time.wrapping_sub(latest as u16) as i16);
        self.latest = Some(time);

        if !packet.held {
            self.learn(now - time * FRAME as i64);
        }
        if let Phase::Playing {
            next,
            missing,
            awaited,
        } = &mut self.phase
        {
            let late = *next - time;
            if late > LONGEST_GAP {
                // It's not late: the other side's clock was set anew.
                self.waiting.clear();
                self.phase = Phase::Silent;
            } else if late > 0 {
                if late > i64::from(*awaited) {
                    return; // something after it was played already
                }
                // Nothing was, so go on from here. From now on there's more time.
                *next = time;
                *missing -= late as u32;
                *awaited -= late as u32;
            }
        } else if (1..=LONGEST_GAP).contains(&self.from.saturating_sub(time)) {
            return;
        }
        if let Phase::Playing { next, .. } = self.phase {
            let early = (time - next) * FRAME as i64 + self.ready.len() as i64;
            push(&mut self.early, RECENT, early);
        }
        self.waiting.insert(time, Waiting { packet, came: now });
        if self.waiting.len() > MOST_WAITING {
            self.waiting.pop_first();
        }
    }

    /// Finds out how long packets have to be held back.
    fn learn(&mut self, trip: i64) {
        // When the other side's clock was set anew, what came before tells nothing.
        if self
            .trips
            .back()
            .is_some_and(|t| (trip - t).abs() > RATE as i64)
        {
            self.trips.clear();
        }
        push(&mut self.trips, REMEMBERED, trip);
        let mut trips: Vec<_> = self.trips.iter().copied().collect();
        let last = trips.len() - 1;
        let in_time = (last as f32 * (1.0 - TOO_LATE)).ceil() as usize;
        let (_, slow, _) = trips.select_nth_unstable(in_time);
        let slow = *slow;
        let fastest = self.trips.iter().min().expect("there's this one");
        let mut delay = slow - fastest;
        if self.loss > 0.01 {
            // A packet tells a bit about the one before it, if it's here soon enough.
            delay += FRAME as i64;
        }
        self.delay = delay.clamp(FRAME as i64 / 2, LONGEST_DELAY);
    }

    fn set_level(&mut self, level: f32) {
        self.wanted_level = level;
        if !matches!(self.phase, Phase::Playing { .. }) && self.ready.is_empty() {
            self.level = level; // nothing is heard that it could cut
        }
    }

    /// Adds what this person says to `out`.
    fn play(&mut self, out: &mut [f32], now: i64) {
        while self.ready.len() < out.len() && self.prepare(now) {}
        let count = self.ready.len().min(out.len());
        for (out, sample) in out.iter_mut().zip(self.ready.drain(..count)) {
            // In steps too small to hear.
            let step = self.wanted_level - self.level;
            self.level += step.clamp(-1.0 / SEAM as f32, 1.0 / SEAM as f32);
            *out += sample * self.level;
        }
    }

    /// Gets more ready. `false` if there's nothing to play now.
    fn prepare(&mut self, now: i64) -> bool {
        match self.phase {
            Phase::Silent => {
                if self.waiting.is_empty() {
                    return false;
                }
                self.phase = Phase::Starting;
                self.prepare(now)
            }
            Phase::Starting => {
                let Some((&first, _)) = self.waiting.first_key_value() else {
                    self.phase = Phase::Silent;
                    return false;
                };
                // How early each would have been, starting now.
                let early = |(time, waiting): (&i64, &Waiting)| {
                    (time - first) * FRAME as i64 + now - waiting.came
                };
                let early: Vec<_> = self.waiting.iter().map(early).collect();
                if early.iter().max() < Some(&self.delay) {
                    return false;
                }
                self.early = early.into();
                self.heard.fill(0.0);
                self.phase = Phase::Playing {
                    next: first,
                    missing: 0,
                    awaited: 0,
                };
                true
            }
            Phase::Playing {
                next,
                missing,
                awaited,
            } => {
                if let Some(Waiting { packet, .. }) = self.waiting.remove(&next) {
                    self.from = next + 1;
                    self.phase = match packet.last {
                        true => Phase::Silent,
                        false => Phase::Playing {
                            next: next + 1,
                            missing: 0,
                            awaited: 0,
                        },
                    };
                    self.loss -= self.loss * 0.01;
                    if !packet.opus.is_empty() {
                        let mut frame = self
                            .decode(&packet.opus, DecodeMode::Normal)
                            .unwrap_or_else(|| vec![0.0; FRAME]);
                        if missing > 0 {
                            self.mend(&mut frame);
                        }
                        self.catch_up(&mut frame);
                        self.get_ready(&frame);
                    }
                    return true;
                }
                let following = self.waiting.first_key_value().map(|(time, _)| *time);
                if following.map_or(missing >= MOST_CONCEALED, |f| f - next > LONGEST_GAP) {
                    self.from = next - i64::from(awaited);
                    self.phase = Phase::Silent;
                    return true;
                }
                // The next packet tells something about this one.
                let following_packet = self.waiting.get(&(next + 1));
                let opus = following_packet.map(|w| w.packet.opus.clone());
                let restored = opus.and_then(|opus| self.decode(&opus, DecodeMode::Fec));
                let frame = match restored {
                    Some(mut frame) => {
                        if missing > 0 {
                            self.mend(&mut frame);
                        }
                        frame
                    }
                    None => self.make_up(missing),
                };
                self.get_ready(&frame);
                self.loss += (1.0 - self.loss) * 0.01;
                self.phase = Phase::Playing {
                    next: next + 1,
                    missing: missing + 1,
                    awaited: if following.is_none() { awaited + 1 } else { 0 },
                };
                true
            }
        }
    }

    /// `None` if it's nonsense, or not as long as it has to be.
    fn decode(&mut self, opus: &[u8], mode: DecodeMode) -> Option<Vec<f32>> {
        // (Without any, the decoder would make something up. It's not good at that.)
        if opus.is_empty() {
            return None;
        }
        let mut frame = vec![0.0; FRAME];
        let decoded = self.decoder.decode_float(opus, &mut frame, mode);
        matches!(decoded, Ok(FRAME)).then_some(frame)
    }

    fn get_ready(&mut self, frame: &[f32]) {
        self.ready.extend(frame);
        self.heard.extend(frame);
        self.heard.drain(..self.heard.len() - HEARD);
    }

    /// Something like what's missing, after that many that were missing too.
    fn make_up(&self, missing: u32) -> Vec<f32> {
        let left = MOST_CONCEALED.saturating_sub(missing) as f32;
        if left == 0.0 {
            return vec![0.0; FRAME];
        }
        // Each starts as loud as the one before ended.
        let faded = |(i, sample): (usize, f32)| sample * (1.0 - i as f32 / FRAME as f32 / left);
        go_on(&self.heard, FRAME)
            .into_iter()
            .enumerate()
            .map(faded)
            .collect()
    }

    /// Lets `frame` begin with what was made up before it.
    fn mend(&self, frame: &mut [f32]) {
        for (i, made_up) in go_on(&self.heard, SEAM).into_iter().enumerate() {
            let real = i as f32 / SEAM as f32;
            frame[i] = made_up * (1.0 - real) + frame[i] * real;
        }
    }

    /// Shortens `frame` if packets are held back longer than needed.
    fn catch_up(&mut self, frame: &mut Vec<f32>) {
        let spare = self
            .early
            .iter()
            .max()
            .map_or(0, |early| early - self.delay);
        if spare < SPARE {
            return;
        }
        let removed = shorten(frame, spare as usize) as i64;
        for early in &mut self.early {
            *early -= removed;
        }
    }
}

fn push(last: &mut VecDeque<i64>, most: usize, value: i64) {
    if last.len() == most {
        last.pop_front();
    }
    last.push_back(value);
}

fn energy(samples: &[f32]) -> f32 {
    samples.iter().map(|x| x * x).sum()
}

/// Which of `lags` gives what's most like `sound`, and how much: 1 if it's the same.
fn most_alike<'a>(
    sound: &[f32],
    lags: RangeInclusive<usize>,
    at: impl Fn(usize) -> &'a [f32],
) -> (f32, usize) {
    let loud = energy(sound);
    let likeness = |lag| {
        let other = at(lag);
        let both: f32 = sound.iter().zip(other).map(|(a, b)| a * b).sum();
        (
            both / (loud * energy(other)).sqrt().max(f32::MIN_POSITIVE),
            lag,
        )
    };
    let best = lags.map(likeness).max_by(|(a, _), (b, _)| a.total_cmp(b));
    best.expect("there are some")
}

/// Goes on from `heard` for `count` samples, by repeating how it ended.
pub fn go_on(heard: &[f32], count: usize) -> Vec<f32> {
    let start = heard.len();
    let end = &heard[start - COMPARED..];
    let before = |lag| &heard[start - COMPARED - lag..start - lag];
    let (_, lag) = most_alike(end, SHORTEST..=FRAME, before);
    // It's never quite the same, so it's shifted to where it's to go on at first.
    let step = heard[start - 1] - heard[start - 1 - lag];
    let mut sound = heard[start - lag..].to_vec();
    for i in lag..lag + count {
        sound.push(sound[i - lag]);
    }
    let shifted = |(i, sample)| sample + step * (1.0 - i as f32 / SEAM as f32).max(0.0);
    sound[..count]
        .iter()
        .copied()
        .enumerate()
        .map(shifted)
        .collect()
}

/// Removes up to `most` samples from `frame` where it repeats itself, as voices do, so that
/// the pitch stays the same. Returns how many it removed: none if it doesn't.
fn shorten(frame: &mut Vec<f32>, most: usize) -> usize {
    const BLEND: usize = COMPARED;
    const QUIET: f32 = 0.003;
    const ALIKE: f32 = 0.5;

    let longest = most.min(FRAME - BLEND);
    if longest < SHORTEST || frame.len() != FRAME {
        return 0;
    }
    let lag = if energy(frame) < QUIET * QUIET * FRAME as f32 {
        longest
    } else {
        let after = |lag| &frame[lag..lag + BLEND];
        let (likeness, lag) = most_alike(&frame[..BLEND], SHORTEST..=longest, after);
        if likeness < ALIKE {
            return 0;
        }
        lag
    };
    for i in 0..BLEND {
        let later = i as f32 / BLEND as f32;
        frame[i] = frame[i] * (1.0 - later) + frame[i + lag] * later;
    }
    frame.drain(BLEND..BLEND + lag);
    lag
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use ropus::{Application, Encoder};

    const ZOE: SessionId = SessionId(1);
    const FRAME_I: i64 = FRAME as i64;

    /// Something like a voice at 120 Hz that never stops, in packets that arrive as soon as
    /// they can.
    fn voice(count: u16, start: u16) -> Vec<(i64, Packet)> {
        let builder = Encoder::builder(RATE as u32, Channels::Mono, Application::Voip);
        let mut encoder = builder.build().unwrap();
        let sample = |i: usize| {
            let turn = (i % 400) as f32 / 400.0 * std::f32::consts::TAU;
            (1..8)
                .map(|n| (turn * n as f32).sin() / n as f32)
                .sum::<f32>()
                * 0.2
        };
        let packet = |i: u16| {
            let from = i as usize * FRAME;
            let frame: Vec<_> = (from..from + FRAME).map(sample).collect();
            let mut opus = [0; 500];
            let length = encoder.encode_float(&frame, &mut opus).unwrap();
            let packet = Packet {
                time: start.wrapping_add(i),
                last: i == count - 1,
                held: false,
                opus: Bytes::copy_from_slice(&opus[..length]),
            };
            ((i64::from(i) + 1) * FRAME_I, packet)
        };
        (0..count).map(packet).collect()
    }

    struct Heard {
        /// When the sound started and ended.
        start: i64,
        end: i64,
        /// The longest silence in between.
        gap: i64,
    }

    fn play(listener: &mut Listener, mut arrivals: Vec<(i64, Packet)>) -> Heard {
        arrivals.sort_by_key(|(at, _)| *at);
        let from = listener.clock;
        let until = arrivals.last().unwrap().0 + RATE as i64;
        let mut arrivals = arrivals.into_iter().peekable();
        let mut out = Vec::new();
        while (out.len() as i64) < until {
            while let Some((_, packet)) = arrivals.next_if(|(at, _)| *at <= out.len() as i64) {
                listener.add(ZOE, packet);
            }
            let mut block = [0.0; 512];
            listener.play(&mut block);
            out.extend(block);
        }
        assert_eq!(listener.clock - from, out.len() as i64);
        let loud = out.iter().enumerate().filter(|(_, s)| s.abs() > 0.02);
        let loud: Vec<_> = loud.map(|(i, _)| i as i64).collect();
        Heard {
            start: loud[0],
            end: *loud.last().unwrap(),
            gap: loud.windows(2).map(|w| w[1] - w[0]).max().unwrap(),
        }
    }

    const PERIOD: i64 = 400;

    #[test]
    fn a_steady_connection_costs_little_time() {
        let heard = play(&mut Listener::default(), voice(200, 65500));
        // The first packet comes after one frame.
        assert!(heard.start < 4 * FRAME_I, "{}", heard.start);
        assert!(
            (200 * FRAME_I..203 * FRAME_I).contains(&heard.end),
            "{}",
            heard.end
        );
        assert!(heard.gap < PERIOD, "{}", heard.gap);
    }

    #[test]
    fn lost_packets_leave_no_gaps() {
        let mut arrivals = voice(200, 0);
        let mut i = 0;
        arrivals.retain(|_| {
            i += 1;
            i % 10 != 5 && i % 50 != 6
        });
        let heard = play(&mut Listener::default(), arrivals);
        assert!(heard.gap < PERIOD, "{}", heard.gap);
        assert!(
            (200 * FRAME_I..205 * FRAME_I).contains(&heard.end),
            "{}",
            heard.end
        );
    }

    #[test]
    fn what_comes_late_is_played_and_the_time_made_up_for() {
        let stall = 12 * FRAME_I;
        let mut arrivals = voice(400, 0);
        for (at, _) in &mut arrivals[100..112] {
            *at = (*at).max(101 * FRAME_I + stall);
        }
        let heard = play(&mut Listener::default(), arrivals);
        // Silent for as long as it took, less what's made up, which fades away.
        assert!((stall / 3..stall).contains(&heard.gap), "{}", heard.gap);
        assert!(heard.end < 410 * FRAME_I, "{}", heard.end / FRAME_I);
    }

    #[test]
    fn uneven_packets_are_evened_out() {
        let mut listener = Listener::default();
        let uneven = |start| {
            let mut arrivals = voice(300, start);
            for (i, (at, _)) in arrivals.iter_mut().enumerate() {
                *at += (i as i64 * 7919) % (3 * FRAME_I);
            }
            arrivals
        };
        play(&mut listener, uneven(0));
        // It knows the connection now.
        let heard = play(&mut listener, uneven(300 + 50));
        assert!(heard.gap < PERIOD, "{}", heard.gap);
        assert!(heard.end < 307 * FRAME_I, "{}", heard.end / FRAME_I);
    }

    #[test]
    fn talking_again_is_heard_whenever_that_is() {
        let mut listener = Listener::default();
        let mut cut_off = voice(50, 0);
        cut_off.pop();
        let heard = play(&mut listener, cut_off.clone());
        assert!(heard.end < 57 * FRAME_I, "{}", heard.end / FRAME_I);
        // The same again is nothing new.
        let (_, stale) = cut_off.pop().unwrap();
        listener.add(ZOE, stale);
        assert!(listener.speakers[&ZOE].waiting.is_empty());
        for start in [100, 20_000, 60_000, 40_000] {
            let heard = play(&mut listener, voice(50, start));
            assert!(heard.gap < PERIOD, "{start}: {}", heard.gap);
            assert!(heard.end - heard.start > 47 * FRAME_I, "{start}");
        }
    }

    #[test]
    fn nonsense_is_silence() {
        let mut listener = Listener::default();
        for time in 0..500 {
            let length = usize::from(time) % 60;
            let opus: Vec<_> = (0..length)
                .map(|i| (i * 37 + length) as u8 ^ time as u8)
                .collect();
            listener.add(
                ZOE,
                Packet {
                    time,
                    last: time % 7 == 0,
                    held: false,
                    opus: opus.into(),
                },
            );
            let mut out = [0.0; FRAME];
            listener.play(&mut out);
            assert!(out.iter().all(|s| s.abs() <= 1.0));
        }
    }

    #[test]
    fn nothing_piles_up_while_nothing_is_played() {
        let mut listener = Listener::default();
        for (_, packet) in voice(500, 0) {
            listener.add(ZOE, packet);
        }
        assert_eq!(listener.speakers[&ZOE].waiting.len(), MOST_WAITING);
    }

    #[test]
    fn voices_are_as_loud_as_wanted_without_clicks() {
        let loudest = |level: f32| {
            let mut listener = Listener::default();
            let mut heard: Vec<f32> = Vec::new();
            for (_, packet) in voice(50, 0) {
                listener.add(ZOE, packet);
                listener.set_level(ZOE, level);
                let mut out = [0.0; FRAME];
                listener.play(&mut out);
                heard.extend(out);
            }
            heard.iter().fold(0.0, |most: f32, s| most.max(s.abs()))
        };
        let (full, half) = (loudest(1.0), loudest(0.5));
        assert!(
            full > 0.1 && (half / full - 0.5).abs() < 0.01,
            "{full} {half}"
        );
        assert_eq!(loudest(0.0), 0.0, "not even the start is heard");

        // It changes over 5 ms.
        let mut speaker = Speaker::new();
        speaker.phase = Phase::Playing {
            next: 0,
            missing: 0,
            awaited: 0,
        };
        speaker.ready = vec![1.0; FRAME].into();
        speaker.set_level(0.0);
        let mut out = [0.0; FRAME];
        speaker.play(&mut out, 0);
        assert!(out.windows(2).all(|w| (w[0] - w[1]).abs() < 0.01));
        assert!(out[0] > 0.9 && out[SEAM + 1] == 0.0);
    }

    #[test]
    fn what_is_made_up_goes_on_like_before_and_fades() {
        let mut arrivals = voice(60, 0);
        arrivals.truncate(50);
        let mut speaker = Speaker::new();
        for (_, packet) in arrivals {
            speaker.add(packet, 0);
            speaker.prepare(0);
        }
        while !matches!(speaker.phase, Phase::Playing { next: 50, .. }) {
            assert!(speaker.prepare(0));
        }
        let loud = |s: &[f32]| (energy(s) / s.len() as f32).sqrt();
        let before = loud(&speaker.heard[FRAME..]);
        let mut louds = Vec::new();
        for _ in 0..MOST_CONCEALED {
            let last = *speaker.heard.last().unwrap();
            assert!(speaker.prepare(0));
            let frame = &speaker.heard[FRAME..];
            assert!((frame[0] - last).abs() < 0.1, "{last} {}", frame[0]);
            louds.push(loud(frame) / before);
        }
        assert!(louds[0] > 0.7 && louds[4] < 0.3, "{louds:?}");
        assert!(louds.is_sorted_by(|a, b| a > b), "{louds:?}");
        assert!(speaker.heard.last().unwrap().abs() < 0.001);
        speaker.prepare(0);
        assert_eq!(speaker.phase, Phase::Silent);
    }

    #[test]
    fn shortening_keeps_the_pitch() {
        let wave = |i: usize| (i as f32 / 300.0 * std::f32::consts::TAU).sin();
        let mut frame: Vec<_> = (0..FRAME).map(wave).collect();
        assert_eq!(shorten(&mut frame, 450), 300);
        assert_eq!(frame.len(), FRAME - 300);
        for (i, sample) in frame.iter().enumerate() {
            assert!((sample - wave(i)).abs() < 0.01, "{i}");
        }
        assert_eq!(shorten(&mut vec![0.0; FRAME], 450), 450);
    }
}
