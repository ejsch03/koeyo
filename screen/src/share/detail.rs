//! Fewer pixels, while there's too little bitrate for all that moves.
//!
//! A bitrate that's plenty for a page of text isn't for a game of the same size, and encoders
//! only get so far by making things blurry. A smaller picture looks better then, and takes
//! less time to get there. Once it's calm, it's back to the whole of it, for text to be sharp.

use super::quality::{LINES, scaled};
use koeyo_common::time::{Duration, Instant};

/// It's judged by what was sent over this long.
const WINDOW: Duration = Duration::from_millis(500);

/// With fewer bits for each pixel than this, moving pictures look bad...
const SHORT: f64 = 0.03;

/// ...with this many, they look fine...
const ENOUGH: f64 = 0.045;

/// ...and with this many, they would in a larger size.
const AMPLE: f64 = 0.06;

/// Pictures that take more than this share of the bitrate need all of it...
const BUSY: f64 = 0.7;

/// ...and with more than this, the encoder can't make them any worse.
const OVER: f64 = 1.3;

/// ...which can't go on when it's this much.
const FAR_OVER: f64 = 1.8;

/// They're calm when they take less than this share.
const CALM: f64 = 0.35;

/// Windows in a row until something changes: to fewer pixels, to more, and to all of them.
const UNTIL_LESS: u32 = 2;
const UNTIL_MORE: u32 = 8;
const UNTIL_ALL: u32 = 3;

/// How much of the picture's detail is left.
pub struct Detail {
    /// The shorter side of the picture. 0: all there is.
    lines: u16,
    /// The window: since when, and what was sent in it.
    since: Option<Instant>,
    bytes: usize,
    /// Windows in a row that were short of bitrate, that had ample, and that were calm.
    short: u32,
    ample: u32,
    calm: u32,
}

/// What there is to work with.
#[derive(Clone, Copy, Debug)]
pub struct Budget {
    /// The size that the picture would have.
    pub size: (u32, u32),
    pub fps: u32,
    /// In bits per second.
    pub bitrate: u32,
}

impl Budget {
    /// The bits for each pixel, with so many lines.
    fn per_pixel(&self, lines: u16) -> f64 {
        let (width, height) = scaled(self.size, lines);
        let pixels = f64::from(width) * f64::from(height);
        f64::from(self.bitrate) / (pixels * f64::from(self.fps.max(1)))
    }
}

impl Detail {
    pub const fn new() -> Self {
        Self {
            lines: 0,
            since: None,
            bytes: 0,
            short: 0,
            ample: 0,
            calm: 0,
        }
    }

    /// The most lines that the picture is to have. 0 is for no limit.
    pub const fn lines(&self) -> u16 {
        self.lines
    }

    /// Takes what a picture sent at `now` has. Returns whether the size is to change.
    pub fn sent(&mut self, now: Instant, bytes: usize, budget: Budget) -> bool {
        let since = *self.since.get_or_insert(now);
        self.bytes += bytes;
        let elapsed = now - since;
        if elapsed < WINDOW {
            return false;
        }
        let used = self.bytes as f64 * 8.0 / elapsed.as_secs_f64() / f64::from(budget.bitrate);
        (self.since, self.bytes) = (Some(now), 0);

        // All there are below the picture's own size, and that.
        let own = budget.size.0.min(budget.size.1);
        let smaller = LINES
            .iter()
            .copied()
            .filter(|&lines| u32::from(lines) < own);
        let now_at = if self.lines == 0 {
            u16::MAX
        } else {
            self.lines
        };
        let count = |yes: bool, so_far: u32| if yes { so_far + 1 } else { 0 };

        let over = used > OVER;
        let short = over || used > BUSY && budget.per_pixel(self.lines) < SHORT;
        self.short = count(short, self.short);
        if used > FAR_OVER {
            self.short = UNTIL_LESS;
        }
        self.calm = count(used < CALM, self.calm);
        let next = smaller.clone().rev().find(|&lines| lines > now_at);
        let next = next.unwrap_or(0);
        let ample = used < OVER && budget.per_pixel(next) >= AMPLE;
        self.ample = count(ample, self.ample);

        let lines = if self.short >= UNTIL_LESS {
            let mut fewer = smaller.filter(|&lines| lines < now_at);
            let enough = fewer
                .clone()
                .find(|&lines| budget.per_pixel(lines) >= ENOUGH);
            enough.or_else(|| fewer.next_back())
        } else if self.lines == 0 {
            None
        } else if self.calm >= UNTIL_ALL {
            Some(0)
        } else {
            (self.ample >= UNTIL_MORE).then_some(next)
        };
        let Some(lines) = lines.filter(|&lines| lines != self.lines) else {
            return false;
        };
        // What's sent at first is a keyframe, which says nothing.
        *self = Self {
            lines,
            since: Some(now + WINDOW / 2),
            ..Self::new()
        };
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: (u32, u32) = (1920, 1080);

    /// Sends 60 pictures per second that take this share of the bitrate; returns the sizes
    /// it went through, and after how many seconds.
    fn run(
        detail: &mut Detail,
        start: Instant,
        secs: u32,
        bitrate: u32,
        share: f64,
    ) -> Vec<(u16, u32)> {
        let budget = Budget {
            size: FULL,
            fps: 60,
            bitrate,
        };
        let bytes = (f64::from(bitrate) / 60.0 / 8.0 * share) as usize;
        (0..secs * 60)
            .filter_map(|i| {
                let now = start + Duration::from_secs(1) * i / 60;
                let changed = detail.sent(now, bytes, budget);
                changed.then_some((detail.lines(), i / 60))
            })
            .collect()
    }

    #[test]
    fn there_is_less_while_it_is_too_much() {
        let (mut detail, start) = (Detail::new(), Instant::now());
        let at = |secs| start + Duration::from_secs(secs);
        assert_eq!(run(&mut detail, at(0), 10, 6_000_000, 0.95), []);
        // The connection takes less. (It's down to what that's enough for at once.)
        assert_eq!(run(&mut detail, at(10), 10, 2_500_000, 0.95), [(720, 0)]);
        // It takes more again, a bit at first.
        assert_eq!(run(&mut detail, at(20), 10, 3_000_000, 0.95), []);
        let back = run(&mut detail, at(30), 12, 9_000_000, 0.95);
        assert_eq!(back.iter().map(|b| b.0).collect::<Vec<_>>(), [900, 0]);
    }

    #[test]
    fn it_is_whole_again_once_it_is_calm() {
        let (mut detail, start) = (Detail::new(), Instant::now());
        assert_eq!(run(&mut detail, start, 5, 2_000_000, 0.9).len(), 1);
        let calm = start + Duration::from_secs(5);
        assert_eq!(run(&mut detail, calm, 5, 2_000_000, 0.1), [(0, 1)]);
        // Still pictures take hardly anything, however many pixels there are.
        let still = start + Duration::from_secs(10);
        assert_eq!(run(&mut detail, still, 20, 1_000_000, 0.02), []);
    }

    #[test]
    fn what_cannot_get_worse_gets_smaller() {
        let (mut detail, start) = (Detail::new(), Instant::now());
        // There would be enough for usual pictures.
        let sizes = run(&mut detail, start, 2, 5_000_000, 1.6);
        assert_eq!(sizes[0].0, 900);
        let sizes = run(
            &mut detail,
            start + Duration::from_secs(2),
            20,
            500_000,
            1.6,
        );
        assert_eq!(sizes.last().unwrap().0, 360, "{sizes:?}");
    }
}
