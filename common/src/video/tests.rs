use super::*;
use std::collections::BTreeMap;

const ME: SessionId = SessionId(9);

/// Every way to write packets, and some lengths.
const FORMS: [Form; 4] = [
    Form::Plain,
    Form::Tight(MAX_PACKET),
    Form::Tight(1414),
    Form::Tight(LONGEST),
];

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
    packets_in(Form::Plain, header, picture, recovery)
}

fn packets_in(form: Form, header: Header, picture: &[u8], recovery: usize) -> Vec<Bytes> {
    let (mut packetizer, mut sent) = (Packetizer::new(ME), Vec::new());
    packetizer.start(header, form);
    let mut send = |packet| sent.push(packet);
    packetizer.finish(picture, |_| recovery, &mut send).unwrap();
    sent
}

fn read(packet: &Bytes) -> (Header, Bytes) {
    let (kind, from, mut content) = datagram::open(packet).unwrap();
    assert_eq!(from, ME);
    let header = Header::take(kind, &mut content).unwrap();
    assert_eq!(header.tight, kind == Kind::Tight);
    assert!(packet.len() <= if header.tight { LONGEST } else { MAX_PACKET });
    (header, content)
}

fn add(assembler: &mut Assembler, packet: &Bytes, now: u64) {
    let (header, payload) = read(packet);
    assembler.add(&header, payload, now);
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
    for form in FORMS {
        let full = form.payload(1);
        let few = [0, 1, 2, 999, 300_000];
        let edges = [full - 2, full - 1, full, full + 1, 2 * full, 2 * full - 1];
        arrive_as_sent(form, &[&few[..], &edges].concat());
    }
}

fn arrive_as_sent(form: Form, sizes: &[usize]) {
    let mut dice = Dice(1);
    let (mut packetizer, mut assembler) = (Packetizer::new(ME), Assembler::default());
    const SENT: u32 = 0x12_3400;
    for (frame, len) in (0..).zip(sizes.iter().copied().cycle().take(90)) {
        let picture = dice.picture(len);
        let mut sent = Vec::new();
        let header = Header {
            rendition: 3,
            sent_us: SENT,
            ..header(frame)
        };
        packetizer.start(header, form);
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
            assert_eq!((header.rendition, header.sent_us), (3, SENT));
            add(&mut assembler, packet, 77);
        }
        let arrived = assembler.take().unwrap();
        assert!(arrived.data == picture, "{len} bytes as {form:?}");
        assert_eq!((arrived.id, arrived.came), (frame, 77));
        assert_eq!((arrived.keyframe, arrived.mended), (frame == 0, false));
        assert_eq!(assembler.take(), None);
    }
    assert_eq!(assembler.take_loss(), Some(0.0));
}

#[test]
fn recovery_makes_up_for_losses() {
    for form in FORMS {
        make_up_for_losses(form);
    }
}

fn make_up_for_losses(form: Form) {
    let mut dice = Dice(2);
    let mut assembler = Assembler::default();
    for frame in 0..400 {
        let len = [0, 300, 1140 * 2, 20_000][frame as usize % 4] + dice.below(800);
        let picture = dice.picture(len);
        let recovery = 1 + dice.below(5);
        let mut sent = packets_in(form, header(frame), &picture, recovery);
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
    for form in FORMS {
        ask_for_what_is_missing(form);
    }
}

fn ask_for_what_is_missing(form: Form) {
    let picture = Dice(3).picture(8 * form.payload(1) + 700);
    let (mut assembler, mut recent) = (Assembler::default(), Recent::default());
    let packets = |header, picture: &[u8], recovery| packets_in(form, header, picture, recovery);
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
fn tight_packets_say_little() {
    let of = |len: usize, recovery, frame, depth| {
        let header = Header {
            depth,
            ..header(frame)
        };
        let sent = packets_in(Form::Tight(1414), header, &vec![1; len], recovery);
        let sizes = sent.iter().map(|packet| packet.len()).collect::<Vec<_>>();
        (sizes, sent.iter().map(|packet| read(packet).0).collect())
    };
    // What's in it, and where it ends.
    let (sizes, headers): (_, Vec<Header>) = of(50, 0, 70_000, 1);
    assert_eq!(sizes, [50 + 1 + 9]);
    let (frame, depth, count) = (headers[0].frame, headers[0].depth, headers[0].count);
    assert_eq!((frame, depth, count), (70_000 - 65_536, 1, 1));
    // With recovery, which is as large as that, and even.
    assert_eq!(of(50, 1, 5, 1).0, [50 + 1 + 11, 52 + 11]);
    // One that says how far back the one is that it's predicted from.
    assert_eq!(of(50, 0, 5, 0).0, [50 + 1 + 10]);
    let (sizes, headers): (_, Vec<Header>) = of(3000, 0, 5, 1);
    assert_eq!(sizes, [1400 + 10, 1400 + 10, 3000 - 2 * 1400 + 1 + 9]);
    assert!(headers.iter().all(|h| h.count == 3));
    let (sizes, headers): (_, Vec<Header>) = of(10 * 1400, 0, 5, 1);
    assert_eq!(sizes[..8], [1400 + 9; 8]);
    let counts: Vec<u16> = headers.iter().map(|header| header.count).collect();
    assert_eq!(counts[..8], [0; 8]);
    assert_eq!(counts[8..], [11; 3]);
    // With recovery, all are as large as each other rather than that larger than they need be.
    assert_eq!(
        of(3000, 1, 5, 1).0,
        [1002 + 11, 1002 + 11, 997 + 11, 1002 + 11]
    );
    // The longest there are, with everything that they may say.
    let (sizes, _): (_, Vec<Header>) = of(3_000_000, 3, 5, 9);
    assert!(sizes.iter().all(|size| *size <= 1414));
    assert!(sizes.iter().max() >= Some(&1412));
    // Too many to count in tight ones.
    let (_, headers) = of(24_000_000, 3, 5, 9);
    assert!(headers.len() > FEW && headers.iter().all(|header| !header.tight));
}

#[test]
fn what_tight_packets_leave_out_is_known() {
    assert_eq!(nearest_picture(5, 3), 5);
    assert_eq!(nearest_picture(5, 65_530), 65_536 + 5);
    assert_eq!(nearest_picture(65_530, 65_536 + 5), 65_530);
    assert_eq!(nearest_picture(70_005, 5), 70_005 - 65_536);
    assert_eq!(nearest_picture(2, u32::MAX), 2);
    assert_eq!(nearest_picture(u32::MAX, 2), u32::MAX);
    // Long after the numbers start over: pictures go on, and so do their times.
    let mut assembler = Assembler::default();
    let mut newest = None;
    let (mut sent, mut came) = (None, 0);
    for i in 0..200_u32 {
        let header = Header {
            sent_us: (u32::MAX - 1_000_000).wrapping_add(i * 16_667),
            ..header(i.wrapping_add(65_400))
        };
        let depth = u8::from(i > 0);
        let packets = packets_in(Form::Tight(1414), Header { depth, ..header }, &[1], 0);
        let (mut arrived, payload) = read(&packets[0]);
        let now = u64::from(i) * 16_667 + 30_000 + u64::from(i % 7) * 900;
        let about = sent.map(|sent: u32| sent.wrapping_add((now - came) as u32));
        arrived.complete(newest, about);
        assembler.add(&arrived, payload, now);
        assert_eq!(assembler.take().unwrap().id, arrived.frame);
        if let (Some(newest), Some(sent)) = (newest, sent) {
            assert_eq!(arrived.frame, newest + 1);
            let since = arrived.sent_us.wrapping_sub(sent);
            assert!((16_667 - 256..=16_667 + 256).contains(&since), "{since}");
        }
        (newest, sent, came) = (Some(arrived.frame), Some(arrived.sent_us), now);
    }
}

#[test]
fn packets_are_as_long_as_gets_to_everyone() {
    assert_eq!(Form::of(1414, 1414), Form::Tight(1414));
    assert_eq!(Form::of(1300, 1414), Form::Tight(1300));
    assert_eq!(Form::of(1414, 1200), Form::Tight(1200));
    assert_eq!(Form::of(9000, 9000), Form::Tight(LONGEST));
    // Someone doesn't take them, or they'd be shorter than the plain ones.
    assert_eq!(Form::of(0, 1414), Form::Plain);
    assert_eq!(Form::of(1159, 1414), Form::Plain);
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
fn watch(form: Form, loss: f64, trip: u64, estimate: LossEstimate, seed: u64) -> Vec<u64> {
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
            let recovery = estimate.recovery(picture.len() / form.payload(1) + 1);
            for packet in packets_in(form, header(frame), &picture, recovery) {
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
    come_in_time(Form::Plain);
}

#[test]
fn pictures_come_in_time_in_tight_packets() {
    come_in_time(Form::Tight(1414));
}

fn come_in_time(form: Form) {
    let trip = 15_000;
    let watch = |loss, trip, estimate, seed| watch(form, loss, trip, estimate, seed);
    let at = |late: &[u64], share: f64| late[(late.len() as f64 * share) as usize];
    // Without any losses, they take as long as the way does.
    let late = watch(0.0, trip, LossEstimate::default(), 5);
    assert_eq!((at(&late, 0.5), late.last()), (30, Some(&30)));
    // With a few, the server has what's missing, a round trip later.
    let late = watch(0.001, trip, LossEstimate::default(), 5);
    assert!(at(&late, 0.9) <= 31, "{}", at(&late, 0.9));
    assert!(at(&late, 0.999) <= 100, "{}", at(&late, 0.999));
    // With many, there's recovery.
    // (They get lost on both ways.)
    let late = watch(0.03, trip, after(&[(40, 0.06)]), 5);
    assert!(at(&late, 0.95) <= 31, "{}", at(&late, 0.95));
    assert!(at(&late, 0.999) <= 120, "{}", at(&late, 0.999));
}

#[test]
fn losses_in_a_row_take_more_recovery() {
    // One in a hundred, evenly, or five at a time.
    let evenly = after(&[(200, 0.01)]);
    let mut at_once = LossEstimate::default();
    for i in 0..200 {
        at_once.sent(100);
        at_once.report(if i % 5 == 0 { 0.05 } else { 0.0 });
    }
    assert!((evenly.share() - at_once.share()).abs() < 0.002);
    let [few, many] = [evenly, at_once].map(|estimate| estimate.recovery(35));
    assert!((2..=5).contains(&few), "{few}");
    assert!(many > few + 2, "{many}");
}

#[test]
fn chances_of_losses_are_right() {
    // As they come, by trying.
    for (packets, loss, in_a_row) in [(40, 0.02, 1.0), (40, 0.05, 3.0), (400, 0.03, 2.0)] {
        let mut dice = Dice(77);
        const TIMES: usize = 40_000;
        let mut more = vec![0; packets];
        let mut is_lost = false;
        for _ in 0..TIMES {
            let lost = (0..packets).filter(|_| {
                let chance = match is_lost {
                    true => 1.0 - 1.0 / in_a_row,
                    false => loss / in_a_row / (1.0 - loss),
                };
                is_lost = dice.chance(chance);
                is_lost
            });
            for more in &mut more[..lost.count()] {
                *more += 1;
            }
        }
        let chances = more_lost(packets as f64, loss, in_a_row);
        for (few, (chance, more)) in chances.zip(more).enumerate().take(packets / 4) {
            let seen = f64::from(more) / TIMES as f64;
            assert!(
                (chance - seen).abs() < 0.04,
                "{few} of {packets}: {chance}, not {seen}"
            );
        }
    }
    // However many there are.
    let chance = |packets: f64, few| more_lost(packets, 0.3, 2.0).nth(few).unwrap();
    assert!(chance(15_000.0, 4000) > 0.999);
    assert!(chance(15_000.0, 5000) < 0.001);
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
                vec![END]
            } else {
                vec![1; MAX_PAYLOAD]
            };
            assembler.add(&header, payload.into(), i * takes);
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
        assembler.add(&header, vec![1; MAX_PAYLOAD].into(), now);
    };
    let last = Header {
        count: 1,
        ..packet(0, 0)
    };
    assembler.add(&last, Bytes::from_static(&[1, END]), 0);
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

/// What's known after so many reports of 100 packets each, one group after another, with such
/// losses.
fn after(reports: &[(usize, f32)]) -> LossEstimate {
    let mut estimate = LossEstimate::default();
    for &(count, loss) in reports {
        for _ in 0..count {
            estimate.sent(100);
            estimate.report(loss);
        }
    }
    estimate
}

#[test]
fn recovery_is_as_much_as_it_takes() {
    let of = |estimate: LossEstimate| [1, 3, 30, 300].map(|n| estimate.recovery(n));
    // At first, there's some in case. (Those that take little wait for what gets lost.)
    let [one, few, some, many] = of(LossEstimate::default());
    assert_eq!((one, few), (0, 0));
    assert!((1..=3).contains(&some) && (3..=9).contains(&many));
    assert_eq!(LossEstimate::default().recovery(0), 0);
    // Once it's clear that next to nothing gets lost, there's none.
    let clean = after(&[(400, 0.0)]);
    assert_eq!(of(clean)[..3], [0; 3]);
    // One that gets lost doesn't change that.
    assert_eq!(of(after(&[(400, 0.0), (1, 0.01), (20, 0.0)]))[..3], [0; 3]);
    // Many do, all of a sudden.
    let [one, few, some, many] = of(after(&[(400, 0.0), (30, 0.05)]));
    assert_eq!((one, few), (1, 1));
    assert!((4..=12).contains(&some), "{some}");
    assert!((22..=45).contains(&many), "{many}");
    // It doesn't go at once when the losses stop, but in some seconds.
    let ended = |ago| of(after(&[(400, 0.0), (100, 0.05), (ago, 0.0)]))[2];
    assert!(ended(10) >= 3, "{}", ended(10));
    assert_eq!(ended(2000), 0);
    for nonsense in [f32::NAN, -1.0, 9.0, f32::INFINITY] {
        let mut estimate = clean;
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
            tight: dice.chance(0.5),
            rendition: 0,
            depth: dice.below(3) as u8,
            resent: dice.chance(0.1),
            index: few(&mut dice),
            count: few(&mut dice),
            recovery: few(&mut dice),
            frame,
            sent_us: 0,
        };
        let len = [0, 1, 2, 30, 1400, MAX_PAYLOAD, MAX_PAYLOAD][dice.below(7)];
        let mut packet = BytesMut::new();
        header.put(ME, &mut packet);
        packet.extend(dice.picture(len));
        let packet = packet.freeze();
        let (kind, _, mut content) = datagram::open(&packet).unwrap();
        let Some(mut header) = Header::take(kind, &mut content) else {
            continue;
        };
        header.complete(Some(frame), None);
        assembler.add(&header, content, now);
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
        assembler.add(&header, payload.into(), now);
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
