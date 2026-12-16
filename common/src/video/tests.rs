use super::*;
use std::collections::BTreeMap;

const ME: SessionId = SessionId(9);

/// Numbers that look random, the same ones each time.
struct Dice(u64);

impl Dice {
    fn roll(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.roll() >> 8) as usize % n
    }

    fn chance(&mut self, p: f64) -> bool {
        (self.roll() >> 11) as f64 / ((1u64 << 53) as f64) < p
    }

    fn picture(&mut self, len: usize) -> Vec<u8> {
        // With zeros at the end now and then, which mustn't get lost.
        let zeros = self.below(4) * self.below(9);
        let byte = |i| {
            if i + zeros >= len {
                0
            } else {
                self.roll() as u8
            }
        };
        (0..len).map(byte).collect()
    }
}

/// The packets of a picture that goes all at once.
fn packets(header: Header, picture: &[u8], recovery: usize) -> Vec<Bytes> {
    let (mut packetizer, mut sent) = (Packetizer::new(ME), Vec::new());
    packetizer.start(header);
    let mut send = |packet| sent.push(packet);
    packetizer.finish(picture, |_| recovery, &mut send).unwrap();
    sent
}

fn read(packet: &Bytes) -> (Header, Bytes) {
    let (kind, from, mut content) = datagram::open(packet).unwrap();
    assert_eq!((kind, from), (Kind::Video, ME));
    assert!(packet.len() <= MAX_PACKET);
    (Header::take(&mut content).unwrap(), content)
}

fn add(assembler: &mut Assembler, packet: &Bytes, now: u64) {
    let (header, payload) = read(packet);
    assembler.add(&header, &payload, now);
}

/// Picture `frame`, predicted from the one before unless it's the first.
fn header(frame: u32) -> Header {
    Header {
        frame,
        depth: u8::from(frame > 0),
        ..Default::default()
    }
}

#[test]
fn pictures_arrive_as_sent() {
    let mut dice = Dice(1);
    let (mut packetizer, mut assembler) = (Packetizer::new(ME), Assembler::default());
    let sizes = [0, 1, 2, 999, 1139, 1140, 1141, 2280, 300_000];
    for (frame, len) in (0..).zip(sizes.into_iter().cycle().take(60)) {
        let picture = dice.picture(len);
        let mut sent = Vec::new();
        packetizer.start(Header {
            rendition: 3,
            sent_us: 5,
            ..header(frame)
        });
        // Bit by bit, as it's encoded.
        let mut send = |packet| sent.push(packet);
        for part in 1..=dice.below(4) {
            packetizer.more(&picture[..len * part / 5], &mut send);
        }
        let recovery = dice.below(3);
        let mut send = |packet| sent.push(packet);
        packetizer
            .finish(&picture, |_| recovery, &mut send)
            .unwrap();
        for packet in &sent {
            let (header, _) = read(packet);
            assert_eq!((header.rendition, header.sent_us), (3, 5));
            add(&mut assembler, packet, 77);
        }
        let arrived = assembler.take().unwrap();
        assert!(arrived.data == picture, "{len} bytes");
        assert_eq!((arrived.id, arrived.came), (frame, 77));
        assert_eq!((arrived.keyframe, arrived.mended), (frame == 0, false));
        assert_eq!(assembler.take(), None);
    }
    assert_eq!(assembler.take_loss(), Some(0.0));
}

#[test]
fn recovery_makes_up_for_losses() {
    let mut dice = Dice(2);
    let mut assembler = Assembler::default();
    for frame in 0..400 {
        let len = [300, 1140 * 2, 20_000][frame as usize % 3] + dice.below(800);
        let picture = dice.picture(len);
        let recovery = 1 + dice.below(5);
        let mut sent = packets(header(frame), &picture, recovery);
        // Any of them may get lost, and they come in any order.
        for _ in 0..recovery {
            sent.remove(dice.below(sent.len()));
        }
        while !sent.is_empty() {
            let packet = sent.swap_remove(dice.below(sent.len()));
            add(&mut assembler, &packet, 0);
        }
        assert_eq!(assembler.take().unwrap().data, picture, "{len} bytes");
    }
    // Less than the packets for recovery suggest, as those don't count.
    let loss = assembler.take_loss().unwrap();
    assert!((0.1..0.4).contains(&loss), "{loss}");
}

#[test]
fn what_is_missing_is_asked_for_and_sent_again() {
    let picture = Dice(3).picture(10_000);
    let (mut assembler, mut recent) = (Assembler::default(), Recent::default());
    let first = packets(header(0), &[1], 0);
    add(&mut assembler, &first[0], 0);
    assert_eq!(assembler.take().unwrap().data, [1]);
    let sent = packets(header(1), &picture, 0);
    assert_eq!(sent.len(), 9);
    for (i, packet) in sent.iter().enumerate() {
        assert!(recent.keep(&read(packet).0, packet.clone(), usize::MAX));
        assert!(!recent.keep(&read(packet).0, packet.clone(), usize::MAX));
        if ![0, 1, 5].contains(&i) {
            add(&mut assembler, packet, 1000);
        }
    }
    // It may only be late.
    let rtt = 20_000;
    assert!(assembler.missing(1000, rtt).is_empty());
    let asked = assembler.missing(1000 + OVERTAKEN, rtt);
    assert_eq!(asked, [(1, vec![(0, 1), (5, 5)])]);
    // Again, but not before there can be an answer.
    assert!(assembler.missing(20_000, rtt).is_empty());
    assert_eq!(assembler.missing(40_000, rtt), asked);

    let mut missing = Missing {
        of: ME,
        rendition: 0,
        frame: 1,
        gaps: asked[0].1.clone(),
    };
    let (found, rest) = recent.find(&missing);
    assert_eq!(rest, None);
    for packet in &found {
        assert!(read(packet).0.resent);
        add(&mut assembler, packet, 41_000);
    }
    let arrived = assembler.take().unwrap();
    assert!(arrived.mended && arrived.data == picture);
    let loss = assembler.take_loss().unwrap();
    assert!((loss - 0.3).abs() < 0.01, "{loss}");

    // What isn't there is told.
    missing.gaps = vec![(7, u16::MAX)];
    assert_eq!(recent.find(&missing).0.len(), 2);
    missing.frame = 2;
    assert_eq!(recent.find(&missing), (vec![], Some(missing.clone())));
    let mut partly = Recent::default();
    for i in [2, 3, 6] {
        partly.keep(&read(&sent[i]).0, sent[i].clone(), usize::MAX);
    }
    (missing.frame, missing.gaps) = (1, vec![ALL]);
    let (found, rest) = partly.find(&missing);
    assert_eq!(found.len(), 3);
    assert_eq!(rest.unwrap().gaps, [(0, 1), (4, 5), (7, 8)]);
}

#[test]
fn only_so_much_is_kept() {
    let mut recent = Recent::default();
    let most = 50 * MAX_PACKET;
    for frame in 0..2000 {
        for packet in packets(header(frame), &vec![7; frame as usize % 5000], 0) {
            recent.keep(&read(&packet).0, packet, most);
        }
        assert!(recent.bytes <= most && recent.frames.len() <= MAX_KEPT);
    }
    let bytes: usize = recent.frames.iter().map(|kept| kept.bytes).sum();
    assert_eq!(recent.bytes, bytes);
}

#[test]
fn it_goes_on_without_what_is_lost() {
    let mut assembler = Assembler::default();
    let one = |frame, depth| {
        let header = Header {
            depth,
            ..header(frame)
        };
        packets(header, &[frame as u8; 2000], 0)
    };
    let mut now = 0;
    // Nothing starts without a keyframe.
    assert!(assembler.needs_keyframe(now));
    for packet in one(6, 1) {
        add(&mut assembler, &packet, now);
    }
    assert_eq!(assembler.take(), None);
    assert!(assembler.needs_keyframe(now));
    assert!(assembler.missing(now + 1_000_000, 0).is_empty());
    let keyframe = one(7, 0);
    add(&mut assembler, &keyframe[0], now);
    assert!(!assembler.needs_keyframe(now), "it's coming");
    add(&mut assembler, &keyframe[1], now);
    assert_eq!(assembler.take().unwrap().id, 7);

    // One of 8 doesn't come, so those after it wait.
    add(&mut assembler, &one(8, 1)[0], now);
    for frame in 9..12 {
        now += 16_000;
        one(frame, 1)
            .iter()
            .for_each(|packet| add(&mut assembler, packet, now));
        assert_eq!(assembler.take(), None);
    }
    let rtt = 10_000;
    assert_eq!(
        assembler.missing(now, rtt)[0],
        (8, vec![(1, u16::MAX)]).into_known()
    );
    assert_eq!(assembler.lost(now, rtt), None);
    now += 40_000;
    assert_eq!(assembler.lost(now, rtt), Some((8, 11)));
    // The sharer predicts 12 from 7, and goes on from there.
    for (frame, depth) in [(12, 5), (13, 1)] {
        one(frame, depth)
            .iter()
            .for_each(|packet| add(&mut assembler, packet, now));
        assert_eq!(assembler.take().unwrap().id, frame);
    }
    assert_eq!(assembler.lost(now, rtt), None);

    // Someone else's loss makes it predict from 11, which was never shown here.
    one(14, 3)
        .iter()
        .for_each(|packet| add(&mut assembler, packet, now));
    assert_eq!(assembler.take(), None);
    assert_eq!(assembler.lost(now, rtt), Some((11, 14)));

    // One that wasn't decoded is as good as that.
    let mut assembler = Assembler::default();
    for frame in 0..2 {
        one(frame, frame.min(1) as u8)
            .iter()
            .for_each(|packet| add(&mut assembler, packet, now));
        assert!(assembler.take().is_some());
    }
    assembler.take_back();
    one(2, 1)
        .iter()
        .for_each(|packet| add(&mut assembler, packet, now));
    assert_eq!(assembler.take(), None);
    assert_eq!(assembler.lost(now, rtt), Some((1, 2)));
    // In the end, it starts anew.
    assert!(!assembler.needs_keyframe(now));
    assert!(assembler.needs_keyframe(now + HOPELESS + 1));
}

trait IntoKnown {
    fn into_known(self) -> (u32, Vec<Gap>);
}

/// The first packet of [`one`] tells that there are two.
impl IntoKnown for (u32, Vec<Gap>) {
    fn into_known(self) -> Self {
        (
            self.0,
            self.1.iter().map(|gap| (gap.0, gap.1.min(1))).collect(),
        )
    }
}

/// Sends a minute of pictures through the server to one viewer, with losses on both ways, and
/// returns how late they were in milliseconds, sorted.
fn watch(loss: f64, trip: u64, estimate: LossEstimate, seed: u64) -> Vec<u64> {
    let mut dice = Dice(seed);
    // What happens when: to the server, or to the viewer.
    enum Event {
        Arrives(Bytes),
        Asked(Missing),
        Shown(Bytes),
    }
    let mut events = BTreeMap::<(u64, u64), Event>::new();
    let (mut recent, mut at_server) = (Recent::default(), Recent::default());
    let mut assembler = Assembler::default();
    let mut count = 0;
    let mut late = Vec::new();
    let frames = 3600;
    for tick in 0..frames * 16 + 1000 {
        let now = tick * 1000;
        let mut add_event = |at: u64, event| {
            count += 1;
            events.insert((at, count), event);
        };
        if tick % 16 == 0 && tick / 16 < frames {
            let frame = (tick / 16) as u32;
            let picture = vec![frame as u8; 30_000 + dice.below(20_000)];
            let recovery = estimate.recovery(picture.len() / MAX_PAYLOAD + 1);
            for packet in packets(header(frame), &picture, recovery) {
                recent.keep(&read(&packet).0, packet.clone(), 8_000_000);
                if !dice.chance(loss) {
                    add_event(now + trip, Event::Arrives(packet));
                }
            }
        }
        while let Some(entry) = events.first_entry().filter(|e| e.key().0 <= now) {
            let mut later = Vec::new();
            match entry.remove() {
                Event::Arrives(packet) => {
                    at_server.keep(&read(&packet).0, packet.clone(), 8_000_000);
                    later.push((trip, Event::Shown(packet)));
                }
                Event::Asked(missing) => {
                    let (found, rest) = at_server.find(&missing);
                    later.extend(found.into_iter().map(|p| (trip, Event::Shown(p))));
                    // From the sharer, a trip there and back.
                    let found = rest.map(|rest| recent.find(&rest).0).unwrap_or_default();
                    later.extend(found.into_iter().map(|p| (2 * trip, Event::Arrives(p))));
                }
                Event::Shown(packet) => add(&mut assembler, &packet, now),
            }
            for (after, event) in later {
                if !dice.chance(loss) {
                    count += 1;
                    events.insert((now + after, count), event);
                }
            }
        }
        while let Some(frame) = assembler.take() {
            assert_eq!(frame.data[0], frame.id as u8);
            late.push(tick - u64::from(frame.id) * 16);
        }
        for (frame, gaps) in assembler.missing(now, 2 * trip) {
            let missing = Missing {
                of: ME,
                rendition: 0,
                frame,
                gaps,
            };
            count += 1;
            events.insert((now + trip, count), Event::Asked(missing));
        }
    }
    assert_eq!(late.len(), frames as usize, "every one arrives");
    late.sort();
    late
}

#[test]
fn pictures_come_in_time_over_bad_networks() {
    let trip = 15_000;
    let at = |late: &[u64], share: f64| late[(late.len() as f64 * share) as usize];
    // Without any losses, they take as long as the way does.
    let late = watch(0.0, trip, LossEstimate::default(), 5);
    assert_eq!((at(&late, 0.5), late.last()), (30, Some(&30)));
    // With a few, the server has what's missing, a round trip later.
    let late = watch(0.001, trip, LossEstimate::default(), 5);
    assert!(at(&late, 0.9) <= 31, "{}", at(&late, 0.9));
    assert!(at(&late, 0.999) <= 100, "{}", at(&late, 0.999));
    // With many, there's recovery.
    let mut estimate = LossEstimate::default();
    estimate.report(0.06);
    let late = watch(0.03, trip, estimate, 5);
    assert!(at(&late, 0.95) <= 31, "{}", at(&late, 0.95));
    assert!(at(&late, 0.999) <= 120, "{}", at(&late, 0.999));
}

#[test]
fn slow_is_not_missing() {
    // Pictures of 10 packets, one every 4 to 30 ms.
    for takes in [4_000, 12_000, 30_000] {
        let mut assembler = Assembler::default();
        let mut asked = 0;
        for i in 0..300_u64 {
            let header = Header {
                frame: (i / 10) as u32,
                depth: u8::from(i >= 10),
                index: (i % 10) as u16,
                count: if i % 10 == 9 { 10 } else { 0 },
                ..Default::default()
            };
            let payload = if i % 10 == 9 {
                &[END][..]
            } else {
                &[1; MAX_PAYLOAD]
            };
            assembler.add(&header, payload, i * takes);
            while assembler.take().is_some() {}
            for after in (0..takes).step_by(1000) {
                asked += assembler.missing(i * takes + after, 20_000).len();
            }
        }
        // It takes a few to know.
        assert!(asked <= 2, "{asked} with {takes}");
    }
    // Neither is what others are in the way of.
    let mut assembler = Assembler::default();
    let packet = |frame, index| Header {
        frame,
        index,
        depth: frame as u8,
        ..Default::default()
    };
    let add = |assembler: &mut Assembler, header: Header, now| {
        assembler.add(&header, &[1; MAX_PAYLOAD], now);
    };
    let last = Header {
        count: 1,
        ..packet(0, 0)
    };
    assembler.add(&last, &[1, END], 0);
    assert!(assembler.take().is_some());
    add(&mut assembler, packet(1, 0), 1_000);
    for i in 1..20 {
        let again = Header {
            resent: true,
            ..last
        };
        add(&mut assembler, again, i * 2_000);
        assert_eq!(assembler.missing(i * 2_000 + 1_000, 20_000), []);
    }
    // But in the end, it is.
    assert_eq!(
        assembler.missing(60_000, 20_000),
        [(1, vec![(1, u16::MAX)])]
    );
}

#[test]
fn recovery_is_as_much_as_it_takes() {
    let mut estimate = LossEstimate::default();
    let [few, some, many] = [1, 30, 300];
    // At first, one is there in case.
    assert_eq!([few, some, many].map(|n| estimate.recovery(n)), [1, 1, 1]);
    assert_eq!(estimate.recovery(0), 0);
    // Once it's clear that nothing gets lost, there's none.
    for _ in 0..100 {
        estimate.sent(1500);
        estimate.report(0.0);
    }
    assert_eq!(estimate.recovery(some), 0);
    estimate.report(0.05);
    let recovery = [few, some, many].map(|n| estimate.recovery(n));
    assert_eq!(recovery[0], 1);
    assert!((5..=8).contains(&recovery[1]), "{recovery:?}");
    assert!((25..=40).contains(&recovery[2]), "{recovery:?}");
    // It doesn't go at once when the losses stop.
    estimate.report(0.0);
    assert!(estimate.recovery(some) >= 4);
    for nonsense in [f32::NAN, -1.0, 9.0, f32::INFINITY] {
        estimate.report(nonsense);
        assert!(estimate.recovery(some) <= some / 2);
    }
}

#[test]
fn nonsense_does_no_harm() {
    let mut dice = Dice(11);
    let mut assembler = Assembler::default();
    let mut recent = Recent::default();
    let (mut frame, mut now) = (0, 0);
    for _ in 0..30_000 {
        now += dice.below(5000) as u64;
        frame = match dice.below(60) {
            0 => dice.roll() as u32,
            1..4 => frame - 2,
            4..20 => frame + 1,
            _ => frame,
        }
        .max(2);
        let few = |dice: &mut Dice| [0, 1, 2, 5, 40, 65535][dice.below(6)];
        let header = Header {
            rendition: 0,
            depth: dice.below(3) as u8,
            resent: dice.chance(0.1),
            index: few(&mut dice),
            count: few(&mut dice),
            recovery: few(&mut dice),
            frame,
            sent_us: 0,
        };
        let len = [0, 1, 2, 30, MAX_PAYLOAD, MAX_PAYLOAD][dice.below(6)];
        let mut packet = BytesMut::new();
        header.put(ME, &mut packet);
        packet.extend(dice.picture(len));
        let packet = packet.freeze();
        let (_, _, mut content) = datagram::open(&packet).unwrap();
        let Some(header) = Header::take(&mut content) else {
            continue;
        };
        assembler.add(&header, &content, now);
        recent.keep(&header, packet, 1_000_000);
        while assembler.take().is_some() {}
        for (frame, gaps) in assembler.missing(now, 1000) {
            assert!(gaps.len() <= MAX_GAPS);
            recent.find(&Missing {
                of: ME,
                rendition: 0,
                frame,
                gaps: [gaps, vec![(9, 3), ALL]].concat(),
            });
        }
        assembler.lost(now, 1000);
        assembler.needs_keyframe(now);
        assert!(assembler.making.len() <= MOST_WAITING as usize);
    }
}

/// A packet of a picture of three.
fn of_three(frame: u32, depth: u8, index: u16) -> (Header, Vec<u8>) {
    let header = Header {
        frame,
        depth,
        index,
        count: 3,
        ..Default::default()
    };
    let payload = match index {
        2 => vec![END],
        _ => vec![1; MAX_PAYLOAD],
    };
    (header, payload)
}

#[test]
fn too_much_is_given_up_for_one_that_does_without() {
    const RTT: u64 = 20_000;
    let mut assembler = Assembler::default();
    let add = |assembler: &mut Assembler, (frame, depth, index), now| {
        let (header, payload) = of_three(frame, depth, index);
        assembler.add(&header, &payload, now);
    };
    for index in 0..3 {
        add(&mut assembler, (10, 0, index), 0);
    }
    assert_eq!(assembler.take().unwrap().id, 10);
    // The middle is missing of each of those that follow.
    let mut asked = Vec::new();
    for i in 0..6 {
        let now = 10_000 * (u64::from(i) + 1);
        add(&mut assembler, (11 + i, 1, 0), now);
        add(&mut assembler, (11 + i, 1, 2), now);
        let missing = assembler.missing(now + 2_000, RTT * 10);
        asked.extend(missing.into_iter().map(|(frame, _)| frame));
        if i < 3 {
            assert_eq!(assembler.lost(now + 2_000, RTT * 10), None);
        }
    }
    // Once it's too many, none is asked for anymore, nor what's predicted from them.
    assert_eq!(asked, [11, 12, 13]);
    assert_eq!(assembler.lost(62_000, RTT * 10), Some((11, 16)));
    // One that does without them is on its way: they don't matter anymore.
    add(&mut assembler, (17, 7, 0), 70_000);
    assert_eq!(assembler.lost(72_000, RTT * 10), None);
    // Something is missing of that as well, which is asked for.
    add(&mut assembler, (17, 7, 2), 72_000);
    let missing = assembler.missing(74_000, RTT * 10);
    assert_eq!(missing, [(17, vec![(1, 1)])]);
    add(&mut assembler, (17, 7, 1), 80_000);
    assert_eq!(assembler.take().unwrap().id, 17);
    assert_eq!(assembler.lost(80_000, RTT * 10), None);
    assert!(!assembler.needs_keyframe(80_000));
}

#[test]
fn so_much_is_sent_again() {
    let mut credit = Credit::default();
    assert!(credit.take(MOST_AGAIN - 10));
    assert!(!credit.take(11));
    credit.sent(400);
    assert!(credit.take(110));
    assert!(!credit.take(1));
    credit.sent(usize::MAX / 2);
    assert!(!credit.take(MOST_AGAIN + 1));
    assert!(credit.take(MOST_AGAIN));
}
