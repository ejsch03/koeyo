//! Putting pictures together from what comes, and telling the server what's missing, and the
//! sharer how it goes.

use bytes::Bytes;
use koeyo_common::{
    datagram::{self, Kind},
    proto::SessionId,
    rate::{INTERVAL, Meter},
    video::{Assembler, Frame, Header, Lost, Missing, Report, is_newer},
};
use std::{collections::HashMap, mem, time::Duration};

/// How often the sharer is told that nothing comes.
const SILENT_INTERVAL: Duration = Duration::from_millis(250);

/// What's news is told this soon after the last report.
const URGENT_INTERVAL: Duration = Duration::from_millis(5);

/// And it's told again this long after: the datagram that told it may have been lost as well, and
/// the next would only come a regular report later.
const AGAIN: Duration = Duration::from_millis(5);

/// While pictures come, it's looked this often whether something is missing.
const LOOK: Duration = Duration::from_millis(1);

/// When nothing comes of a rendition for this long, another one that does is meant to
/// replace it.
const REPLACED: u64 = 100_000;

/// What's known of a rendition that nothing comes of anymore is of use for this long: with those
/// of a few minutes, there's no telling which number a new picture has.
const FORGOTTEN: u64 = 60_000_000;

const fn us(time: Duration) -> u64 {
    time.as_micros() as u64
}

/// Times are in microseconds on the caller's clock.
pub struct Reception {
    me: SessionId,
    sharer: SessionId,
    assembler: Assembler,
    meter: Meter,
    /// What comes, the newest picture that anything came of, of each one that did, and when
    /// that was; and when anything came last.
    rendition: Option<u8>,
    newest: HashMap<u8, (u32, u64)>,
    latest: u64,
    /// When what came last was sent, on the sharer's clock, and when it came.
    sent: Option<(u32, u64)>,
    /// When the sharer was told last, and of what needs.
    reported: Option<(u64, Needs)>,
    /// When to tell that again, if it was news.
    again: Option<u64>,
    /// Something came since.
    active: bool,
    /// Bytes that came since they were counted last.
    bytes: usize,
    /// The share of packets that got lost, as told last.
    loss: f32,
}

/// What's asked of the sharer.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Needs {
    keyframe: bool,
    lost: Option<Lost>,
}

impl Reception {
    pub fn new(me: SessionId, sharer: SessionId) -> Self {
        Self {
            me,
            sharer,
            assembler: Assembler::default(),
            meter: Meter::default(),
            rendition: None,
            newest: HashMap::new(),
            latest: 0,
            sent: None,
            reported: None,
            again: None,
            active: false,
            bytes: 0,
            loss: 0.0,
        }
    }

    /// Takes what's in a datagram of [`Kind::Video`] or [`Kind::Tight`].
    pub fn packet(&mut self, kind: Kind, mut content: Bytes, now: u64) {
        let len = content.len();
        let Some(mut header) = Header::take(kind, &mut content) else {
            return;
        };
        let about = (self.sent).map(|(sent, at)| sent.wrapping_add(now.saturating_sub(at) as u32));
        header.complete(self.newest(header.rendition, now), about);
        self.sent = Some((header.sent_us, now));
        self.bytes += len;
        self.active = true;
        if !header.resent {
            self.meter.packet(now, header.sent_us, len);
        }
        if self.is_current(&header, now) {
            self.assembler.add(&header, content, now);
        }
    }

    /// The newest picture that anything came of, of a rendition.
    fn newest(&self, rendition: u8, now: u64) -> Option<u32> {
        let (newest, at) = self.newest.get(&rendition)?;
        // (Of the one that comes, there may just be nothing new.)
        let known = self.rendition == Some(rendition) || now < at + FORGOTTEN;
        known.then_some(*newest)
    }

    /// Whether a packet is of the rendition that comes now: it changes with a packet that's
    /// of a new one.
    fn is_current(&mut self, header: &Header, now: u64) -> bool {
        let newest = self.newest(header.rendition, now);
        let is_new = newest.is_none_or(|newest| is_newer(header.frame, newest));
        if self.rendition != Some(header.rendition) {
            // It begins with a keyframe, unless all of that got lost. What's left of the one
            // before may still come, but that's not new.
            let begins = is_new && (header.depth == 0 || now > self.latest + REPLACED);
            if self.rendition.is_some() && !begins {
                return false;
            }
            self.rendition = Some(header.rendition);
            self.assembler.start_over();
        }
        if is_new {
            self.newest.insert(header.rendition, (header.frame, now));
        }
        self.latest = now;
        true
    }

    /// The next picture to decode, if it's there.
    pub fn take(&mut self) -> Option<Frame> {
        self.assembler.take()
    }

    /// Pictures couldn't be decoded: it takes a keyframe to go on.
    pub fn start_over(&mut self) {
        self.assembler.start_over();
    }

    /// Passes what's to be sent to `send`. It takes `rtt` to the server and back, and takes
    /// `clock` besides from the sharer.
    pub fn look(&mut self, now: u64, rtt: u64, trip: u64, mut send: impl FnMut(Bytes)) {
        let rendition = self.rendition.unwrap_or_default();
        for (frame, gaps) in self.assembler.missing(now, rtt) {
            tracing::trace!(frame, ?gaps, "misses");
            let missing = Missing {
                of: self.sharer,
                rendition,
                frame,
                gaps,
            };
            send(datagram::encode(Kind::Missing, self.me, &missing));
        }
        // What isn't on the server either comes from the sharer.
        let needs = Needs {
            keyframe: self.assembler.needs_keyframe(now),
            lost: self.assembler.lost(now, rtt + trip),
        };
        let told = self.reported.map(|(_, told)| told);
        let is_news = needs != Needs::default() && told != Some(needs);
        let interval = match told {
            None => Duration::ZERO,
            Some(_) if is_news => URGENT_INTERVAL,
            _ if self.active => INTERVAL,
            _ => SILENT_INTERVAL,
        };
        let is_due = (self.reported).is_none_or(|(at, _)| now >= at + us(interval));
        let is_again = self.again.take_if(|at| now >= *at).is_some() && told == Some(needs);
        if !is_due && !is_again {
            return;
        }
        let (mut loss, mut congestion) = (None, None);
        if is_due {
            // (What's only told again isn't about how it goes, and delays nothing.)
            self.reported = Some((now, needs));
            self.again = is_news.then_some(now + us(AGAIN));
            self.active = false;
            loss = self.assembler.take_loss();
            self.loss = loss.unwrap_or(self.loss);
            congestion = self.meter.report(now);
        }
        let report = Report {
            to: self.sharer,
            rendition,
            keyframe: needs.keyframe,
            lost: needs.lost,
            newest: self.assembler.newest(),
            loss,
            congestion,
        };
        send(datagram::encode(Kind::Report, self.me, &report));
    }

    /// How long nothing has to be looked at, if nothing comes.
    pub fn rest(&self, now: u64) -> Duration {
        if self.assembler.is_waiting() {
            return LOOK;
        }
        let Some((at, _)) = self.reported else {
            return Duration::ZERO;
        };
        let interval = if self.active {
            INTERVAL
        } else {
            SILENT_INTERVAL
        };
        let next = at + us(interval);
        let next = self.again.map_or(next, |again| again.min(next));
        Duration::from_micros(next.saturating_sub(now))
    }

    /// The bytes that came since the last call.
    pub fn take_bytes(&mut self) -> usize {
        mem::take(&mut self.bytes)
    }

    /// The share of packets that got lost lately.
    pub const fn loss(&self) -> f32 {
        self.loss
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use koeyo_common::video::{Form, Packetizer};

    const ME: SessionId = SessionId(2);
    const SHARER: SessionId = SessionId(1);
    const RTT: u64 = 20_000;

    /// What's in the packet of a small picture.
    fn packet(rendition: u8, frame: u32, depth: u8) -> (Kind, Bytes) {
        packet_in(Form::Plain, rendition, frame, depth)
    }

    fn packet_in(form: Form, rendition: u8, frame: u32, depth: u8) -> (Kind, Bytes) {
        let mut packetizer = Packetizer::new(SHARER);
        let header = Header {
            rendition,
            frame,
            depth,
            ..Default::default()
        };
        packetizer.start(header, form);
        let mut packet = None;
        let mut send = |made| packet = Some(made);
        packetizer.finish(b"picture", |_| 0, &mut send).unwrap();
        let (kind, _, content) = datagram::open(&packet.unwrap()).unwrap();
        (kind, content)
    }

    impl Reception {
        fn get(&mut self, (kind, content): (Kind, Bytes), now: u64) {
            self.packet(kind, content, now);
        }
    }

    fn taken(reception: &mut Reception) -> Vec<u32> {
        std::iter::from_fn(|| reception.take())
            .map(|frame| frame.id)
            .collect()
    }

    fn reports(reception: &mut Reception, now: u64) -> Vec<Report> {
        let mut reports = Vec::new();
        reception.look(now, RTT, 0, |datagram| {
            let (kind, from, content) = datagram::open(&datagram).unwrap();
            assert_eq!(from, ME);
            if kind == Kind::Report {
                reports.push(datagram::decode(&content).unwrap());
            }
        });
        reports
    }

    #[test]
    fn renditions_change_with_a_keyframe() {
        let mut reception = Reception::new(ME, SHARER);
        for (rendition, frame, depth, shown) in [
            (0, 5, 1, &[][..]), // it can't start with that
            (0, 6, 0, &[6]),
            (0, 7, 1, &[7]),
            (3, 2, 1, &[]), // neither this
            (3, 3, 0, &[3]),
            (0, 8, 1, &[]), // some that's late
            (0, 6, 0, &[]),
            (3, 4, 1, &[4]),
            (0, 9, 0, &[9]), // back
            (0, 10, 1, &[10]),
        ] {
            reception.get(packet(rendition, frame, depth), 1000);
            assert_eq!(taken(&mut reception), shown, "{rendition} {frame}");
        }
        // The keyframe got lost, and nothing comes of the old one.
        reception.get(packet(3, 9, 1), 2000);
        reports(&mut reception, 2000);
        reception.get(packet(3, 10, 1), 200_000);
        let [report] = reports(&mut reception, 200_000)[..] else {
            panic!("no report")
        };
        assert!(report.keyframe && report.rendition == 3 && report.newest.is_none());
        reception.get(packet(3, 11, 0), 210_000);
        assert_eq!(taken(&mut reception), [11]);
    }

    #[test]
    fn numbers_of_tight_packets_go_on() {
        let packet =
            |rendition, frame, depth| packet_in(Form::Tight(1414), rendition, frame, depth);
        let mut reception = Reception::new(ME, SHARER);
        // They start over after 65535, which nobody sees.
        for i in 0..20 {
            let depth = u8::from(i > 0);
            reception.get(packet(0, 65_530 + i, depth), u64::from(i) * 16_000);
            assert_eq!(taken(&mut reception), [65_530 + i]);
        }
        // After a while with another one, there's no telling how far it went. It's new.
        reception.get(packet(1, 5, 0), 1_000_000);
        reception.get(packet(1, 6, 1), 1_016_000);
        assert_eq!(taken(&mut reception), [5, 6]);
        // Just late.
        reception.get(packet(0, 65_549, 0), 1_020_000);
        assert_eq!(taken(&mut reception), []);
        reception.get(packet(1, 7, 1), 100_000_000);
        assert_eq!(taken(&mut reception), [7]);
        reception.get(packet(0, 65_540 + 50_000, 0), 100_010_000);
        assert_eq!(taken(&mut reception), [50_004]);
        // What comes may stand still for as long.
        reception.get(packet(0, 65_540 + 50_001, 1), 400_000_000);
        assert_eq!(taken(&mut reception), [50_005]);
    }

    #[test]
    fn what_is_needed_is_told_at_once() {
        let mut reception = Reception::new(ME, SHARER);
        // Nothing came yet.
        let [report] = reports(&mut reception, 0)[..] else {
            panic!("no report")
        };
        assert!(report.keyframe && report.to == SHARER);
        // It's told again soon, in case that got lost, but only once.
        assert_eq!(reports(&mut reception, 4_000), []);
        assert_eq!(reception.rest(4_000), Duration::from_millis(1));
        let again = reports(&mut reception, 5_000);
        assert!(again.len() == 1 && again[0].keyframe);
        assert_eq!(reports(&mut reception, 100_000), []);
        assert_eq!(reports(&mut reception, 250_000).len(), 1);
        reception.get(packet(0, 0, 0), 260_000);
        assert_eq!(taken(&mut reception), [0]);
        assert_eq!(reports(&mut reception, 270_000), []);
        assert_eq!(reports(&mut reception, 300_000).len(), 1);
        // One is missing, and doesn't come when it's asked for.
        let mut now = 310_000;
        reception.get(packet(0, 2, 1), now);
        let report = loop {
            now += 1000;
            if let [report] = reports(&mut reception, now)[..]
                && report.lost.is_some()
            {
                break report;
            }
            assert!(now < 400_000);
        };
        assert_eq!(report.lost, Some((1, 2)));
        assert!((350_000..375_000).contains(&now), "{now}");
        assert_eq!(reports(&mut reception, now + 4_000), []);
        let again = reports(&mut reception, now + 5_000);
        assert!(again.len() == 1 && again[0].lost == report.lost);
        assert_eq!(reports(&mut reception, now + 11_000), []);
    }
}
