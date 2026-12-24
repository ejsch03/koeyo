//! Keeps whoever shares their screen from sending faster than the network can carry.
//!
//! A stream that outgrows the slowest link on its way fills that link's buffer, and every
//! picture then waits in it: they come late long before any are lost. So viewers watch for
//! queues ([`Meter`]). Each packet carries the time it was sent; how long it took to arrive,
//! minus the least any took, is how long it waited in queues. Every [`INTERVAL`] a viewer
//! reports that and the rate at which packets arrived, and the sharer sets its bitrate from it
//! ([`RateControl`]): below the rate of arrival once a queue persists, then slowly back up
//! while none does.
//!
//! On the internet, delays jitter by a few milliseconds (Wi-Fi, cable modems), and pictures
//! come in bursts, one or two to a report: so a queue counts once it lasted a few reports,
//! and whether the network carries what's sent is judged over a second of them.
//!
//! (This is remdes's. There's one network between sharer and viewer there, and here there are
//! two, with the server between them, which makes no difference to it.)

use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, mem, time::Duration};

/// How often the viewer reports congestion.
pub const INTERVAL: Duration = Duration::from_millis(50);

/// What the viewer measured over one [`INTERVAL`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Congestion {
    /// Queueing delay that lasted the whole interval (the least any packet waited),
    /// in microseconds.
    pub queue_us: u32,
    /// The rate video packets arrived at, in kilobits per second: what the sharer
    /// compares with the video it sent.
    pub received_kbps: u32,
}

/// The least delay is tracked over two windows this long, so it follows the clocks
/// drifting apart (or the route changing) within ten seconds.
const BASE_WINDOW_US: u64 = 5_000_000;

/// Measures congestion on the viewer's side, from packets as they arrive.
///
/// One-way delays here are offset by the difference between the two clocks, which
/// cancels out: only how they compare to the least one matters.
#[derive(Debug)]
pub struct Meter {
    /// The first delay, on clocks that wrap around (send times do): later ones count from
    /// it, and stay near it.
    first: Option<u32>,
    /// The least delay in the current and the previous window.
    base: [i64; 2],
    /// When the current window started, on the viewer's clock (µs).
    window_start: Option<u64>,
    /// The least delay since the last report.
    least: Option<i64>,
    /// Bytes received since the last report.
    bytes: u64,
    /// When the last report was taken (or the first packet arrived).
    since: Option<u64>,
}

impl Default for Meter {
    fn default() -> Self {
        Self {
            first: None,
            base: [i64::MAX; 2],
            window_start: None,
            least: None,
            bytes: 0,
            since: None,
        }
    }
}

impl Meter {
    /// Counts a packet of `len` bytes sent at `sent_us` on the sharer's clock (wrapping
    /// around) and received at `now_us` on the viewer's. Packets whose bytes shouldn't
    /// count toward the received rate (audio) pass a `len` of 0; their delay still counts.
    pub fn packet(&mut self, now_us: u64, sent_us: u32, len: usize) {
        let delay = (now_us as u32).wrapping_sub(sent_us);
        let first = *self.first.get_or_insert(delay);
        let delay = i64::from(delay.wrapping_sub(first) as i32);
        let start = *self.window_start.get_or_insert(now_us);
        if now_us.saturating_sub(start) >= BASE_WINDOW_US {
            self.base = [i64::MAX, self.base[0]];
            self.window_start = Some(now_us);
        }
        self.base[0] = self.base[0].min(delay);
        self.least = Some(self.least.map_or(delay, |least| least.min(delay)));
        self.bytes += len as u64;
        self.since.get_or_insert(now_us);
    }

    /// What was measured since the last report, or `None` if no packet arrived.
    pub fn report(&mut self, now_us: u64) -> Option<Congestion> {
        let (least, bytes) = (self.least.take(), mem::take(&mut self.bytes));
        let since = self.since.replace(now_us);
        let least = least?;
        let base = self.base[0].min(self.base[1]);
        let elapsed = now_us.saturating_sub(since.unwrap_or(now_us));
        let received_kbps = match elapsed {
            0 => 0,
            elapsed => bytes * 8 * 1000 / elapsed,
        };
        Some(Congestion {
            queue_us: u32::try_from(least.saturating_sub(base)).unwrap_or(u32::MAX),
            received_kbps: u32::try_from(received_kbps).unwrap_or(u32::MAX),
        })
    }
}

/// A queue that lasted [`PERSISTS`] report intervals longer than this is congestion. Delays
/// over Wi-Fi and cable modems jitter by up to about 8 ms.
const QUEUE_TARGET_US: u32 = 10_000;

/// A queue that grew by this much, report after report, while less arrived than was sent,
/// is this stream's: sending more than the link carries.
const OVERFLOW_US: u32 = 3_000;

/// Reports in a row a queue must last to count: one alone is as likely jitter.
const PERSISTS: usize = 3;

/// ...and while the stream sends much less than it may, which it does in bursts that say
/// little about the network, this many, and it must be clear that not all of it arrives.
const PERSISTS_LIMITED: usize = 6;

/// Whether what's sent arrives is judged over this long.
const WINDOW_US: u64 = 1_000_000;

/// ...from at least this many reports.
const JUDGED: usize = 5;

/// A queue counts as draining when it shrank by more than this since the last report.
const DRAIN_MARGIN_US: u32 = 1_000;

/// After congestion the bitrate settles at this share of the video that got through.
const BACKOFF: f64 = 0.85;

/// What's queued by then drains in about this long: it's how late pictures are until it did.
const DRAINS_IN_US: f64 = 300_000.0;

/// How long a lower bitrate gets to take effect before it's lowered again, on top of
/// the queueing delay: packets already queued arrive late regardless.
const HOLD_US: u64 = 200_000;

/// A queue that lasted this many reports in a row is no jitter.
const STANDING: usize = 8;

/// Encoders may take this much more than they're told to, when a picture can't get any worse.
const MOST_OVER: f64 = 2.0;

/// Packets arriving slower than this share of the rate they were sent at means
/// they pile up in a queue: what arrives is all the network carries.
const SATURATED: f64 = 0.9;

/// Sending less video than this share of the bitrate means the picture isn't using it.
const APP_LIMITED: f64 = 0.5;

/// Packet loss above this counts as congestion too: some links drop packets instead of
/// queueing them. Less is left to error correction.
const LOSS_CONGESTION: f64 = 0.10;

/// Packet loss above this keeps the bitrate from rising.
const LOSS_HOLD: f64 = 0.02;

/// What one report says of losses counts for this share: with a low bitrate, it's about so few
/// packets that one of them looks like many.
const LOSS_WEIGHT: f64 = 0.1;

/// While the network's capacity is unknown, the bitrate rises by this share of itself
/// per second.
const GROWTH: f64 = 0.15;

/// Before it's known to be too much for the first time, it doubles every second.
const FIRST_GROWTH: f64 = 1.0;

/// Once the queue of a congestion drained, the bitrate is near the capacity measured then after
/// so many seconds. It gets there fast, stays for longest, and then rises faster and faster, for
/// as long as that isn't too much: the network may carry more by now.
const BACK_AFTER: f64 = 2.0;

/// That's this share of it. Any nearer, and pictures that are larger than others wait for each
/// other.
const NEAR: f64 = 0.95;

/// However fast it rises then, it's by no more than this share of itself per second.
const MOST_GROWTH: f64 = 0.6;

/// Report intervals longer than this (no video for a while) count as this long.
const MAX_STEP_US: u64 = 500_000;

/// The lowest bitrate congestion control goes to, in bits per second.
pub const MIN_BITRATE: u32 = 500_000;

/// What the sharer sent while the viewer measured a report, in bits per second.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sent {
    pub video_bps: f64,
    /// Video, error correction and headers.
    pub total_bps: f64,
}

/// The sharer's side: picks the bitrate to encode at from the viewer's reports.
#[derive(Debug)]
pub struct RateControl {
    max: f64,
    min: f64,
    target: f64,
    /// What it would be if `max` weren't less, if that's known.
    free: Option<f64>,
    /// The video bitrate that got through when the network was last congested.
    capacity: Option<f64>,
    /// Where the bitrate goes once the queue from the last congestion drained.
    settle: Option<f64>,
    /// No lowering before this time, nor raising before the last report came, in
    /// microseconds on the sharer's clock.
    hold_until: u64,
    updated: Option<u64>,
    /// The queueing delay in the last report.
    queue_us: u32,
    /// The share of video in what was last sent.
    video_share: f64,
    /// For how many seconds the bitrate has been rising since then.
    rising: f64,
    /// The share of packets that gets lost, lately.
    loss: f64,
    /// No bitrate was too much so far.
    starting: bool,
    /// The latest reports, covering [`WINDOW_US`].
    samples: VecDeque<Sample>,
}

/// A report, and what was sent while it was measured.
#[derive(Clone, Copy, Debug)]
struct Sample {
    /// How long it covers, in microseconds.
    us: u64,
    queue_us: u32,
    /// Bits that arrived; bits of video sent, and bits sent in all.
    received: f64,
    video: f64,
    sent: f64,
    /// Bits of video that the bitrate allowed for.
    allowed: f64,
}

impl RateControl {
    /// Starts at `max`, the configured bitrate, which it never exceeds.
    pub fn new(max: u32) -> Self {
        let max = f64::from(max.max(1));
        Self {
            max,
            min: f64::from(MIN_BITRATE).min(max),
            target: max,
            free: None,
            capacity: None,
            settle: None,
            hold_until: 0,
            updated: None,
            queue_us: 0,
            video_share: 0.9,
            rising: 0.0,
            loss: 0.0,
            starting: true,
            samples: VecDeque::new(),
        }
    }

    /// Starts at `bitrate`, if that's less.
    pub fn starting_at(self, bitrate: u32) -> Self {
        Self {
            target: self.target.min(f64::from(bitrate)),
            ..self
        }
    }

    /// The bitrate to encode at, in bits per second.
    pub fn bitrate(&self) -> u32 {
        self.target.round() as u32
    }

    /// Never exceeds `max` from now on. A bitrate that was at the highest, so that nothing is
    /// known to be too much for the network, stays there. But if it was less before the highest
    /// was, it's back at that.
    pub fn set_max(&mut self, max: u32) {
        let max = f64::from(max.max(1));
        let free = match self.target < self.max {
            true => Some(self.target),
            false => self.free.take(),
        };
        self.target = free.map_or(max, |free| free.min(max));
        self.free = free.filter(|free| *free > max);
        if self.free.is_none() {
            // It's near what the network carries, if that's known: no time to rise any faster.
            self.rising = self.rising.min(BACK_AFTER);
        }
        self.max = max;
        self.min = f64::from(MIN_BITRATE).min(max);
    }

    /// The queueing delay the viewer last reported, in microseconds.
    pub fn queue_us(&self) -> u32 {
        self.queue_us
    }

    /// Handles a packet loss report, at `now_us`.
    pub fn loss(&mut self, now_us: u64, loss: f32) {
        // (A viewer may say anything.)
        let loss = if loss.is_nan() {
            0.0
        } else {
            f64::from(loss.clamp(0.0, 1.0))
        };
        self.loss += (loss - self.loss) * LOSS_WEIGHT;
        if self.loss > LOSS_CONGESTION && now_us >= self.hold_until {
            self.lower(now_us, self.target * (1.0 - 0.5 * self.loss));
            // What it carried when there was a queue says nothing about this.
            self.capacity = None;
        }
    }

    /// Handles a congestion report, at `now_us`; `sent` is what was sent meanwhile.
    pub fn congestion(&mut self, now_us: u64, report: Congestion, sent: Sent) {
        let elapsed = self
            .updated
            .replace(now_us)
            .map_or(0, |t| now_us.saturating_sub(t))
            .min(MAX_STEP_US);
        if sent.total_bps > 0.0 {
            self.video_share = (sent.video_bps / sent.total_bps).clamp(0.0, 1.0);
        }
        let secs = elapsed as f64 / 1e6;
        self.samples.push_back(Sample {
            us: elapsed,
            queue_us: report.queue_us,
            received: f64::from(report.received_kbps) * 1000.0 * secs,
            video: sent.video_bps * secs,
            sent: sent.total_bps * secs,
            allowed: self.target * secs,
        });
        let mut covered: u64 = self.samples.iter().map(|sample| sample.us).sum();
        while covered.saturating_sub(self.samples[0].us) >= WINDOW_US {
            covered -= self.samples.pop_front().map_or(0, |sample| sample.us);
        }
        let previous = mem::replace(&mut self.queue_us, report.queue_us);
        let queued = report.queue_us > QUEUE_TARGET_US;
        // A shrinking queue is draining after the bitrate dropped: give it time.
        let draining = report.queue_us.saturating_add(DRAIN_MARGIN_US) < previous;

        if !queued {
            if let Some(settle) = self.settle.take() {
                self.target = self.target.max(settle.min(self.max));
            }
            // At first, nobody knows whether it's lost for being too much.
            if !self.is_lossy() || self.starting {
                self.raise(elapsed);
            }
            return;
        }
        if draining || now_us < self.hold_until {
            return;
        }
        let lasted = (self.samples.iter().rev())
            .take_while(|sample| sample.queue_us > QUEUE_TARGET_US)
            .count();
        let limited = self.rates(PERSISTS).1 < APP_LIMITED * self.target;
        let overflowing = self.is_overflowing(lasted.min(PERSISTS_LIMITED));
        // A queue this stream isn't filling, while it's barely sending: someone else's.
        if limited && !overflowing && !self.is_saturated() {
            return;
        }
        let needed = if limited { PERSISTS_LIMITED } else { PERSISTS };
        if lasted < needed {
            return;
        }
        let arrived = |reports| self.rates(reports).0;
        let capacity = match overflowing || lasted >= STANDING {
            // While there was a queue, the link was busy: what arrived is what it carries, for
            // video that takes whatever it takes, not what it was told to.
            true => arrived(needed.max(lasted.min(STANDING))) / self.over(),
            // Bursts arrive unevenly, but the link carried all that over the window.
            false => arrived(needed).max(arrived(usize::MAX)),
        } * self.video_share;
        self.capacity = Some(capacity);
        // Low enough to drain the queue soon, then settle higher.
        let drain = (BACKOFF - f64::from(report.queue_us) / DRAINS_IN_US).max(0.4);
        self.lower(now_us, drain * capacity);
        self.settle = Some(BACKOFF * capacity);
        self.hold_until += u64::from(report.queue_us);
    }

    /// The rates over the latest `reports`, in bits per second: what arrived, and the video
    /// sent.
    fn rates(&self, reports: usize) -> (f64, f64) {
        let latest = || self.samples.iter().rev().take(reports);
        let us: u64 = latest().map(|sample| sample.us).sum();
        let rate = |bits: f64| if us == 0 { 0.0 } else { bits * 1e6 / us as f64 };
        (
            rate(latest().map(|sample| sample.received).sum()),
            rate(latest().map(|sample| sample.video).sum()),
        )
    }

    /// How many times the bitrate the video takes, if that's more.
    fn over(&self) -> f64 {
        let (video, allowed) = (self.samples.iter())
            .fold((0.0, 0.0), |(video, allowed), sample| {
                (video + sample.video, allowed + sample.allowed)
            });
        if allowed > 0.0 {
            (video / allowed).clamp(1.0, MOST_OVER)
        } else {
            1.0
        }
    }

    /// Whether the queue grew all through the latest `reports`, by [`OVERFLOW_US`] at least,
    /// while less arrived than was sent (a report earlier).
    fn is_overflowing(&self, reports: usize) -> bool {
        let latest: Vec<&Sample> = self.samples.iter().rev().take(reports + 1).collect();
        if reports < PERSISTS || latest.len() <= reports {
            return false;
        }
        let growing = latest
            .windows(2)
            .take(reports)
            .all(|w| w[0].queue_us >= w[1].queue_us)
            && latest[0].queue_us >= latest[reports - 1].queue_us.saturating_add(OVERFLOW_US);
        let received: f64 = latest[..reports].iter().map(|sample| sample.received).sum();
        let sent: f64 = latest[1..=reports].iter().map(|sample| sample.sent).sum();
        growing && received < SATURATED * sent
    }

    /// Whether less arrives than is sent, over the window: what arrives in a report was
    /// mostly sent a report before (packets take a while to arrive).
    fn is_saturated(&self) -> bool {
        let n = self.samples.len();
        if n < JUDGED {
            return false;
        }
        let received: f64 = self
            .samples
            .iter()
            .skip(1)
            .map(|sample| sample.received)
            .sum();
        let sent: f64 = self
            .samples
            .iter()
            .take(n - 1)
            .map(|sample| sample.sent)
            .sum();
        received < SATURATED * sent
    }

    fn is_lossy(&self) -> bool {
        self.loss > LOSS_HOLD
    }

    fn lower(&mut self, now_us: u64, to: f64) {
        self.target = to.min(self.target).max(self.min);
        self.starting = false;
        self.rising = 0.0;
        self.hold_until = now_us + HOLD_US;
    }

    /// Raises the bitrate for `elapsed_us` without congestion.
    fn raise(&mut self, elapsed_us: u64) {
        // That the network carries little says nothing about more than what it did already.
        let known = self.capacity.is_some_and(|capacity| self.target < capacity);
        if !known && self.rates(usize::MAX).1 < APP_LIMITED * self.target {
            return;
        }
        let secs = elapsed_us as f64 / 1e6;
        let growth = match self.capacity {
            Some(capacity) => {
                self.rising += secs;
                let to = capacity * back(self.rising);
                (to / self.target - 1.0).clamp(0.0, MOST_GROWTH * secs)
            }
            None if self.starting && !self.is_lossy() => FIRST_GROWTH * secs,
            None => GROWTH * secs,
        };
        self.target = (self.target * (1.0 + growth)).min(self.max);
    }
}

/// How many times the capacity the bitrate may be, after rising for so many `seconds`.
fn back(seconds: f64) -> f64 {
    NEAR + (NEAR - BACKOFF) * (seconds / BACK_AFTER - 1.0).powi(3)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1000;

    /// Feeds a frame of `packets` 1200-byte packets, sent at `sent_ms`, which all
    /// took `delay_ms` to arrive. The sharer's clock is far ahead of the viewer's, and
    /// its send times wrap around 5 seconds in.
    fn frame(meter: &mut Meter, sent_ms: u64, delay_ms: u64, packets: usize) {
        const OFFSET_US: u64 = (987 << 32) + u32::MAX as u64 - 5_000_000;
        let sent_us = (sent_ms * MS + OFFSET_US) as u32;
        for _ in 0..packets {
            meter.packet((sent_ms + delay_ms) * MS, sent_us, 1200);
        }
    }

    #[test]
    fn meter_measures_queueing_delay_and_rate() {
        let mut meter = Meter::default();
        // 60 fps, 10 packets a frame: 5.76 Mbps.
        for i in 0..6 {
            frame(&mut meter, 1000 + i * 50 / 3, 2, 10);
        }
        let report = meter.report(1100 * MS).unwrap();
        assert_eq!(report.queue_us, 0);
        assert!((5000..6000).contains(&report.received_kbps), "{report:?}");

        // A queue builds up.
        for (i, delay) in [10, 14, 18, 22, 26, 30].into_iter().enumerate() {
            frame(&mut meter, 1100 + i as u64 * 50 / 3, delay, 10);
        }
        assert_eq!(meter.report(1200 * MS).unwrap().queue_us, 8 * MS as u32);
    }

    #[test]
    fn meter_ignores_short_delay_spikes() {
        let mut meter = Meter::default();
        frame(&mut meter, 0, 2, 1);
        frame(&mut meter, 16, 40, 1);
        frame(&mut meter, 33, 2, 1);
        assert_eq!(meter.report(100 * MS).unwrap().queue_us, 0);
        assert_eq!(meter.report(200 * MS), None);
    }

    #[test]
    fn meter_follows_a_lasting_change_in_delay() {
        let mut meter = Meter::default();
        frame(&mut meter, 0, 2, 1);
        assert_eq!(meter.report(50 * MS).unwrap().queue_us, 0);
        // The route got 20 ms longer: a queue at first, the new normal after a while.
        let mut t = 100;
        frame(&mut meter, t, 22, 1);
        assert_eq!(
            meter.report(t * MS + 50 * MS).unwrap().queue_us,
            20 * MS as u32
        );
        while t < 11_000 {
            t += 100;
            frame(&mut meter, t, 22, 1);
        }
        assert_eq!(meter.report(t * MS + 50 * MS).unwrap().queue_us, 0);
    }

    /// Sending `mbps` of video, plus 10% error correction and headers.
    fn sent(mbps: f64) -> Sent {
        Sent {
            video_bps: mbps * 1e6,
            total_bps: mbps * 1.1e6,
        }
    }

    fn mbps(rate: &RateControl) -> f64 {
        f64::from(rate.bitrate()) / 1e6
    }

    /// The viewer's reports, every [`INTERVAL`], and what the sharer sent.
    struct Link {
        rate: RateControl,
        t: u64,
    }

    impl Link {
        fn new(max: u32) -> Self {
            Self {
                rate: RateControl::new(max),
                t: 0,
            }
        }

        /// A report of a `queue_ms` queue and `received` Mbps (of all that was sent), while
        /// `video` Mbps of video were sent.
        fn report(&mut self, queue_ms: f64, received: f64, video: f64) -> f64 {
            self.t += INTERVAL.as_micros() as u64;
            let report = Congestion {
                queue_us: (queue_ms * 1000.0) as u32,
                received_kbps: (received * 1000.0) as u32,
            };
            self.rate.congestion(self.t, report, sent(video));
            mbps(&self.rate)
        }

        /// Sends as much video as it may (all of the bitrate) for `ms`, into a link of
        /// `capacity` Mbps, whose queue builds up and drains as it would: what's left of
        /// `queue` (ms, from earlier) and the queue at the end.
        fn saturate(&mut self, capacity: f64, ms: u64, queue: f64) -> f64 {
            let mut queue = queue;
            let interval = INTERVAL.as_secs_f64() * 1e3;
            for _ in 0..ms / interval as u64 {
                let sending = mbps(&self.rate) * 1.1;
                // Queued bits drain at the capacity; what's sent beyond it waits.
                let backlog = queue / 1e3 * capacity + (sending - capacity) * interval / 1e3;
                queue = (backlog.max(0.0) / capacity * 1e3).max(0.0);
                let received = match queue > 0.0 {
                    true => capacity,
                    false => sending,
                };
                self.report(queue, received, mbps(&self.rate));
            }
            queue
        }
    }

    #[test]
    fn holds_the_configured_bitrate_without_congestion() {
        let mut link = Link::new(20_000_000);
        for _ in 0..100 {
            link.report(1.0, 15.4, 14.0);
        }
        assert_eq!(link.rate.bitrate(), 20_000_000);
    }

    #[test]
    fn starts_low_and_gets_up_fast_if_there_is_a_need() {
        let mut link = Link::new(20_000_000);
        link.rate = RateControl::new(20_000_000).starting_at(8_000_000);
        // A still picture.
        for _ in 0..40 {
            link.report(0.0, 1.1, 1.0);
        }
        assert_eq!(link.rate.bitrate(), 8_000_000);
        // It moves.
        link.saturate(100.0, 1600, 0.0);
        assert_eq!(link.rate.bitrate(), 20_000_000);
        // What's known to be too much isn't tried that fast.
        link.rate = RateControl::new(20_000_000).starting_at(8_000_000);
        let queue = link.saturate(10.0, 3000, 0.0);
        assert!(queue < 60.0, "{queue}");
        assert!(mbps(&link.rate) < 10.0, "{:?}", link.rate);
        // It starts no higher than allowed.
        let low = RateControl::new(2_000_000).starting_at(8_000_000);
        assert_eq!(low.bitrate(), 2_000_000);
    }

    #[test]
    fn jitter_and_bursts_are_not_congestion() {
        // A desktop that changes now and then: 1 Mbps on average, in frames of all sizes,
        // which arrive a report after they're sent, over Wi-Fi whose delay jitters (with
        // runs of reports past the queue target).
        let mut link = Link::new(20_000_000);
        let video = [2.0, 0.0, 1.0, 1.0, 0.0, 2.0, 0.3, 0.0, 4.0, 0.2];
        let jitter = [
            1.0, 6.0, 11.0, 12.0, 13.0, 2.0, 11.0, 14.0, 12.0, 15.0, 0.0, 3.0,
        ];
        let mut before = 0.0;
        for i in 0..200 {
            let sending = video[i % video.len()];
            link.report(jitter[i % jitter.len()], before * 1.1, sending);
            before = sending;
        }
        assert_eq!(link.rate.bitrate(), 20_000_000);
    }

    #[test]
    fn jitter_costs_a_busy_stream_little() {
        // Scrolling: 5 of 7.4 Mbps, in uneven frames, over a link that carries it all but
        // jitters past the queue target now and then (as the first session over the internet
        // did, which the old rules cut to 1 Mbps).
        let mut link = Link::new(7_400_000);
        let video: [f64; 10] = [9.0, 2.0, 6.0, 4.0, 0.5, 8.5, 5.0, 3.0, 7.0, 5.0];
        let jitter = [
            3.0, 11.0, 12.0, 11.5, 4.0, 6.0, 12.0, 11.0, 13.0, 2.0, 5.0, 8.0,
        ];
        let mut before = 0.0;
        let mut lowest = mbps(&link.rate);
        for i in 0..400 {
            let sending = video[i % video.len()].min(mbps(&link.rate) * 1.6);
            lowest = lowest.min(link.report(jitter[i % jitter.len()], before * 1.1, sending));
            before = sending;
        }
        assert!(lowest > 3.0, "lowered to {lowest} Mbps");
    }

    #[test]
    fn drains_the_queue_then_settles_below_what_got_through() {
        let mut link = Link::new(20_000_000);
        link.saturate(30.0, 1000, 0.0);
        assert_eq!(link.rate.bitrate(), 20_000_000);
        // The link carries 9 Mbps from now on: lowered within a few reports...
        let queue = link.saturate(9.0, 150, 0.0);
        assert!(queue > 5.0, "{queue}");
        assert!(mbps(&link.rate) < 9.0 / 1.1, "{:?}", link.rate);
        // ...enough to drain the queue within about a second...
        let capacity = 9.0 / 1.1;
        let queue = link.saturate(9.0, 1000, queue);
        assert!(queue < 5.0, "{queue}");
        // ...and it settles below the capacity, and creeps back up to it.
        assert!(
            (0.8 * capacity..capacity).contains(&mbps(&link.rate)),
            "{:?}",
            link.rate
        );
        let queue = link.saturate(9.0, 5000, queue);
        assert!(queue < 100.0, "{queue}");
        assert!(
            (0.8 * capacity..1.1 * capacity).contains(&mbps(&link.rate)),
            "{:?}",
            link.rate
        );
    }

    #[test]
    fn allows_for_encoders_that_take_more() {
        // The video takes 1.4 times what it may, over a link that carries 9 Mbps.
        let mut link = Link::new(8_000_000);
        let mut queue: f64 = 0.0;
        let mut late = 0;
        for i in 0..400 {
            let video = mbps(&link.rate) * 1.4;
            let backlog = queue / 1e3 * 9.0 + (video * 1.1 - 9.0) * 0.05;
            queue = (backlog / 9.0 * 1e3).max(0.0);
            let received = if queue > 0.0 { 9.0 } else { video * 1.1 };
            link.report(queue, received, video);
            late += u32::from(i >= 100 && queue > 60.0);
        }
        assert!(late < 15, "{late} reports of a long queue");
        assert!(mbps(&link.rate) > 4.0, "{:?}", link.rate);
    }

    #[test]
    fn lowers_again_if_the_link_gets_slower_still() {
        let mut link = Link::new(20_000_000);
        let queue = link.saturate(10.0, 1000, 0.0);
        assert!(mbps(&link.rate) < 10.0 / 1.1, "{:?}", link.rate);
        let queue = link.saturate(4.0, 1000, queue);
        assert!(mbps(&link.rate) < 4.0 / 1.1, "{:?}", link.rate);
        let queue = link.saturate(4.0, 2000, queue);
        assert!(queue < 10.0, "{queue}");
    }

    #[test]
    fn notices_a_slow_link_while_sending_little() {
        // Sending 4 Mbps of a 20 Mbps bitrate, into a link that carries 2.
        let mut link = Link::new(20_000_000);
        let mut queue: f64 = 0.0;
        let mut lowered = None;
        for i in 0..40 {
            let video = if lowered.is_some() {
                mbps(&link.rate).min(4.0)
            } else {
                4.0
            };
            let backlog = queue / 1e3 * 2.0 + (video * 1.1 - 2.0) * 0.05;
            queue = (backlog / 2.0 * 1e3).max(0.0);
            let received = if queue > 0.0 { 2.0 } else { video * 1.1 };
            if link.report(queue, received, video) < 20.0 {
                lowered.get_or_insert(i);
            }
        }
        let lowered = lowered.expect("never lowered");
        assert!(lowered < 10, "only after {lowered} reports");
        assert!(mbps(&link.rate) < 2.0, "{:?}", link.rate);
    }

    #[test]
    fn ignores_queues_it_is_not_filling() {
        let mut link = Link::new(20_000_000);
        // Hardly any video (a still picture), all of it arriving: someone else's queue.
        for _ in 0..40 {
            link.report(40.0, 1.0, 0.9);
        }
        assert_eq!(link.rate.bitrate(), 20_000_000);
        // Nothing sent at all.
        for _ in 0..10 {
            link.report(40.0, 0.0, 0.0);
        }
        assert_eq!(link.rate.bitrate(), 20_000_000);
        // A stream that uses its bitrate drains even a queue it isn't growing.
        for _ in 0..3 {
            link.report(40.0, 22.0, 20.0);
        }
        assert!(mbps(&link.rate) < 20.0, "{:?}", link.rate);
    }

    #[test]
    fn recovers_after_congestion() {
        let mut link = Link::new(16_000_000);
        let queue = link.saturate(11.0, 1000, 0.0);
        let low = mbps(&link.rate);
        assert!(low < 10.0, "{:?}", link.rate);
        // The link is fast again: back up to the configured bitrate in seconds.
        link.saturate(100.0, 2000, queue);
        assert!(mbps(&link.rate) > low, "{:?}", link.rate);
        link.saturate(100.0, 6000, 0.0);
        assert_eq!(link.rate.bitrate(), 16_000_000);
    }

    #[test]
    fn most_of_a_slow_link_is_used() {
        // 10 Mbps for a minute, for a stream that would take 20.
        let mut link = Link::new(20_000_000);
        let mut queue = link.saturate(10.0, 5000, 0.0);
        let (mut used, mut late) = (0.0, 0);
        for _ in 0..1200 {
            queue = link.saturate(10.0, 50, queue);
            used += mbps(&link.rate) * 1.1 / 10.0 / 1200.0;
            late += u32::from(queue > 30.0);
        }
        assert!(used > 0.9, "{used}");
        assert!(late < 60, "{late} reports of a long queue");
    }

    #[test]
    fn the_highest_bitrate_may_change() {
        let mut link = Link::new(20_000_000);
        link.rate.set_max(5_000_000);
        assert_eq!(link.rate.bitrate(), 5_000_000);
        // Nothing is known to be too much.
        link.rate.set_max(10_000_000);
        assert_eq!(link.rate.bitrate(), 10_000_000);
        // What's known to be stays away.
        link.saturate(5.0, 300, 0.0);
        let congested = link.rate.bitrate();
        assert!(congested < 5_000_000);
        link.rate.set_max(20_000_000);
        assert_eq!(link.rate.bitrate(), congested);
        // Lower than it goes by itself.
        link.rate.set_max(MIN_BITRATE / 2);
        assert_eq!(link.rate.bitrate(), MIN_BITRATE / 2);
        for _ in 0..10 {
            link.report(300.0, 0.0, 9.0);
        }
        assert_eq!(link.rate.bitrate(), MIN_BITRATE / 2);
    }

    #[test]
    fn what_a_link_takes_is_known_after_it_had_less() {
        // 10 Mbps, for a stream that would take 20.
        let mut link = Link::new(20_000_000);
        let mut queue = link.saturate(10.0, 10_000, 0.0);
        let takes = mbps(&link.rate);
        assert!((7.0..10.0).contains(&takes), "{:?}", link.rate);
        // For a minute, a small picture does.
        link.rate.set_max(1_000_000);
        assert_eq!(link.rate.bitrate(), 1_000_000);
        queue = link.saturate(10.0, 60_000, queue);
        // It's back where it was at once, and no higher: that would be too much.
        link.rate.set_max(20_000_000);
        assert_eq!(mbps(&link.rate), takes);
        let mut longest = 0.0f64;
        for _ in 0..40 {
            queue = link.saturate(10.0, 50, queue);
            longest = longest.max(queue);
        }
        assert!(longest < 30.0, "{longest} ms, {:?}", link.rate);
        // Nothing is known to be too much once it was at the highest.
        link.saturate(100.0, 20_000, queue);
        assert_eq!(link.rate.bitrate(), 20_000_000);
        link.rate.set_max(1_000_000);
        link.rate.set_max(20_000_000);
        assert_eq!(link.rate.bitrate(), 20_000_000);
    }

    #[test]
    fn heavy_loss_counts_as_congestion() {
        let mut rate = RateControl::new(20_000_000);
        let mut now = 0;
        let mut report = |rate: &mut RateControl, loss: f32, times: usize| {
            for _ in 0..times {
                now += INTERVAL.as_micros() as u64;
                rate.loss(now, loss);
                let report = Congestion {
                    queue_us: 0,
                    received_kbps: (mbps(rate) * 1100.0) as u32,
                };
                let sent = sent(mbps(rate));
                rate.congestion(now, report, sent);
            }
            mbps(rate)
        };
        // One in five, though not if that's only for a moment.
        assert_eq!(report(&mut rate, 0.2, 3), 20.0);
        let lowered = report(&mut rate, 0.2, 10);
        assert!((13.0..19.0).contains(&lowered), "{lowered}");
        // Moderate loss is left to error correction, but the bitrate doesn't rise.
        report(&mut rate, 0.05, 40);
        let now = mbps(&rate);
        assert_eq!(report(&mut rate, 0.05, 20), now);
        assert!(report(&mut rate, 0.0, 40) > now, "{rate:?}");
        for nonsense in [f32::NAN, -1.0, f32::INFINITY] {
            report(&mut rate, nonsense, 1);
        }
        assert!(report(&mut rate, 0.0, 200) > now, "{rate:?}");
    }

    #[test]
    fn a_few_lost_packets_are_no_congestion() {
        // Three packets between two reports, and one in thirty gets lost.
        let mut rate = RateControl::new(2_000_000);
        for i in 0..400 {
            rate.loss(i * 50 * MS, if i % 10 == 9 { 1.0 / 3.0 } else { 0.0 });
        }
        assert_eq!(rate.bitrate(), 2_000_000);
    }

    #[test]
    fn stays_above_the_minimum() {
        let mut link = Link::new(20_000_000);
        for _ in 0..10 {
            link.report(100.0, 0.0, 20.0);
        }
        assert_eq!(link.rate.bitrate(), MIN_BITRATE);
        // A configured bitrate below the minimum stays put.
        let mut link = Link::new(300_000);
        for _ in 0..10 {
            link.report(100.0, 0.0, 0.3);
        }
        assert_eq!(link.rate.bitrate(), 300_000);
    }
}
