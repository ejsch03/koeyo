//! Passing on what someone shares to those who watch: each packet at once, as it comes.
//!
//! The sharer encodes it in one or more renditions, and says who gets which. A viewer begins
//! with a keyframe, so that's what it waits for, unless one just came. What gets lost on the
//! way here is asked for again at once; what gets lost from here to a viewer is sent again
//! from what's kept.

use bytes::Bytes;
use koeyo_common::{
    datagram::{self, Kind},
    proto::SessionId,
    video::{ALL, Credit, Gap, Header, LossEstimate, Missing, Recent, Report, is_newer},
};
use quinn::Connection;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

/// Bytes of packets that are kept to send them again: some seconds.
const MOST_KEPT: usize = 8 * 1024 * 1024;

/// A viewer may begin with the last keyframe if no more bytes than this came since. They're
/// sent all at once.
const MOST_BEHIND: usize = 512 * 1024;

/// So many pictures in a row are asked for again, if they're missing. With more, the sharer
/// has to start over anyway.
const MOST_SKIPPED: u32 = 8;

/// The most renditions there are at once, with some to spare.
const RENDITIONS: usize = 8;

/// What was asked for is remembered for so many pictures.
const MOST_ASKED: usize = 64;

/// What datagrams go through.
pub trait Line {
    fn send(&self, datagram: Bytes);

    /// How long they take there and back.
    fn rtt(&self) -> Duration;
}

impl Line for Connection {
    fn send(&self, datagram: Bytes) {
        // If it doesn't work, the connection is about to end.
        let _ = self.send_datagram(datagram);
    }

    fn rtt(&self) -> Duration {
        Self::rtt(self)
    }
}

/// What someone shares, and who watches it.
pub struct Stream<L> {
    sharer: SessionId,
    line: L,
    viewers: Vec<Viewer<L>>,
    recent: Recent,
    arrivals: Arrivals,
    /// What the sharer was asked for: renditions and pictures, and when.
    asked: VecDeque<((u8, u32), Instant)>,
    /// The viewer who controls it, if the sharer lets one.
    lent: Option<SessionId>,
}

struct Viewer<L> {
    id: SessionId,
    line: L,
    sound: bool,
    /// What it gets, and what it's to get from the next keyframe on.
    rendition: Option<u8>,
    next: Option<u8>,
    loss: LossEstimate,
    /// How many packets for recovery it gets of a picture.
    recovery: Option<(u32, usize)>,
    again: Credit,
}

impl<L: Line> Stream<L> {
    pub fn new(sharer: SessionId, line: L) -> Self {
        Self {
            sharer,
            line,
            viewers: Vec::new(),
            recent: Recent::default(),
            arrivals: Arrivals::default(),
            asked: VecDeque::new(),
            lent: None,
        }
    }

    /// Everyone who watches.
    pub fn viewers(&self) -> impl Iterator<Item = (SessionId, &L)> {
        self.viewers.iter().map(|viewer| (viewer.id, &viewer.line))
    }

    /// Someone watches, or wants something else now.
    pub fn watch(&mut self, id: SessionId, line: L, sound: bool) {
        if let Some(viewer) = self.viewer(id) {
            viewer.sound = sound;
            return;
        }
        self.viewers.push(Viewer {
            id,
            line,
            sound,
            rendition: None,
            next: None,
            loss: LossEstimate::default(),
            recovery: None,
            again: Credit::default(),
        });
    }

    /// Someone doesn't watch anymore. Returns whether they did.
    pub fn unwatch(&mut self, id: SessionId) -> bool {
        let before = self.viewers.len();
        self.lent = self.lent.filter(|lent| *lent != id);
        self.viewers.retain(|viewer| viewer.id != id);
        self.viewers.len() < before
    }

    fn viewer(&mut self, id: SessionId) -> Option<&mut Viewer<L>> {
        self.viewers.iter_mut().find(|viewer| viewer.id == id)
    }

    /// The sharer gives a viewer another rendition.
    pub fn give(&mut self, id: SessionId, rendition: u8) {
        let Some(viewer) = self.viewers.iter_mut().find(|viewer| viewer.id == id) else {
            return;
        };
        if viewer.rendition == Some(rendition) {
            viewer.next = None; // it changed its mind
            return;
        }
        // Its keyframe may have overtaken this.
        match self.recent.since_keyframe(rendition, MOST_BEHIND) {
            Some(packets) => {
                (viewer.rendition, viewer.next) = (Some(rendition), None);
                viewer.loss.sent(packets.len());
                for packet in packets {
                    viewer.line.send(packet);
                }
            }
            None => viewer.next = Some(rendition),
        }
    }

    /// The sharer sends a packet of a picture.
    pub fn video(&mut self, datagram: &Bytes, mut content: Bytes, now: Instant) {
        let Some(header) = Header::take(&mut content) else {
            return;
        };
        if !self.recent.keep(&header, datagram.clone(), MOST_KEPT) {
            return; // it came before
        }
        if !header.resent {
            let of = self.sharer;
            for (frame, gap) in self.arrivals.gaps(&header) {
                let missing = Missing {
                    of,
                    rendition: header.rendition,
                    frame,
                    gaps: vec![gap],
                };
                self.ask(&missing, now);
            }
        }
        for viewer in &mut self.viewers {
            if viewer.next == Some(header.rendition) && header.depth == 0 {
                viewer.rendition = viewer.next.take();
            }
            if viewer.rendition == Some(header.rendition) && viewer.needs(&header) {
                viewer.loss.sent(1);
                viewer.again.sent(datagram.len());
                viewer.line.send(datagram.clone());
            }
        }
    }

    /// Asks the sharer for packets.
    fn ask(&mut self, missing: &Missing, now: Instant) {
        self.asked
            .push_back(((missing.rendition, missing.frame), now));
        if self.asked.len() > MOST_ASKED {
            self.asked.pop_front();
        }
        let datagram = datagram::encode(Kind::Missing, self.sharer, missing);
        self.line.send(datagram);
    }

    /// The sharer sends what everyone who watches gets.
    pub fn clock(&self, datagram: &Bytes) {
        for viewer in &self.viewers {
            viewer.line.send(datagram.clone());
        }
    }

    /// The sharer sends what can be heard.
    pub fn sound(&self, datagram: &Bytes) {
        for viewer in self.viewers.iter().filter(|viewer| viewer.sound) {
            viewer.line.send(datagram.clone());
        }
    }

    /// A viewer asks for packets.
    pub fn missing(&mut self, id: SessionId, missing: &Missing, now: Instant) {
        let Some(viewer) = self.viewers.iter_mut().find(|viewer| viewer.id == id) else {
            return;
        };
        if viewer.rendition != Some(missing.rendition) {
            return;
        }
        let (found, rest) = self.recent.find(missing);
        for packet in found {
            if !viewer.again.take(packet.len()) {
                return;
            }
            viewer.line.send(packet);
        }
        // What isn't here yet may be on its way, if it was asked for.
        if let Some(rest) = rest {
            let takes = self.line.rtt() * 5 / 4 + Duration::from_millis(4);
            let what = (rest.rendition, rest.frame);
            let mut asked = self.asked.iter();
            if !asked.any(|(asked, at)| *asked == what && now < *at + takes) {
                self.ask(&rest, now);
            }
        }
    }

    /// The sharer lets a viewer control it, instead of whom it let before, or nobody. Returns
    /// who that was.
    pub const fn lend(&mut self, to: Option<SessionId>) -> Option<SessionId> {
        std::mem::replace(&mut self.lent, to)
    }

    /// What someone's mouse and keyboard do, which is for the sharer if it lets them control it.
    pub fn input(&self, id: SessionId, datagram: &Bytes) {
        if self.lent == Some(id) {
            self.line.send(datagram.clone());
        }
    }

    /// The sharer tells whoever controls it how the pointer is.
    pub fn pointer(&self, datagram: &Bytes) {
        for (id, line) in self.viewers() {
            if self.lent == Some(id) {
                line.send(datagram.clone());
            }
        }
    }

    /// A viewer tells the sharer how it goes.
    pub fn report(&mut self, id: SessionId, datagram: &Bytes, report: &Report) {
        let Some(viewer) = self.viewer(id) else {
            return;
        };
        if let Some(loss) = report.chance_of_loss() {
            viewer.loss.report(loss);
        }
        self.line.send(datagram.clone());
    }
}

impl<L> Viewer<L> {
    /// Whether it needs this packet: not those for recovery that its connection doesn't call
    /// for. (Their number is right for the worst one.)
    fn needs(&mut self, header: &Header) -> bool {
        if !header.is_recovery() {
            return true;
        }
        let most = match self.recovery {
            Some((frame, most)) if frame == header.frame => most,
            _ => {
                let most = self.loss.recovery(header.count.into());
                self.recovery = Some((header.frame, most));
                most
            }
        };
        usize::from(header.index - header.count) < most
    }
}

/// Notices what didn't come, of each rendition.
#[derive(Default)]
struct Arrivals(Vec<Arriving>);

/// How far a rendition came.
struct Arriving {
    rendition: u8,
    frame: u32,
    /// The packet that comes next.
    next: u16,
    /// How many have the picture, once that's known.
    count: Option<u16>,
}

impl Arrivals {
    /// What's missing before this packet, which is new. (It may have overtaken that. Then some
    /// come twice, which is better than waiting.)
    fn gaps(&mut self, header: &Header) -> Vec<(u32, Gap)> {
        let Some(at) = (self.0.iter()).position(|a| a.rendition == header.rendition) else {
            if self.0.len() == RENDITIONS {
                self.0.remove(0);
            }
            self.0.push(Arriving::after(header));
            let first = header.index.checked_sub(1);
            let before = first.map(|last| (header.frame, (0, last)));
            return before.into_iter().collect();
        };
        let mut gaps = Vec::new();
        let last = &mut self.0[at];
        if header.frame != last.frame {
            if !is_newer(header.frame, last.frame) {
                return gaps;
            }
            // The end of the one before...
            let end = last.count.map_or(u16::MAX, |count| count - 1);
            if last.next <= end {
                gaps.push((last.frame, (last.next, end)));
            }
            // ...all of those between...
            let between = header.frame.wrapping_sub(last.frame) - 1;
            if between <= MOST_SKIPPED {
                let frames = (1..=between).map(|i| last.frame.wrapping_add(i));
                gaps.extend(frames.map(|frame| (frame, ALL)));
            }
            // ...and the beginning of this one.
            *last = Arriving {
                next: 0,
                ..Arriving::after(header)
            };
        }
        last.count = last.count.or((header.count > 0).then_some(header.count));
        // Not those for recovery.
        let end = last.count.map_or(header.index, |n| header.index.min(n));
        if last.next < end {
            gaps.push((header.frame, (last.next, end - 1)));
        }
        last.next = last.next.max(header.index.saturating_add(1));
        gaps
    }
}

impl Arriving {
    fn after(header: &Header) -> Self {
        Self {
            rendition: header.rendition,
            frame: header.frame,
            next: header.index.saturating_add(1),
            count: (header.count > 0).then_some(header.count),
        }
    }
}

/// How much a client may still send, or have sent.
pub struct Allowance {
    left: f32,
    per_second: f32,
    at_once: f32,
    since: Instant,
}

impl Allowance {
    pub const fn new(per_second: f32, at_once: f32, now: Instant) -> Self {
        Self {
            left: at_once,
            per_second,
            at_once,
            since: now,
        }
    }

    /// Takes so much of it, if there's enough.
    pub fn take(&mut self, amount: f32, now: Instant) -> bool {
        let gained = (now - self.since).as_secs_f32() * self.per_second;
        self.left = (self.left + gained).min(self.at_once);
        self.since = now;
        let enough = self.left >= amount;
        if enough {
            self.left -= amount;
        }
        enough
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use koeyo_common::video::{Assembler, MAX_PAYLOAD, Packetizer};
    use std::{cell::RefCell, rc::Rc};

    const SHARER: SessionId = SessionId(1);

    /// Keeps what's sent.
    #[derive(Clone, Default)]
    struct Kept(Rc<RefCell<Vec<Bytes>>>);

    impl Line for Kept {
        fn send(&self, datagram: Bytes) {
            self.0.borrow_mut().push(datagram);
        }

        fn rtt(&self) -> Duration {
            Duration::from_millis(20)
        }
    }

    impl Kept {
        /// The packets of pictures that were sent: rendition, picture, and index.
        fn video(&self) -> Vec<(u8, u32, u16)> {
            let packets = self.0.take();
            let headers = packets.iter().filter_map(|packet| {
                let (kind, _, mut content) = datagram::open(packet)?;
                let header = (kind == Kind::Video).then(|| Header::take(&mut content));
                header.flatten()
            });
            headers.map(|h| (h.rendition, h.frame, h.index)).collect()
        }

        /// What was asked for.
        fn asked(&self) -> Vec<(u32, Vec<Gap>)> {
            let packets = self.0.take();
            let missing = packets.iter().filter_map(|packet| {
                let (kind, _, content) = datagram::open(packet)?;
                let missing = (kind == Kind::Missing).then(|| datagram::decode(&content));
                missing.flatten()
            });
            missing.map(|m: Missing| (m.frame, m.gaps)).collect()
        }
    }

    /// A picture of so many packets, with some for recovery.
    fn picture(rendition: u8, frame: u32, depth: u8, count: usize, recovery: usize) -> Vec<Bytes> {
        let mut packetizer = Packetizer::new(SHARER);
        packetizer.start(Header {
            rendition,
            frame,
            depth,
            ..Default::default()
        });
        let picture = vec![frame as u8; (count - 1) * MAX_PAYLOAD + 10];
        let mut packets = Vec::new();
        let mut send = |packet| packets.push(packet);
        packetizer
            .finish(&picture, |_| recovery, &mut send)
            .unwrap();
        packets
    }

    fn pass(stream: &mut Stream<Kept>, packets: &[Bytes]) {
        for packet in packets {
            let (_, _, content) = datagram::open(packet).unwrap();
            stream.video(packet, content, Instant::now());
        }
    }

    fn watched() -> (Stream<Kept>, Kept, Kept) {
        let (sharer, viewer) = (Kept::default(), Kept::default());
        let mut stream = Stream::new(SHARER, sharer.clone());
        stream.watch(SessionId(2), viewer.clone(), true);
        (stream, sharer, viewer)
    }

    #[test]
    fn viewers_begin_with_a_keyframe() {
        let (mut stream, _, viewer) = watched();
        pass(&mut stream, &picture(0, 0, 0, 1, 0));
        assert_eq!(viewer.video(), [], "it wasn't given any");
        // That came just before.
        stream.give(SessionId(2), 0);
        pass(&mut stream, &picture(0, 1, 1, 2, 0));
        assert_eq!(viewer.video(), [(0, 0, 0), (0, 1, 0), (0, 1, 1)]);
        // It goes on with the old one until there's a keyframe of the new one.
        stream.give(SessionId(2), 1);
        pass(&mut stream, &picture(1, 7, 1, 1, 0));
        pass(&mut stream, &picture(0, 2, 1, 1, 0));
        pass(&mut stream, &picture(1, 8, 0, 1, 0));
        pass(&mut stream, &picture(0, 3, 1, 1, 0));
        pass(&mut stream, &picture(1, 9, 1, 1, 0));
        assert_eq!(viewer.video(), [(0, 2, 0), (1, 8, 0), (1, 9, 0)]);
        // One that comes later doesn't get all since a long time ago.
        for frame in 10..30 {
            pass(&mut stream, &picture(1, frame, 1, 40, 0));
        }
        let late = Kept::default();
        stream.watch(SessionId(3), late.clone(), false);
        stream.give(SessionId(3), 1);
        assert_eq!(late.video(), []);
        pass(&mut stream, &picture(1, 30, 0, 1, 0));
        assert_eq!(late.video(), [(1, 30, 0)]);
        assert!(stream.unwatch(SessionId(3)));
        assert!(!stream.unwatch(SessionId(3)));
        pass(&mut stream, &picture(1, 31, 1, 1, 0));
        assert_eq!(late.video(), []);
    }

    #[test]
    fn what_is_missing_here_is_asked_for_at_once() {
        let (mut stream, sharer, _) = watched();
        let first = picture(0, 0, 0, 5, 1);
        pass(&mut stream, &first[..1]);
        assert_eq!(sharer.asked(), []);
        pass(&mut stream, &first[3..4]);
        assert_eq!(sharer.asked(), [(0, vec![(1, 2)])]);
        // That overtook the one before, which isn't asked for again.
        pass(&mut stream, &first[2..3]);
        assert_eq!(sharer.asked(), []);
        // The last one, though not the one for recovery, a whole picture, and the start of
        // the next.
        pass(&mut stream, &picture(0, 2, 1, 3, 0)[1..]);
        let asked = [(0, vec![(4, 4)]), (1, vec![ALL]), (2, vec![(0, 0)])];
        assert_eq!(sharer.asked(), asked);
        // Only those for recovery are missing.
        let third = picture(0, 3, 1, 2, 3);
        pass(&mut stream, &third[..2]);
        pass(&mut stream, &third[4..]);
        pass(&mut stream, &picture(0, 4, 1, 1, 0));
        assert_eq!(sharer.asked(), []);
    }

    #[test]
    fn what_viewers_miss_is_sent_again() {
        let (mut stream, sharer, viewer) = watched();
        stream.give(SessionId(2), 0);
        let mut packets = picture(0, 0, 0, 5, 0);
        let lost = packets.remove(3);
        pass(&mut stream, &packets);
        assert_eq!(sharer.asked(), [(0, vec![(3, 3)])]);
        assert_eq!(viewer.video().len(), 4);
        let mut missing = Missing {
            of: SHARER,
            rendition: 0,
            frame: 0,
            gaps: vec![(1, 1), (3, 4)],
        };
        let now = Instant::now();
        stream.missing(SessionId(2), &missing, now);
        // The sharer was just asked for the other.
        assert_eq!(viewer.video(), [(0, 0, 1), (0, 0, 4)]);
        assert_eq!(sharer.asked(), []);
        stream.missing(SessionId(2), &missing, now + Duration::from_millis(100));
        assert_eq!(viewer.video(), [(0, 0, 1), (0, 0, 4)]);
        assert_eq!(sharer.asked(), [(0, vec![(3, 3)])]);
        pass(&mut stream, &[lost.clone(), lost]);
        assert_eq!(viewer.video(), [(0, 0, 3)], "once");
        // Nobody gets what isn't for them.
        missing.rendition = 1;
        stream.missing(SessionId(2), &missing, now);
        stream.missing(SessionId(3), &missing, now);
        assert_eq!((viewer.video(), sharer.asked()), (vec![], vec![]));
    }

    #[test]
    fn recovery_is_for_those_who_need_it() {
        let (mut stream, sharer, good) = watched();
        let bad = Kept::default();
        stream.watch(SessionId(3), bad.clone(), true);
        stream.give(SessionId(2), 0);
        stream.give(SessionId(3), 0);
        pass(&mut stream, &picture(0, 0, 0, 20, 0));
        let report = |loss| Report {
            to: SHARER,
            loss: Some(loss),
            ..Default::default()
        };
        for frame in 1..200 {
            pass(&mut stream, &picture(0, frame, 1, 20, 0));
            for (id, loss) in [(2, 0.0), (3, 0.05)] {
                stream.report(SessionId(id), &Bytes::new(), &report(loss));
            }
        }
        good.video();
        bad.video();
        sharer.0.take();
        pass(&mut stream, &picture(0, 200, 1, 20, 5));
        let (good, bad) = (good.video().len(), bad.video().len());
        // (One, until it's clear that nothing gets lost at all.)
        assert!(good == 21 && bad == 25, "{good}, {bad}");
    }

    #[test]
    fn viewers_hear_what_they_want() {
        let (mut stream, _, viewer) = watched();
        let sound = Bytes::from_static(b"sound");
        stream.sound(&sound);
        stream.watch(SessionId(2), viewer.clone(), false);
        stream.sound(&sound);
        stream.clock(&Bytes::from_static(b"clock"));
        assert_eq!(viewer.0.take(), ["sound", "clock"]);
    }

    #[test]
    fn only_the_one_it_is_lent_to_controls_it() {
        let (mut stream, sharer, viewer) = watched();
        let (other, other_line) = (SessionId(3), Kept::default());
        stream.watch(other, other_line.clone(), false);
        let (input, pointer) = (Bytes::from_static(b"input"), Bytes::from_static(b"pointer"));
        let used = |stream: &Stream<Kept>| {
            stream.input(SessionId(2), &input);
            stream.input(other, &input);
            stream.pointer(&pointer);
            [&sharer, &viewer, &other_line].map(|line| line.0.take().len())
        };
        assert_eq!(used(&stream), [0, 0, 0]);
        assert_eq!(stream.lend(Some(SessionId(2))), None);
        assert_eq!(used(&stream), [1, 1, 0]);
        assert_eq!(stream.lend(Some(other)), Some(SessionId(2)));
        assert_eq!(used(&stream), [1, 0, 1]);
        // It ends with their watching, for good.
        stream.unwatch(other);
        stream.watch(other, other_line.clone(), false);
        assert_eq!(used(&stream), [0, 0, 0]);
    }

    /// From the sharer through the server to a viewer, with losses on both ways, and time
    /// passing on each.
    #[test]
    fn pictures_get_through_both_bad_connections() {
        const ONE_WAY: u64 = 15_000;
        const RTT: u64 = 2 * ONE_WAY;
        for (loss, most_late) in [(0.0, 0.0), (0.005, 0.01), (0.03, 0.02)] {
            let (mut stream, to_sharer, to_viewer) = watched();
            stream.give(SessionId(2), 0);
            let start = Instant::now();
            let mut assembler = Assembler::default();
            let mut packetizer = Packetizer::new(SHARER);
            let mut kept = Recent::default();
            let mut estimate = LossEstimate::default();
            // What's on its way: to the server, to the viewer, and back.
            let mut up = VecDeque::new();
            let mut down = VecDeque::new();
            let mut back = VecDeque::<(u64, Bytes)>::new();
            let mut again = VecDeque::<(u64, Bytes)>::new();
            let mut random = 1u64;
            let mut is_lost = |loss: f64| {
                random ^= random << 13;
                random ^= random >> 7;
                random ^= random << 17;
                ((random >> 40) as f64 / (1u64 << 24) as f64) < loss
            };
            let (mut shown, mut late, mut keyframes, mut wants_keyframe) = (0, 0, 0, true);
            let (mut sent_at, mut reported) = (Vec::new(), 0);
            let mut last = None;
            const FRAMES: u32 = 1200;
            for now in (0..).step_by(250) {
                let frame = (now / 16_000) as u32;
                if now % 16_000 == 0 && frame < FRAMES {
                    let keyframe = std::mem::take(&mut wants_keyframe);
                    keyframes += u32::from(keyframe);
                    packetizer.start(Header {
                        rendition: 0,
                        frame,
                        depth: u8::from(!keyframe),
                        sent_us: now as u32,
                        ..Default::default()
                    });
                    let picture = vec![frame as u8; 30 * MAX_PAYLOAD];
                    let mut packets = Vec::new();
                    let recovery = |count| estimate.recovery(count);
                    packetizer
                        .finish(&picture, recovery, &mut |packet| packets.push(packet))
                        .unwrap();
                    estimate.sent(packets.len());
                    for packet in packets {
                        let (_, _, mut content) = datagram::open(&packet).unwrap();
                        let header = Header::take(&mut content).unwrap();
                        kept.keep(&header, packet.clone(), MOST_KEPT);
                        up.push_back((now + ONE_WAY, packet));
                    }
                    sent_at.push(now);
                }
                let at = start + Duration::from_micros(now);
                while up.front().is_some_and(|(due, _)| *due <= now) {
                    let (_, packet) = up.pop_front().unwrap();
                    if !is_lost(loss) {
                        let (_, _, content) = datagram::open(&packet).unwrap();
                        stream.video(&packet, content, at);
                    }
                }
                let asked = to_sharer.0.take();
                back.extend(asked.into_iter().map(|asked| (now + ONE_WAY, asked)));
                while back.front().is_some_and(|(due, _)| *due <= now) {
                    let (_, _, content) = datagram::open(&back.pop_front().unwrap().1).unwrap();
                    if let Some(missing) = datagram::decode::<Missing>(&content) {
                        let found = kept.find(&missing).0;
                        up.extend(found.into_iter().map(|packet| (now + ONE_WAY, packet)));
                    }
                }
                let passed = to_viewer.0.take();
                down.extend(passed.into_iter().map(|packet| (now + ONE_WAY, packet)));
                while down.front().is_some_and(|(due, _)| *due <= now) {
                    let (_, packet) = down.pop_front().unwrap();
                    if !is_lost(loss) {
                        let (_, _, mut content) = datagram::open(&packet).unwrap();
                        let header = Header::take(&mut content).unwrap();
                        assembler.add(&header, &content, now);
                    }
                }
                while let Some(picture) = assembler.take() {
                    assert!(last.is_none_or(|last| is_newer(picture.id, last)));
                    last = Some(picture.id);
                    shown += 1;
                    late += u32::from(now - sent_at[picture.id as usize] > 2 * ONE_WAY + 10_000);
                }
                for (frame, gaps) in assembler.missing(now, RTT) {
                    let missing = Missing {
                        of: SHARER,
                        rendition: 0,
                        frame,
                        gaps,
                    };
                    again.push_back((now + ONE_WAY, {
                        datagram::encode(Kind::Missing, SessionId(2), &missing)
                    }));
                }
                while again.front().is_some_and(|(due, _)| *due <= now) {
                    let (_, _, content) = datagram::open(&again.pop_front().unwrap().1).unwrap();
                    let missing = datagram::decode(&content).unwrap();
                    stream.missing(SessionId(2), &missing, at);
                }
                if now >= reported + 50_000 {
                    reported = now;
                    if let Some(loss) = assembler.take_loss() {
                        estimate.report(loss);
                        let report = Report {
                            loss: Some(loss),
                            ..Default::default()
                        };
                        stream.report(SessionId(2), &Bytes::new(), &report);
                        to_sharer.0.take();
                    }
                    wants_keyframe |= assembler.needs_keyframe(now) && now > 100_000;
                }
                if now > u64::from(FRAMES) * 16_000 + 500_000 {
                    break;
                }
            }
            let share = f64::from(late) / f64::from(FRAMES);
            assert!(shown >= FRAMES - 1 && keyframes == 1, "{loss}: {shown}");
            assert!(share <= most_late, "{loss}: {share}");
        }
    }

    #[test]
    fn talking_is_allowed_and_flooding_is_not() {
        let start = Instant::now();
        let sent = |every: Duration, count: u32| {
            let mut allowance = Allowance::new(100.0, 50.0, start);
            let sent = (0..count).filter(|i| allowance.take(1.0, start + every * *i));
            sent.count()
        };
        assert_eq!(sent(Duration::from_millis(20), 5000), 5000);
        // Ten times as much for ten seconds.
        let passed = sent(Duration::from_millis(1), 10_000);
        assert!((1000..1100).contains(&passed), "{passed}");
    }
}
