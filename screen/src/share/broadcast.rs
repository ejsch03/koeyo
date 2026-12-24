//! Sending one encoding of what's shared. It goes to the server once, for all viewers that are
//! given it: they share its bitrate (the most that each of them can take), and its keyframes
//! and repairs.

use super::{
    Event,
    audience::{Audience, Needs, Repair, Viewer},
};
use crate::{
    Network,
    clocks::Work,
    encoder::{Encoder, Out},
    lock,
};
use anyhow::Result;
use bytes::Bytes;
use koeyo_common::{
    datagram,
    proto::SessionId,
    rate::{RateControl, Sent},
    video::{Credit, Form, Header, LossEstimate, Missing, Packetizer, Recent},
};
use std::{
    cell::Cell,
    mem,
    ops::AddAssign,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

/// Keyframes follow each other at least this far apart. They're big and rough, and
/// everyone gets them: a viewer that keeps asking shouldn't spoil it for the rest.
const KEYFRAME_SPACING: Duration = Duration::from_millis(100);

/// Nobody's connection is known at first. It gets up from this bitrate fast.
const FIRST_BITRATE: u32 = 8_000_000;

/// Bytes of packets that are kept to send them again: the server asks within a moment.
const MOST_KEPT: usize = 4 * 1024 * 1024;

/// The way to the server.
pub struct Wire {
    pub me: SessionId,
    pub network: Arc<dyn Network>,
    tell: Arc<dyn Fn(Event) + Send + Sync>,
    recent: Mutex<(Recent, Credit)>,
    /// What send times count from.
    epoch: Instant,
    /// How many renditions there were.
    renditions: AtomicU8,
    /// How long packets may be to get from the server to everyone who watches. 0 if someone only
    /// takes plain ones, or if the server doesn't say.
    room: AtomicUsize,
}

impl Wire {
    pub fn new(
        me: SessionId,
        network: Arc<dyn Network>,
        tell: Arc<dyn Fn(Event) + Send + Sync>,
    ) -> Self {
        Self {
            me,
            network,
            tell,
            recent: Mutex::default(),
            epoch: Instant::now(),
            renditions: AtomicU8::new(0),
            room: AtomicUsize::new(0),
        }
    }

    fn now_us(&self) -> u64 {
        self.epoch.elapsed().as_micros() as u64
    }

    pub fn set_room(&self, room: usize) {
        self.room.store(room, Ordering::Relaxed);
    }

    /// How packets are written that get to everyone.
    fn form(&self) -> Form {
        match self.room.load(Ordering::Relaxed) {
            0 => Form::Plain,
            room => Form::of(room, self.network.room()),
        }
    }

    /// Sends a packet of picture `frame`, and keeps it.
    fn send(&self, frame: u32, packet: Bytes) {
        let opened = datagram::open(&packet);
        let header = opened.and_then(|(kind, _, mut content)| Header::take(kind, &mut content));
        if let Some(mut header) = header {
            header.complete(Some(frame), None);
            let (recent, again) = &mut *lock(&self.recent);
            recent.keep(&header, packet.clone(), MOST_KEPT);
            again.sent(packet.len());
        }
        self.network.send(packet);
    }

    /// Sends packets again that the server misses.
    pub fn send_again(&self, missing: &Missing) {
        let (recent, again) = &mut *lock(&self.recent);
        let (found, _) = recent.find(missing);
        for packet in found {
            if !again.take(packet.len()) {
                return;
            }
            self.network.send(packet);
        }
    }
}

/// A viewer that's given a rendition.
pub struct Taker {
    pub id: SessionId,
    /// What its connection takes, with the server's in between and the sharer's.
    rate: RateControl,
    /// Bytes of video, and bytes in all, sent since the last report came.
    video_bytes: usize,
    sent_bytes: usize,
    since_report: Instant,
}

impl Taker {
    pub fn new(id: SessionId, bitrate: u32) -> Self {
        Self {
            id,
            rate: RateControl::new(bitrate).starting_at(FIRST_BITRATE),
            video_bytes: 0,
            sent_bytes: 0,
            since_report: Instant::now(),
        }
    }

    /// The bitrate it can take, in bits per second.
    pub fn bitrate(&self) -> u32 {
        self.rate.bitrate()
    }

    /// Follows what it reported.
    fn follow(&mut self, audience: &Audience, now_us: u64) {
        let Some(feedback) = audience.with(self.id, Viewer::take_feedback) else {
            return;
        };
        if let Some(loss) = feedback.loss {
            self.rate.loss(now_us, loss);
        }
        if let Some(report) = feedback.congestion {
            let since = mem::replace(&mut self.since_report, Instant::now());
            let secs = since.elapsed().as_secs_f64().max(1e-3);
            let bps = |bytes: usize| bytes as f64 * 8.0 / secs;
            let sent = Sent {
                video_bps: bps(mem::take(&mut self.video_bytes)),
                total_bps: bps(mem::take(&mut self.sent_bytes)),
            };
            self.rate.congestion(now_us, report, sent);
            tracing::trace!(
                viewer = self.id.0,
                queue_ms = report.queue_us / 1000,
                received = report.received_kbps,
                sent = sent.total_bps as u32 / 1000,
                bitrate = self.rate.bitrate() / 1000,
                "follows"
            );
        }
    }
}

/// What went out, for people to see how it goes.
#[derive(Clone, Copy, Debug, Default)]
pub struct Tally {
    pub pictures: u32,
    pub bytes: usize,
    /// How long new pictures took from being on the screen to going out, in all, and how many
    /// there were.
    pub took: Duration,
    pub new: u32,
    /// What the encoder did.
    pub work: Work,
}

impl AddAssign for Tally {
    fn add_assign(&mut self, other: Self) {
        self.pictures += other.pictures;
        self.bytes += other.bytes;
        self.took += other.took;
        self.new += other.new;
        self.work += other.work;
    }
}

/// The stream of one rendition.
pub struct Broadcast {
    pub number: u8,
    /// The most it takes, in bits per second.
    bitrate: u32,
    takers: Vec<Taker>,
    audience: Arc<Audience>,
    wire: Arc<Wire>,
    packetizer: Packetizer,
    /// The number of the next picture.
    next: u32,
    /// A viewer came, or what went out is of no use.
    keyframe_wanted: bool,
    last_keyframe: Option<Instant>,
    /// The picture to send; encoders write into it (see [`Out`]).
    frame: Vec<u8>,
    /// The picture being encoded started going out: how many before it's predicted from, and
    /// when.
    sending: Option<(u8, Instant)>,
    /// What went out of it isn't its start after all.
    spoiled: bool,
    pub tally: Tally,
}

impl Broadcast {
    pub fn new(bitrate: u32, audience: Arc<Audience>, wire: Arc<Wire>) -> Self {
        Self {
            number: wire.renditions.fetch_add(1, Ordering::Relaxed),
            bitrate,
            takers: Vec::new(),
            audience,
            packetizer: Packetizer::new(wire.me),
            wire,
            next: 0,
            keyframe_wanted: false,
            last_keyframe: None,
            frame: Vec::new(),
            sending: None,
            spoiled: false,
            tally: Tally::default(),
        }
    }

    /// It takes `bitrate` at most from now on.
    pub fn set_bitrate(&mut self, bitrate: u32) {
        self.bitrate = bitrate;
        for taker in &mut self.takers {
            taker.rate.set_max(bitrate);
        }
    }

    pub const fn bitrate(&self) -> u32 {
        self.bitrate
    }

    pub fn takers(&self) -> &[Taker] {
        &self.takers
    }

    /// Whether this viewer gets it.
    pub fn has(&self, id: SessionId) -> bool {
        self.takers.iter().any(|taker| taker.id == id)
    }

    /// Gives it to one more.
    pub fn add(&mut self, mut taker: Taker) {
        taker.rate.set_max(self.bitrate);
        self.audience.with(taker.id, |viewer| {
            viewer.given = Some(self.number);
            viewer.needs = Needs::default();
        });
        (self.wire.tell)(Event::Give(taker.id, self.number));
        self.takers.push(taker);
        self.keyframe_wanted = true;
    }

    /// Doesn't give it to this viewer anymore.
    pub fn remove(&mut self, id: SessionId) -> Option<Taker> {
        let at = self.takers.iter().position(|taker| taker.id == id)?;
        Some(self.takers.swap_remove(at))
    }

    /// Doesn't give it to anyone but viewers like this anymore.
    pub fn retain(&mut self, like: impl Fn(SessionId) -> bool) {
        self.takers.retain(|taker| like(taker.id));
    }

    /// The number of the picture that's sent next. Encoders know it by that, so what a viewer
    /// reports names the encoder's own pictures.
    pub const fn next(&self) -> u32 {
        self.next
    }

    /// What viewers are waiting for, by `needs`.
    fn repair(&self, needs: impl Fn(&mut Needs) -> Repair) -> Repair {
        let of = |taker: &Taker| {
            self.audience
                .with(taker.id, |viewer| needs(&mut viewer.needs))
        };
        let repairs = self.takers.iter().filter_map(of);
        repairs.fold(Repair::None, Repair::and)
    }

    /// When the next keyframe may go out.
    fn keyframe_due(&self) -> Instant {
        let now = Instant::now();
        self.last_keyframe
            .map_or(now, |last| now.max(last + KEYFRAME_SPACING))
    }

    /// When to repair what viewers are waiting for, if they are.
    pub fn repair_due(&self) -> Option<Instant> {
        let repair = self.repair(|needs| needs.pending());
        if self.keyframe_wanted || repair == Repair::Keyframe {
            return Some(self.keyframe_due());
        }
        (repair != Repair::None).then(Instant::now)
    }

    /// Takes what viewers wait for: what the next picture must repair.
    fn take_repair(&mut self) -> Repair {
        let newest = self.next.wrapping_sub(1);
        let repair = self.repair(|needs| needs.take(newest));
        if !self.keyframe_wanted && repair != Repair::Keyframe {
            return repair;
        }
        // A keyframe repairs the rest too; until it's due, nothing else needs to.
        self.keyframe_wanted = self.keyframe_due() > Instant::now();
        match self.keyframe_wanted {
            true => Repair::None,
            false => Repair::Keyframe,
        }
    }

    /// Follows how it goes for the viewers.
    pub fn follow(&mut self) {
        let now_us = self.wire.now_us();
        for taker in &mut self.takers {
            taker.follow(&self.audience, now_us);
        }
    }

    /// The most bitrate that all viewers can take.
    pub fn target(&self) -> u32 {
        let bitrates = self.takers.iter().map(Taker::bitrate);
        bitrates.min().unwrap_or(self.bitrate)
    }

    /// Has `encoder` repair what viewers are waiting for with its next picture, at the most
    /// bitrate they can all take. Returns whether there's anything it repairs.
    pub fn prepare(&mut self, encoder: &mut Encoder) -> Result<bool> {
        encoder.set_bitrate(self.target(), self.bitrate);
        let mut repair = self.take_repair();
        if let Repair::Lost((first, last)) = repair {
            if encoder.invalidate(first, last)? {
                return Ok(true);
            }
            self.keyframe_wanted = true;
            repair = self.take_repair();
        }
        if repair == Repair::Keyframe {
            encoder.request_keyframe();
        }
        Ok(repair == Repair::Keyframe)
    }

    /// Makes way for the next picture.
    pub fn clear(&mut self) {
        self.frame.clear();
    }

    /// Starts sending a picture predicted from the one `depth` before (0: it's a keyframe).
    fn start(&mut self, depth: u8) {
        let frame = self.next;
        self.next = self.next.wrapping_add(1);
        if depth == 0 {
            let now = Instant::now();
            self.last_keyframe = Some(now);
            self.keyframe_wanted = false;
            for taker in &self.takers {
                let sent = |viewer: &mut Viewer| viewer.needs.keyframe_sent(frame, now);
                self.audience.with(taker.id, sent);
            }
        }
        let header = Header {
            rendition: self.number,
            depth,
            frame,
            sent_us: self.wire.now_us() as u32,
            ..Default::default()
        };
        self.packetizer.start(header, self.wire.form());
    }

    /// Sends the rest of the picture, or all of it if none went early; it's predicted from the
    /// one `depth` before (0: it's a keyframe), and was on the screen at `seen`, if it's a new
    /// one. Returns how many bytes it has.
    pub fn send(&mut self, depth: u8, seen: Option<Instant>) -> Result<usize> {
        let early = self.sending.take();
        let spoiled = mem::take(&mut self.spoiled);
        if early.is_some_and(|(told, _)| spoiled || told != depth) {
            // What went of it is all there is, so nothing can go on from it.
            self.keyframe_wanted = true;
            return Ok(self.frame.len());
        }
        let started = match early {
            Some((_, at)) => at,
            None => {
                self.start(depth);
                Instant::now()
            }
        };
        let loss = |taker: &Taker| self.audience.with(taker.id, |viewer| viewer.loss);
        let losses: Vec<_> = self.takers.iter().filter_map(loss).collect();
        let most = |count| {
            let needed = losses.iter().map(|loss| loss.recovery(count));
            needed.max().unwrap_or(0)
        };
        let count = Cell::new(0);
        let recovery = |packets| {
            count.set(packets);
            most(packets)
        };
        let (wire, frame) = (&self.wire, &self.frame);
        let number = self.next.wrapping_sub(1);
        (self.packetizer).finish(frame, recovery, &mut |packet| wire.send(number, packet))?;
        let longest = self.packetizer.longest();

        for taker in &mut self.takers {
            // The server leaves out what the viewer doesn't need for recovery.
            let own = |viewer: &mut Viewer| {
                let packets = count.get() + LossEstimate::recovery(&viewer.loss, count.get());
                viewer.loss.sent(packets);
                viewer.sent = number;
                packets
            };
            let Some(packets) = self.audience.with(taker.id, own) else {
                continue; // it left just now
            };
            taker.video_bytes += frame.len();
            taker.sent_bytes += frame.len() + (packets - count.get()) * longest;
        }
        self.tally.pictures += 1;
        self.tally.bytes += frame.len() + most(count.get()) * longest;
        if let Some(seen) = seen {
            // Until it started going: the viewer's part starts with its first packet.
            self.tally.took += started.saturating_duration_since(seen);
            self.tally.new += 1;
        }
        Ok(frame.len())
    }

    /// The picture being encoded won't be: what went of it is all there is.
    pub fn abandon(&mut self) {
        self.spoiled = false;
        if self.sending.take().is_some() {
            self.keyframe_wanted = true;
        }
    }
}

/// An encoder puts pictures into it, and what's done of them goes out at once.
impl Out for Broadcast {
    fn frame(&mut self) -> &mut Vec<u8> {
        &mut self.frame
    }

    fn early(&mut self, depth: u8) {
        match self.sending {
            _ if self.spoiled => return,
            Some((told, _)) if told != depth => {
                self.spoiled = true;
                return;
            }
            Some(_) => {}
            None => {
                self.start(depth);
                self.sending = Some((depth, Instant::now()));
            }
        }
        let (wire, number) = (&self.wire, self.next.wrapping_sub(1));
        (self.packetizer).more(&self.frame, &mut |packet| wire.send(number, packet));
    }

    fn spoiled(&mut self) {
        self.spoiled = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{capture::Waker, share::tests::Outbox};
    use koeyo_common::{
        proto::Wishes,
        rate::Congestion,
        video::{Assembler, Report},
    };

    const VIEWER: SessionId = SessionId(2);

    fn broadcast() -> (Broadcast, Arc<Outbox>, Arc<Audience>) {
        let audience = Arc::new(Audience::new(Waker::new().unwrap()));
        audience.watch(VIEWER, Wishes::default());
        let outbox = Arc::new(Outbox::default());
        let wire = Arc::new(Wire::new(SessionId(1), outbox.clone(), Arc::new(|_| {})));
        let mut broadcast = Broadcast::new(10_000_000, audience.clone(), wire);
        broadcast.add(Taker::new(VIEWER, 20_000_000));
        (broadcast, outbox, audience)
    }

    #[test]
    fn pictures_go_out_as_they_are_encoded() {
        let (mut broadcast, outbox, _) = broadcast();
        let picture: Vec<u8> = (0..5000u32).map(|i| i as u8).collect();
        let mut assembler = Assembler::default();
        for (id, depth) in [(0, 0), (1, 1)] {
            broadcast.clear();
            broadcast.frame().extend(&picture[..3000]);
            broadcast.early(depth);
            let early = outbox.video();
            assert_eq!(early.len(), 2, "the full ones");
            broadcast.frame().extend(&picture[3000..]);
            let len = broadcast.send(depth, Some(Instant::now())).unwrap();
            assert_eq!(len, 5000);
            for (header, payload) in early.iter().chain(&outbox.video()) {
                assert_eq!((header.frame, header.depth), (id, depth));
                assembler.add(header, payload.clone(), 0);
            }
            assert_eq!(assembler.take().unwrap().data, picture);
        }
    }

    #[test]
    fn packets_are_as_long_as_the_server_says() {
        let (mut broadcast, outbox, audience) = broadcast();
        let mut sent = |room| {
            broadcast.wire.set_room(room);
            broadcast.clear();
            broadcast.frame().extend([1; 5000]);
            broadcast.send(1, None).unwrap();
            let packets = outbox.video();
            let longest = packets.iter().map(|(_, content)| content.len()).max();
            (packets[0].0.tight, longest.unwrap())
        };
        assert_eq!(sent(0), (false, 1140));
        assert_eq!(sent(1300), (true, 1286));
        // It's a little less on the way to the server.
        assert_eq!(sent(1452), (true, 1386));
        assert_eq!(sent(1159), (false, 1140));
        let number = broadcast.next() - 1;
        assert_eq!(audience.with(VIEWER, |viewer| viewer.sent), Some(number));
    }

    #[test]
    fn viewers_may_leave_at_any_time() {
        let (mut broadcast, outbox, audience) = broadcast();
        broadcast.frame().extend([1; 3000]);
        broadcast.early(0);
        audience.unwatch(VIEWER);
        broadcast.frame().extend([1; 3000]);
        assert_eq!(broadcast.send(0, None).unwrap(), 6000);
        assert_eq!(outbox.video().len(), 6);
        broadcast.follow();
    }

    #[test]
    fn what_is_spoiled_takes_a_keyframe() {
        let (mut broadcast, outbox, _) = broadcast();
        broadcast.send(0, None).unwrap();
        assert_eq!(broadcast.repair_due(), None);
        broadcast.frame().extend([1; 3000]);
        broadcast.early(1);
        broadcast.early(2);
        outbox.video();
        broadcast.send(2, None).unwrap();
        assert_eq!(outbox.video().len(), 0);
        assert!(broadcast.repair_due().is_some());
        // What isn't encoded at all took no number, unless some of it went.
        assert_eq!(broadcast.next(), 2);
        broadcast.abandon();
        assert_eq!(broadcast.next(), 2);
    }

    #[test]
    fn keyframes_keep_apart() {
        let (mut broadcast, _, audience) = broadcast();
        // For the viewer that came.
        assert_eq!(broadcast.take_repair(), Repair::Keyframe);
        broadcast.send(0, None).unwrap();
        // It got something newer, and needs another.
        broadcast.send(1, None).unwrap();
        let report = Report {
            keyframe: true,
            newest: Some(1),
            ..Default::default()
        };
        audience.report(VIEWER, &report);
        let due = broadcast.repair_due().unwrap();
        assert!(due > Instant::now() + KEYFRAME_SPACING / 2);
        assert_eq!(broadcast.take_repair(), Repair::None);
        std::thread::sleep(KEYFRAME_SPACING);
        assert_eq!(broadcast.take_repair(), Repair::Keyframe);
    }

    #[test]
    fn the_bitrate_follows_the_viewer() {
        let (mut broadcast, _, audience) = broadcast();
        assert_eq!(broadcast.target(), FIRST_BITRATE);
        for i in 1..40 {
            broadcast.frame = vec![0; 30_000];
            broadcast.send(u8::from(i > 1), None).unwrap();
            let report = Report {
                congestion: Some(Congestion {
                    queue_us: i * 4_000,
                    received_kbps: 4_000,
                }),
                ..Default::default()
            };
            audience.report(VIEWER, &report);
            std::thread::sleep(Duration::from_millis(10));
            broadcast.follow();
        }
        let bitrate = broadcast.target();
        // (It's told to send far less than arrives, for what's queued to drain.)
        assert!((800_000..4_500_000).contains(&bitrate), "{bitrate}");
    }
}
