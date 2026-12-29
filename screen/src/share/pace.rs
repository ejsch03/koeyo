//! When pictures go out.

use koeyo_common::time::{Duration, Instant};

/// How long a picture must stay the same before it's sent again: longer than the time
/// between two pictures of any film, so those aren't repeated in between.
const STILL_AFTER: Duration = Duration::from_millis(50);

/// A still picture is sent this often at least. A viewer notices the loss of one by the next
/// one it gets, so the last of a movement needs followers...
const LEAST_REPEATS: u32 = 3;

/// ...and repeats go on until the picture is good: after a big change, one picture's share
/// of the bitrate only buys a rough one. They end this long after the last change, good or
/// not: the picture may be too detailed for the bitrate.
const REFINE_LIMIT: Duration = Duration::from_secs(3);

/// How often a still picture is sent after all that, so a viewer that lost the end of it
/// can tell.
const KEEPALIVE: Duration = Duration::from_millis(500);

/// Pictures sent only to repair a still one follow each other at least this far apart.
const REPAIR_SPACING: Duration = Duration::from_millis(16);

/// Many apps don't show pictures as regularly as they're meant to be. So if there were fewer
/// than wanted before, this many may follow each other faster.
const BURST: f64 = 2.25;

/// There may be this many times as many pictures as wanted. Else one of a screen's would be left
/// out now and then, as it's never exactly as fast as it says.
const EXCESS: f64 = 1.015;

/// Pictures that come as regularly as the screen shows them may be this late.
const LATE: Duration = Duration::from_millis(1);

/// Decides when pictures go out: new ones as they come, though not faster than wanted, and
/// again while they don't change.
pub struct Pace {
    /// The time between two new pictures, if there are as many as wanted.
    interval: Duration,
    /// When the next new picture would go out if all were that far apart.
    slot: Option<Instant>,
    /// When the last one came, and how long after the one before.
    came: Option<Instant>,
    gap: Duration,
    /// When the picture was last sent anew (or rebuilt from nothing, for a repair).
    changed: Option<Instant>,
    /// When anything was last sent.
    sent: Option<Instant>,
    repeats: u32,
    good: bool,
}

/// What a picture was sent for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// It changed.
    Changed,
    /// Viewers had lost some of it, or just came.
    Repaired,
    /// It stayed the same.
    Repeated,
}

impl Pace {
    pub const fn new(interval: Duration) -> Self {
        Self {
            interval,
            slot: None,
            came: None,
            gap: Duration::ZERO,
            changed: None,
            sent: None,
            repeats: 0,
            good: false,
        }
    }

    /// Counts a new picture, whether it's sent or not.
    pub fn came(&mut self, at: Instant) {
        let gap = self.came.map(|last| at.saturating_duration_since(last));
        self.gap = gap.unwrap_or(self.interval).min(self.interval);
        self.came = Some(at);
    }

    /// Counts a picture sent at `now`. It's `good` if sending it again would add nothing
    /// visible.
    pub fn sent(&mut self, now: Instant, why: Why, good: bool) {
        match why {
            Why::Changed => {
                let slot = self.slot.map_or(now, |slot| slot.max(now));
                self.slot = Some(slot + self.interval.div_f64(EXCESS));
                self.changed = Some(now);
                self.repeats = 0;
            }
            // The picture starts over, and has been still already.
            Why::Repaired => {
                self.changed = Some(now);
                self.repeats = 1;
            }
            Why::Repeated => self.repeats += 1,
        }
        self.sent = Some(now);
        self.good = good;
    }

    /// When the next one is due if no new picture comes: `now` at the earliest.
    ///
    /// A new picture that came at some time may be `waiting`, and viewers for a `repair` (from
    /// the given time on). `frame` is the time a picture's share of the bitrate is meant for.
    pub fn due(
        &self,
        now: Instant,
        waiting: Option<Instant>,
        repair: Option<Instant>,
        frame: Duration,
    ) -> Instant {
        let (Some(sent), Some(changed)) = (self.sent, self.changed) else {
            return now;
        };
        let refining = !self.good && sent - changed < REFINE_LIMIT;
        let due = if let Some(came) = waiting {
            let slot = self.slot.unwrap_or(now);
            let free = slot.checked_sub(self.interval.mul_f64(BURST));
            match free {
                // Too many came, so one is left out: this, if there's another as soon as it
                // would have to be sent. That's newer.
                Some(free) if came < free => free + self.gap + LATE,
                _ => now,
            }
        } else if self.repeats == 0 {
            changed + STILL_AFTER
        } else if self.repeats < LEAST_REPEATS || refining {
            sent + frame.max(self.interval)
        } else {
            sent + KEEPALIVE
        };
        let due = match repair {
            Some(repair) => due.min(repair.max(sent + REPAIR_SPACING)),
            None => due,
        };
        due.max(now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);
    /// At 125 per second.
    const FRAME: Duration = Duration::from_millis(8);

    /// Sends what's due until `end`, which is good or not; returns when, in ms after `start`.
    fn run(
        pace: &mut Pace,
        start: Instant,
        end: Duration,
        good: impl Fn(usize) -> bool,
    ) -> Vec<u128> {
        let (mut times, mut now) = (Vec::new(), start);
        loop {
            now = pace.due(now, None, None, FRAME);
            if now >= start + end {
                return times;
            }
            times.push((now - start).as_millis());
            pace.sent(now, Why::Repeated, good(times.len()));
        }
    }

    #[test]
    fn the_first_is_due_at_once() {
        let (pace, now) = (Pace::new(FRAME), Instant::now());
        assert_eq!(pace.due(now, Some(now), Some(now + 1000 * MS), FRAME), now);
        assert_eq!(pace.due(now, None, None, FRAME), now);
    }

    #[test]
    fn a_still_picture_is_repeated_until_good() {
        let (mut pace, start) = (Pace::new(FRAME), Instant::now());
        pace.sent(start, Why::Changed, false);
        // Good from the tenth repeat on; then only now and then.
        let times = run(&mut pace, start, 1300 * MS, |n| n >= 10);
        let refined: Vec<u128> = (0..10).map(|i| 50 + 8 * i).collect();
        assert_eq!(times[..10], refined);
        assert_eq!(times[10..], [622, 1122]);
    }

    #[test]
    fn a_good_picture_is_repeated_a_little() {
        let (mut pace, start) = (Pace::new(FRAME), Instant::now());
        pace.sent(start, Why::Changed, true);
        assert_eq!(run(&mut pace, start, 600 * MS, |_| true), [50, 58, 66, 566]);
    }

    /// Sends pictures that come at these times, in µs, if 72 per second are wanted. Returns how
    /// long each waited that went out, and when it did.
    fn follow(times: impl Iterator<Item = u64>) -> Vec<(Duration, Duration)> {
        let us = Duration::from_micros;
        let mut pace = Pace::new(Duration::from_secs(1) / 72);
        let start = Instant::now();
        let (mut waiting, mut sent) = (None::<Instant>, Vec::new());
        for time in times
            .map(|time| start + us(time))
            .chain([start + us(1 << 40)])
        {
            // The one before goes out, unless this one comes first.
            if let Some(came) = waiting {
                let due = pace.due(came, waiting, None, FRAME);
                if due < time {
                    sent.push((due - came, due - start));
                    pace.sent(due, Why::Changed, false);
                }
            }
            pace.came(time);
            waiting = Some(time);
        }
        sent
    }

    /// What comes when a screen at 144 Hz shows pictures at these times, in refreshes.
    fn shown(refreshes: impl Iterator<Item = u64>) -> impl Iterator<Item = u64> {
        refreshes.map(|n| n * 1_000_000 / 144)
    }

    #[test]
    fn what_is_not_too_much_waits_for_nothing() {
        let at_once = |sent: &[(Duration, Duration)]| sent.iter().all(|s| s.0.is_zero());
        // As many as wanted.
        let sent = follow(shown((0..7200).map(|i| i * 2)));
        assert_eq!((sent.len(), at_once(&sent)), (7200, true));
        // A film at 60 fps, of which some are shown too early or too late.
        let uneven = [0, 1, 0, 1, 1, 0, 0, 1, 0, 0, 1];
        let film = (0..6000).map(|i| i as u64 * 144 / 60 + uneven[i % uneven.len()]);
        let sent = follow(shown(film));
        assert_eq!((sent.len(), at_once(&sent)), (6000, true));
    }

    #[test]
    fn too_many_are_thinned_out_evenly() {
        // All that the screen shows: every second one goes out, at once.
        // (The last one waits whether there's another.)
        let mut sent = follow(shown(0..14_400));
        sent.pop();
        assert!(sent.iter().all(|s| s.0.is_zero()));
        assert!((7200..7350).contains(&sent.len()), "{}", sent.len());
        let apart = sent.windows(2).map(|w| (w[1].1 - w[0].1).as_micros());
        assert!(apart.max().unwrap() < 15_000);
        // While screens are off, they aren't as regular.
        let sent = follow((0..1000).map(|i| i * 10_000));
        assert!((715..=745).contains(&sent.len()), "{}", sent.len());
    }

    #[test]
    fn the_last_of_too_many_goes_out_too() {
        // However many there are in a row.
        for n in 1..40 {
            let sent = follow(shown(0..n));
            let (waited, at) = *sent.last().unwrap();
            let came = at - waited;
            assert_eq!(came.as_micros() as u64, (n - 1) * 1_000_000 / 144);
            assert!(waited < Duration::from_millis(22), "{n}: {waited:?}");
        }
    }

    #[test]
    fn refining_ends_even_if_never_good() {
        let (mut pace, start) = (Pace::new(FRAME), Instant::now());
        pace.sent(start, Why::Changed, false);
        let times = run(&mut pace, start, 5000 * MS, |_| false);
        let last = times.windows(2).find(|w| w[1] - w[0] > 8).unwrap()[0];
        assert!((2990..3020).contains(&last), "{last}");
    }

    #[test]
    fn films_are_not_repeated() {
        let (mut pace, start) = (Pace::new(FRAME), Instant::now());
        // 24 fps.
        for i in 0..10 {
            let now = start + i * 1000 * MS / 24;
            assert!(i == 0 || pace.due(now - MS, None, None, FRAME) > now);
            assert!(pace.due(now, Some(now), None, FRAME) <= now);
            pace.sent(now, Why::Changed, false);
        }
    }

    #[test]
    fn repeats_do_not_hold_up_new_pictures() {
        let (mut pace, start) = (Pace::new(FRAME), Instant::now());
        pace.sent(start, Why::Changed, true);
        for i in 0..20 {
            pace.sent(start + (50 + i) * MS, Why::Repeated, true);
        }
        let now = start + 70 * MS;
        assert_eq!(pace.due(now, Some(now), None, FRAME), now);
    }

    #[test]
    fn repairs_go_out_soon() {
        let (mut pace, start) = (Pace::new(FRAME), Instant::now());
        pace.sent(start, Why::Changed, true);
        run(&mut pace, start, 3000 * MS, |_| true);
        let asked = pace.sent.unwrap() + 100 * MS;
        assert_eq!(pace.due(asked, None, Some(asked), FRAME), asked);
        // It starts the picture over: that needs refining again.
        pace.sent(asked, Why::Repaired, false);
        assert_eq!(pace.due(asked, None, None, FRAME), asked + FRAME);
        pace.sent(asked + FRAME, Why::Repeated, true);
        pace.sent(asked + 2 * FRAME, Why::Repeated, true);
        // Asked again right away, it's not sent faster than this.
        let again = asked + 2 * FRAME + MS;
        let due = pace.due(again, None, Some(again), FRAME);
        assert_eq!(due, asked + 2 * FRAME + REPAIR_SPACING);
        // Nor before it may.
        let later = again + 60 * MS;
        assert_eq!(pace.due(again, None, Some(later), FRAME), later);
    }
}
