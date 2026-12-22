//! What's shared: pictures, as HEVC, cut into packets that go in datagrams.
//!
//! Whoever shares sends each picture once, and the server passes its packets on to those who
//! watch, as they come. Packets that get lost are made up for in three ways, each slower than
//! the one before, and needed less often:
//!
//! 1. Recovery packets (Reed-Solomon), when there are losses: any of them stands in for any
//!    packet of its picture that got lost.
//! 2. The server keeps the last packets, and sends those again that a viewer misses
//!    ([`Missing`]). What the server misses itself, it gets from the sharer the same way.
//! 3. The sharer's encoder stops predicting from what got lost ([`Report::lost`]), so that
//!    pictures are whole again without it, or starts over ([`Report::keyframe`]).

use crate::{
    datagram::{self, Kind},
    proto::SessionId,
    rate::Congestion,
};
use bytes::{Buf, BufMut, Bytes, BytesMut};
use reed_solomon_simd::{ReedSolomonDecoder, ReedSolomonEncoder};
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, iter, mem};

/// The longest packet, as a datagram, that fits wherever QUIC works at all.
pub const MAX_PACKET: usize = 1160;

/// The longest that there is anywhere: more doesn't fit in what networks pass on.
pub const LONGEST: usize = 1452;

/// The bytes of a packet before what it has of the picture, as [`Form::Plain`].
const HEADER: usize = datagram::HEADER + 17;

/// What a full one of those has of the picture.
pub const MAX_PAYLOAD: usize = MAX_PACKET - HEADER;

/// Where [`RESENT`] is in those.
const FLAGS_AT: usize = datagram::HEADER + 2;
const RESENT: u8 = 1;

// What the first byte of a tight one says, beside [`TIGHT`]:

/// It's sent again.
const AGAIN: u8 = 1;
/// It's the last that has the picture, so its place tells how many do.
const LAST: u8 = 2;
/// It says how many have it...
const COUNTED: u8 = 4;
/// ...and how many there are for recovery besides.
const RECOVERY: u8 = 8;
/// The picture isn't predicted from the one before it, so it says how far back that one is.
const FAR: u8 = 16;
const TIGHT_FLAGS: u8 = AGAIN | LAST | COUNTED | RECOVERY | FAR;

/// Not each packet has to say how many there are: with so many of the last ones that do, it's
/// clear at once what's missing when the end of a picture gets lost.
const TELLING: usize = 3;

/// The bytes that every tight packet begins with: its flags, who it's from, the rendition, the
/// picture's number and when it was sent.
const TIGHT_HEADER: usize = datagram::HEADER + 5;

/// How exact it is when a picture was sent, in tight packets: they have the microseconds
/// without so many bits, which leaves enough to tell for 16 seconds which moment is meant.
const TICK_BITS: u32 = 8;

/// The most packets of a picture: they're counted in 16 bits, with those for recovery.
const MAX_COUNT: usize = u16::MAX as usize;

/// Follows a picture's last byte. What the last packet is filled up with for recovery is
/// zeros, which the picture may end with too: when that packet is restored, this tells where
/// the picture ended.
const END: u8 = 0x80;

/// How packets are written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Form {
    /// As [`Kind::Video`], which every client takes: [`MAX_PACKET`] long, 20 bytes of which
    /// say what it is.
    #[default]
    Plain,
    /// As [`Kind::Tight`]: up to so long, which is as long as gets through to everyone. About 10
    /// bytes say what it is. What can be told from the packets before isn't among that: of the
    /// picture's number and of the time, there's only the end ([`Header::complete`]).
    Tight(usize),
}

impl Form {
    /// The longest packets that get to a server whose network passes on so much, and from there
    /// to everyone if that has room for so much.
    pub fn of(room: usize, network: usize) -> Self {
        match room.min(network).min(LONGEST) {
            // It would be of no use.
            0..MAX_PACKET => Self::Plain,
            longest => Self::Tight(longest),
        }
    }

    /// How much a full packet has of a picture that's predicted from the one `depth` before.
    /// It's even, as recovery needs that.
    const fn payload(self, depth: u8) -> usize {
        match self {
            Self::Plain => MAX_PAYLOAD,
            Self::Tight(longest) => {
                let far = if depth == 1 { 0 } else { 1 };
                // Its place, and how many there are: less than 16384 of each in all but
                // enormous pictures, which take plain ones.
                (longest - TIGHT_HEADER - far - 3 * 2) & !1
            }
        }
    }
}

/// So many packets can be counted in two bytes.
const FEW: usize = 1 << 14;

/// Writes a number in as few bytes as it takes, seven bits in each.
fn put_number(mut number: u16, to: &mut BytesMut) {
    while number >= 0x80 {
        to.put_u8(number as u8 | 0x80);
        number >>= 7;
    }
    to.put_u8(number as u8);
}

fn take_number(from: &mut Bytes) -> Option<u16> {
    let mut number = 0u32;
    for shift in [0, 7, 14] {
        let byte = from.try_get_u8().ok()?;
        number |= u32::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return number.try_into().ok();
        }
    }
    None
}

/// The number that ends like `end` in its lower `bits`, and is the nearest such to one that's
/// known.
const fn nearest(end: u32, bits: u32, known: u32) -> u32 {
    let above = u32::BITS - bits;
    let further = (end.wrapping_sub(known) << above) as i32 >> above;
    known.wrapping_add(further as u32)
}

/// The number of the picture that's meant, if one is known that came not too long before or
/// after it. Tight packets only have the end of it, so everyone who begins to watch counts on
/// from another one, and what they tell of pictures means the same only in its lower 16 bits.
pub const fn nearest_picture(frame: u32, known: u32) -> u32 {
    nearest(frame, 16, known)
}

/// What packets say of their picture, and of themselves.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Header {
    /// Whether it's a tight one.
    pub tight: bool,
    /// Which of the sharer's encodings it's of. Each counts its pictures from 0.
    pub rendition: u8,
    /// How many pictures before this one the newest it's predicted from is. 0 if it's
    /// predicted from none: decoding can start with it.
    pub depth: u8,
    /// It's sent again, so when it arrives tells nothing about the network.
    pub resent: bool,
    /// Which of the picture's packets it is: first come those with the picture, then those for
    /// recovery.
    pub index: u16,
    /// How many have the picture. 0 in those that went before the rest of it was encoded.
    pub count: u16,
    /// How many are for recovery. 0 where `count` is.
    pub recovery: u16,
    /// The picture's number, going on at 0 after the last.
    pub frame: u32,
    /// When the sharer began to send the picture, in microseconds on its clock, which wraps
    /// around every 71 minutes.
    pub sent_us: u32,
}

impl Header {
    fn put(&self, from: SessionId, packet: &mut BytesMut) {
        if self.tight {
            return self.put_tight(from, packet);
        }
        datagram::put_header(packet, Kind::Video, from);
        packet.put_u8(self.rendition);
        packet.put_u8(self.depth);
        packet.put_u8(u8::from(self.resent) * RESENT);
        packet.put_u16_le(self.index);
        packet.put_u16_le(self.count);
        packet.put_u16_le(self.recovery);
        packet.put_u32_le(self.frame);
        packet.put_u32_le(self.sent_us);
    }

    fn put_tight(&self, from: SessionId, packet: &mut BytesMut) {
        let flag = |is_so: bool, flag: u8| if is_so { flag } else { 0 };
        let recovery = self.recovery > 0;
        let is_last = !recovery && self.index.checked_add(1) == Some(self.count);
        let counted = self.count > 0 && !is_last;
        let flags = flag(self.resent, AGAIN)
            | flag(is_last, LAST)
            | flag(counted, COUNTED)
            | flag(recovery, RECOVERY)
            | flag(self.depth != 1, FAR);
        packet.put_u8(datagram::TIGHT | flags);
        packet.put_u16_le(from.0);
        packet.put_u8(self.rendition);
        packet.put_u16_le(self.frame as u16);
        packet.put_u16_le((self.sent_us >> TICK_BITS) as u16);
        if self.depth != 1 {
            packet.put_u8(self.depth);
        }
        put_number(self.index, packet);
        if counted {
            put_number(self.count, packet);
        }
        if recovery {
            put_number(self.recovery, packet);
        }
    }

    /// Takes the header off what's in a datagram (see [`datagram::open`]). `None` if it's none
    /// that a [`Packetizer`] could have made.
    pub fn take(kind: Kind, content: &mut Bytes) -> Option<Self> {
        let header = match kind {
            Kind::Video if content.len() >= HEADER - datagram::HEADER => Self {
                tight: false,
                rendition: content.get_u8(),
                depth: content.get_u8(),
                resent: content.get_u8() & RESENT != 0,
                index: content.get_u16_le(),
                count: content.get_u16_le(),
                recovery: content.get_u16_le(),
                frame: content.get_u32_le(),
                sent_us: content.get_u32_le(),
            },
            Kind::Tight if content.len() > TIGHT_HEADER => Self::take_tight(content)?,
            _ => return None,
        };
        header.fits(content.len()).then_some(header)
    }

    fn take_tight(content: &mut Bytes) -> Option<Self> {
        let flags = content.get_u8() & !datagram::TIGHT;
        if flags & !TIGHT_FLAGS != 0 {
            return None;
        }
        content.advance(datagram::HEADER - 1);
        let mut header = Self {
            tight: true,
            resent: flags & AGAIN != 0,
            rendition: content.get_u8(),
            frame: content.get_u16_le().into(),
            sent_us: u32::from(content.get_u16_le()) << TICK_BITS,
            depth: 1,
            ..Self::default()
        };
        if flags & FAR != 0 {
            header.depth = content.try_get_u8().ok()?;
        }
        header.index = take_number(content)?;
        if flags & COUNTED != 0 {
            header.count = take_number(content)?;
        } else if flags & LAST != 0 {
            header.count = header.index.checked_add(1)?;
        }
        if flags & RECOVERY != 0 {
            header.recovery = take_number(content)?;
        }
        Some(header)
    }

    /// Fills in what a tight packet doesn't say, from what's known of others of the rendition:
    /// a picture that came not long ago, and about when this one was sent.
    pub fn complete(&mut self, frame: Option<u32>, sent_us: Option<u32>) {
        if !self.tight {
            return;
        }
        if let Some(known) = frame {
            self.frame = nearest_picture(self.frame, known);
        }
        if let Some(about) = sent_us {
            self.sent_us = nearest(self.sent_us, u16::BITS + TICK_BITS, about);
        }
    }

    pub const fn is_recovery(&self) -> bool {
        self.count > 0 && self.index >= self.count
    }

    /// Whether it's full: one with the picture, but not the last of them.
    const fn is_full(&self) -> bool {
        self.count == 0 || self.index + 1 < self.count
    }

    /// Whether such a packet has `len` bytes after the header.
    fn fits(&self, len: usize) -> bool {
        let [index, count, recovery] = [self.index, self.count, self.recovery].map(usize::from);
        let is_full = match self.tight {
            false => len == MAX_PAYLOAD,
            true => (2..=LONGEST).contains(&len) && len.is_multiple_of(2),
        };
        if count == 0 {
            // It went before the rest was encoded, or doesn't say.
            return recovery == 0 && is_full && index + 1 < MAX_COUNT;
        }
        if index >= count + recovery || count + recovery > MAX_COUNT {
            return false;
        }
        match index + 1 {
            next if next < count => is_full,
            next if next == count => (1..=LONGEST).contains(&len),
            // For recovery, as long as the others are for that.
            _ if count == 1 => (2..=LONGEST).contains(&len) && len.is_multiple_of(2),
            _ => is_full,
        }
    }
}

/// How long packets are made for recovery, with `count` that have the picture: `payload` bytes
/// in all but the last of them, and `last` in that. Small pictures are the most common, and
/// theirs needn't be larger than they are.
const fn shard(count: usize, payload: usize, last: usize) -> usize {
    match count {
        1 => last.next_multiple_of(2),
        _ => payload,
    }
}

const _: () = assert!(MAX_PAYLOAD.is_multiple_of(2));

/// The picture is too large.
#[derive(Debug, thiserror::Error)]
#[error("a picture of {0} bytes is too large to send")]
pub struct TooLarge(usize);

/// Cuts pictures into packets.
///
/// A picture goes as it's encoded: begun with [`Packetizer::start`], what's there of it sent
/// with [`Packetizer::more`] (again as more comes), and the rest with [`Packetizer::finish`]
/// once it's all there.
pub struct Packetizer {
    from: SessionId,
    encoder: Option<ReedSolomonEncoder>,
    header: Header,
    /// How much of the picture a full packet has.
    payload: usize,
    /// How many packets of the picture went.
    sent: usize,
}

impl Packetizer {
    pub fn new(from: SessionId) -> Self {
        Self {
            from,
            encoder: None,
            header: Header::default(),
            payload: MAX_PAYLOAD,
            sent: 0,
        }
    }

    /// Begins with a picture, in packets of this form. (What `header` says of the single packet
    /// doesn't matter.)
    pub fn start(&mut self, header: Header, form: Form) {
        self.header = Header {
            tight: form != Form::Plain,
            resent: false,
            index: 0,
            count: 0,
            recovery: 0,
            ..header
        };
        self.payload = form.payload(header.depth);
        self.sent = 0;
    }

    /// How long the longest packets of the picture are, about.
    pub const fn longest(&self) -> usize {
        let header = if self.header.tight {
            TIGHT_HEADER + 3
        } else {
            HEADER
        };
        self.payload + header
    }

    /// Passes the packets that the start of the picture fills, and that didn't go yet, to
    /// `send`.
    pub fn more(&mut self, picture: &[u8], send: &mut impl FnMut(Bytes)) {
        let full = (picture.len() / self.payload).min(self.most() - 1);
        self.pass(picture, full, send);
    }

    /// The most packets that a picture may have, with those for recovery.
    const fn most(&self) -> usize {
        if self.header.tight { FEW } else { MAX_COUNT }
    }

    /// Passes the rest to `send`, now that all of the picture is there: then the packets for
    /// recovery, as many as `recovery` says for a picture of so many packets.
    pub fn finish(
        &mut self,
        picture: &[u8],
        recovery: impl FnOnce(usize) -> usize,
        send: &mut impl FnMut(Bytes),
    ) -> Result<(), TooLarge> {
        let mut count = picture.len() / self.payload + 1;
        if count >= FEW && self.sent == 0 {
            (self.header.tight, self.payload) = (false, MAX_PAYLOAD);
            count = picture.len() / self.payload + 1;
        }
        if count > self.most() {
            return Err(TooLarge(picture.len()));
        }
        let recovery = fit(count, recovery(count), self.most());
        if recovery > 0 && self.sent == 0 && self.header.tight {
            // All as long as each other, or those for recovery would be longer than they have
            // to be.
            let even = (picture.len() + 1).div_ceil(count).next_multiple_of(2);
            if (count - 1) * even <= picture.len() {
                self.payload = even.min(self.payload);
            }
        }
        (self.header.count, self.header.recovery) = (count as u16, recovery as u16);
        self.pass(picture, count - 1, send);

        // Those before are full. This one has the rest, and the end.
        let whole = (count - 1) * self.payload;
        let mut last = [0; LONGEST];
        let len = picture.len() - whole + 1;
        last[..len - 1].copy_from_slice(&picture[whole..]);
        last[len - 1] = END;
        self.sent = count;
        let mut packet = BytesMut::with_capacity(HEADER + len);
        self.put(count - 1, &last[..len], &mut packet);
        send(packet.freeze());
        if recovery > 0 {
            let len = shard(count, self.payload, len);
            let shards = picture[..whole].chunks_exact(self.payload);
            self.recover(shards.chain([&last[..len]]), (count, recovery, len), send)
                .expect("there can be so many, and the sizes are right");
        }
        Ok(())
    }

    /// Passes the full packets of the picture up to `end` that didn't go yet.
    fn pass(&mut self, picture: &[u8], end: usize, send: &mut impl FnMut(Bytes)) {
        if self.sent >= end {
            return;
        }
        // All in one piece of memory.
        let mut packets = BytesMut::with_capacity((end - self.sent) * (HEADER + self.payload));
        for index in mem::replace(&mut self.sent, end)..end {
            let payload = &picture[index * self.payload..][..self.payload];
            self.put(index, payload, &mut packets);
            send(packets.split().freeze());
        }
    }

    fn put(&self, index: usize, payload: &[u8], packet: &mut BytesMut) {
        let mut header = Header {
            index: index as u16,
            ..self.header
        };
        if header.tight && index + TELLING < header.count.into() {
            (header.count, header.recovery) = (0, 0);
        }
        header.put(self.from, packet);
        packet.put_slice(payload);
    }

    fn recover<'a>(
        &mut self,
        shards: impl Iterator<Item = &'a [u8]>,
        (count, recovery, len): (usize, usize, usize),
        send: &mut impl FnMut(Bytes),
    ) -> Result<(), reed_solomon_simd::Error> {
        let mut encoder = match self.encoder.take() {
            Some(mut encoder) => {
                encoder.reset(count, recovery, len)?;
                encoder
            }
            None => ReedSolomonEncoder::new(count, recovery, len)?,
        };
        for shard in shards {
            encoder.add_original_shard(shard)?;
        }
        let mut packets = BytesMut::with_capacity(recovery * (HEADER + len));
        for (i, shard) in encoder.encode()?.recovery_iter().enumerate() {
            self.put(count + i, shard, &mut packets);
            send(packets.split().freeze());
        }
        self.encoder = Some(encoder);
        Ok(())
    }
}

/// `recovery`, or less if there can't be so many: no more than `most` packets in all.
fn fit(count: usize, recovery: usize, most: usize) -> usize {
    let mut recovery = recovery.min(most - count);
    while recovery > 0 && !ReedSolomonEncoder::supports(count, recovery) {
        recovery -= 1;
    }
    recovery
}

/// What's known of the packets that get lost on the way to a viewer.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LossEstimate {
    /// What the last few seconds' reports say, and those of the last second.
    lately: Losses<200>,
    now: Losses<20>,
    /// Packets sent since the last report that told of losses: the next one is about them, more
    /// or less.
    unjudged: u64,
}

/// What reports say, each weighing half as much once there were `HALF` more.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Losses<const HALF: u32> {
    reports: f64,
    sent: f64,
    lost: f64,
    /// Of what got lost between two reports, squared.
    squares: f64,
}

impl<const HALF: u32> Losses<HALF> {
    fn add(&mut self, sent: f64, lost: f64) {
        let keep = (-1.0 / f64::from(HALF)).exp2();
        self.reports = self.reports * keep + 1.0;
        self.sent = self.sent * keep + sent;
        self.lost = self.lost * keep + lost;
        self.squares = self.squares * keep + lost * lost;
    }
}

impl LossEstimate {
    /// So many more were sent.
    pub fn sent(&mut self, packets: usize) {
        self.unjudged = self.unjudged.saturating_add(packets as u64);
    }

    /// Takes what a viewer reports.
    pub fn report(&mut self, loss: f32) {
        // (A viewer may say anything.)
        let loss = if loss.is_nan() {
            0.0
        } else {
            f64::from(loss.clamp(0.0, 1.0))
        };
        let sent = mem::take(&mut self.unjudged).max(1) as f64;
        // (There's no less than one, if any.)
        let lost = if loss > 0.0 {
            (loss * sent).max(1.0)
        } else {
            0.0
        };
        self.lately.add(sent, lost);
        self.now.add(sent, lost);
    }

    /// The chance of a packet to get lost, as far as is known.
    pub fn share(&self) -> f64 {
        // As if half a packet of the first 500 got lost: until a network has shown what it does,
        // it's neither the best nor a bad one.
        let lately = (self.lately.lost + 0.5) / (self.lately.sent + 500.0);
        // What gets lost once is no reason to think that it goes on like that.
        let now = (self.now.lost - self.in_a_row()) / self.now.sent.max(1.0);
        lately.max(now).min(0.5)
    }

    /// How many packets get lost in a row, on average. (Then what's lost between two reports
    /// differs more than it would by chance.)
    fn in_a_row(&self) -> f64 {
        const MOST: f64 = 10.0;
        /// As if there had been one time that so many did.
        const AT_FIRST: f64 = 1.5;
        let Losses {
            reports,
            lost,
            squares,
            ..
        } = self.lately;
        let squares = squares + AT_FIRST * (2.0 * AT_FIRST - 1.0);
        let spread = squares / (lost + AT_FIRST) - lost / reports.max(1.0);
        f64::midpoint(spread, 1.0).clamp(1.0, MOST)
    }

    /// How many packets for recovery a picture of `count` packets gets: as many as are worth it.
    /// Each takes bytes that pictures could have, and makes it less likely that the picture has to
    /// wait until something is sent again.
    pub fn recovery(&self, count: usize) -> usize {
        /// Having to wait is as bad as so many pictures that take twice as much.
        const WAITING: f64 = 15.0;
        /// Small pictures take little however many go with them.
        const SMALL: f64 = 10.0;
        if count == 0 {
            return 0;
        }
        let each = 1.0 / (count as f64).max(SMALL);
        let (loss, in_a_row) = (self.share(), self.in_a_row());
        // (Those for recovery get lost too. Usually, there are twice as many as will be lost.)
        let packets = count as f64 * (1.0 + 2.0 * loss);
        let mut best = (0, f64::INFINITY);
        let most = (count / 2).max(1);
        for (recovery, waits) in more_lost(packets, loss, in_a_row)
            .enumerate()
            .take(most + 1)
        {
            let takes = recovery as f64 * each;
            if takes >= best.1 {
                break; // it only gets worse
            }
            let cost = takes + WAITING * waits;
            if cost < best.1 {
                best = (recovery, cost);
            }
        }
        best.0
    }
}

/// The chances that more than 0, 1, 2... of `packets` get lost, if each does with a chance of
/// `loss`, and so many `in_a_row` on average.
///
/// So it begins as often as chance has it, and goes on as long: a Pólya-Aeppli distribution.
fn more_lost(packets: f64, loss: f64, in_a_row: f64) -> impl Iterator<Item = f64> {
    /// What chances are multiplied by while they're too small to be numbers.
    const LARGE: f64 = 1e100;
    // (It may have begun before the first of them.)
    let begins = (packets + in_a_row - 1.0) * loss / in_a_row;
    let goes_on = 1.0 - 1.0 / in_a_row;
    // The chances that as many do as the last time, one less, and as many or less.
    let (mut exactly, mut before, mut up_to) = (1.0, 0.0, 1.0);
    let mut scale = -begins;
    let mut lost = 0.0;
    iter::from_fn(move || {
        let more = 1.0 - up_to * f64::exp(scale);
        let next = (begins * (1.0 - goes_on) + 2.0 * goes_on * lost) * exactly
            - goes_on * goes_on * f64::max(lost - 1.0, 0.0) * before;
        lost += 1.0;
        (before, exactly) = (exactly, (next / lost).max(0.0));
        up_to += exactly;
        if exactly > LARGE {
            for chance in [&mut before, &mut exactly, &mut up_to] {
                *chance /= LARGE;
            }
            scale += LARGE.ln();
        }
        Some(more.max(0.0))
    })
}

/// Pictures that can't be put together: the first and the last. Those between are as good as
/// lost, since they're predicted from the first.
pub type Lost = (u32, u32);

/// What a viewer tells the sharer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Report {
    /// Who's the sharer.
    pub to: SessionId,
    /// Which of its encodings this is about.
    pub rendition: u8,
    /// The viewer has nothing to start from.
    pub keyframe: bool,
    /// What the viewer can't show, and what's predicted from it.
    pub lost: Option<Lost>,
    /// The newest picture the viewer has.
    pub newest: Option<u32>,
    /// The share of packets that got lost since the last report that told.
    pub loss: Option<f32>,
    pub congestion: Option<Congestion>,
}

/// With a queue this long, in microseconds, packets get lost because there's no room for them...
const FULL: u32 = 60_000;

/// ...and no more than this share for other reasons.
const MOST_WHILE_FULL: f32 = 0.005;

impl Report {
    /// The share of packets that get lost whatever is sent, which recovery is for. It would only
    /// make it worse where there's no room.
    pub fn chance_of_loss(&self) -> Option<f32> {
        let is_full = (self.congestion).is_some_and(|congestion| congestion.queue_us > FULL);
        self.loss.map(|loss| {
            if is_full {
                loss.min(MOST_WHILE_FULL)
            } else {
                loss
            }
        })
    }
}

/// The most bytes that may be sent again at once, and the share (1 in so many) of what's sent
/// that they may be.
const MOST_AGAIN: usize = 128 * 1024;
const AGAIN_SHARE: usize = 4;

/// How much may be sent again: some of what's sent, or a network that's full would only get
/// more so.
pub struct Credit(usize);

impl Default for Credit {
    fn default() -> Self {
        Self(MOST_AGAIN)
    }
}

impl Credit {
    /// So many bytes were sent, for the first time.
    pub fn sent(&mut self, bytes: usize) {
        self.0 = (self.0 + bytes / AGAIN_SHARE).min(MOST_AGAIN);
    }

    /// Whether so many may be sent again.
    pub fn take(&mut self, bytes: usize) -> bool {
        let left = self.0.checked_sub(bytes);
        self.0 = left.unwrap_or(self.0);
        left.is_some()
    }
}

/// What the sharer tells viewers, for them to know how late its pictures are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Clock {
    /// How long pictures take from being on its screen to being sent, in microseconds.
    pub took_us: u32,
    /// How long packets take from it to the server.
    pub trip_us: u32,
}

/// Packets to send again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Missing {
    /// Whose.
    pub of: SessionId,
    pub rendition: u8,
    pub frame: u32,
    pub gaps: Vec<Gap>,
}

/// The first and the last of some packets. The last may be more than there are.
pub type Gap = (u16, u16);

/// All of a picture's packets.
pub const ALL: Gap = (0, u16::MAX);

/// A [`Missing`] has no more gaps than this.
pub const MAX_GAPS: usize = 64;

/// Adds a gap, as part of the last one if it goes on there.
pub fn add_gap(gaps: &mut Vec<Gap>, first: u16, last: u16) {
    let full = gaps.len() == MAX_GAPS;
    match gaps.last_mut() {
        Some((_, end)) if end.checked_add(1) == Some(first) => *end = last,
        _ if full => {}
        _ => gaps.push((first, last)),
    }
}

/// How many pictures [`Recent`] keeps at most.
const MAX_KEPT: usize = 512;

/// The last packets that were sent, to send them again.
#[derive(Default)]
pub struct Recent {
    frames: VecDeque<Kept>,
    bytes: usize,
}

/// What there is of a picture.
struct Kept {
    rendition: u8,
    frame: u32,
    keyframe: bool,
    /// How many packets have the picture, once that's known.
    count: Option<u16>,
    /// Those that were sent, by index.
    packets: Vec<Option<Bytes>>,
    bytes: usize,
}

impl Recent {
    /// Keeps a packet, and the last others up to `most` bytes. `false` if it's there already.
    pub fn keep(&mut self, header: &Header, packet: Bytes, most: usize) -> bool {
        let same = |k: &Kept| (k.rendition, k.frame) == (header.rendition, header.frame);
        // Pictures are sent one after another, so it's one of the last.
        let at = match self.frames.iter().rposition(same) {
            Some(at) => at,
            None => {
                self.frames.push_back(Kept {
                    rendition: header.rendition,
                    frame: header.frame,
                    keyframe: header.depth == 0,
                    count: None,
                    packets: Vec::new(),
                    bytes: 0,
                });
                self.frames.len() - 1
            }
        };
        let kept = &mut self.frames[at];
        if header.count > 0 {
            kept.count = Some(header.count);
        }
        let index = usize::from(header.index);
        if kept.packets.len() <= index {
            kept.packets.resize(index + 1, None);
        }
        let place = &mut kept.packets[index];
        if place.is_some() {
            return false;
        }
        kept.bytes += packet.len();
        self.bytes += packet.len();
        *place = Some(packet);
        while self.bytes > most || self.frames.len() > MAX_KEPT {
            let Some(oldest) = self.frames.pop_front() else {
                break;
            };
            self.bytes -= oldest.bytes;
        }
        true
    }

    /// All of a rendition from its last keyframe on, if that's no more than `most` bytes.
    pub fn since_keyframe(&self, rendition: u8, most: usize) -> Option<Vec<Bytes>> {
        let of_it = |k: &&Kept| k.rendition == rendition;
        let last = |k: &Kept| k.rendition == rendition && k.keyframe;
        let start = self.frames.iter().rposition(last)?;
        let since = || self.frames.range(start..).filter(of_it);
        let bytes: usize = since().map(|kept| kept.bytes).sum();
        let packets = since().flat_map(|kept| kept.packets.iter().flatten().cloned());
        (bytes <= most).then(|| packets.collect())
    }

    /// The packets that are missing, marked as [`Header::resent`], and what isn't there.
    pub fn find(&self, missing: &Missing) -> (Vec<Bytes>, Option<Missing>) {
        // (Whoever misses it may count from another number: see [`nearest_picture`].)
        let what = (missing.rendition, missing.frame as u16);
        let same = |k: &&Kept| (k.rendition, k.frame as u16) == what;
        let Some(kept) = self.frames.iter().rev().find(same) else {
            return (Vec::new(), Some(missing.clone()));
        };
        let (mut found, mut gaps) = (Vec::new(), Vec::new());
        for &(first, last) in missing.gaps.iter().take(MAX_GAPS) {
            // (Those for recovery are of no use now.)
            let last = kept.count.map_or(last, |count| last.min(count - 1));
            let there = kept.packets.len().min(usize::from(last) + 1);
            let packets = kept.packets.iter().enumerate().take(there);
            for (index, packet) in packets.skip(first.into()) {
                match packet {
                    Some(packet) => found.push(again(packet)),
                    None => add_gap(&mut gaps, index as u16, index as u16),
                }
            }
            let first = usize::from(first).max(kept.packets.len());
            if first <= usize::from(last) {
                add_gap(&mut gaps, first as u16, last);
            }
        }
        let rest = (!gaps.is_empty()).then(|| Missing {
            gaps,
            ..missing.clone()
        });
        (found, rest)
    }
}

/// The same packet, marked as [`Header::resent`].
fn again(packet: &Bytes) -> Bytes {
    let mut packet = BytesMut::from(&packet[..]);
    match packet[0] & datagram::TIGHT {
        0 => packet[FLAGS_AT] |= RESENT,
        _ => packet[0] |= AGAIN,
    }
    packet.freeze()
}

/// Whether picture `a` comes after `b`.
pub const fn is_newer(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}

/// Packets may overtake each other by this much, in microseconds, before one counts as missing.
const OVERTAKEN: u64 = 1_500;

/// When nothing comes for this long, the rest of a picture counts as missing...
const STALLED: u64 = 9_000;

/// ...or for this many times as long as packets take to follow each other: slow connections
/// need a while for each...
const STALLED_PACKETS: u64 = 4;

/// ...or for as long as it did when the rest came after all, which is forgotten by this share
/// with each picture...
const FORGOTTEN: u64 = 512;

/// ...but no longer than this.
const MOST_STALLED: u64 = 80_000;

/// A picture that isn't whole is asked for so many times.
const MOST_ASKED: u32 = 5;

/// When something is missing of so many at once, there's no room for them on the way, and even
/// less to send it again: it's better to go on with a new one that does without them.
const MOST_MENDED: usize = 4;

/// What can't be gone on from within this time is given up for starting anew.
const HOPELESS: u64 = 1_500_000;

/// A keyframe that's been coming for this long doesn't anymore.
const KEYFRAME_STALLED: u64 = 500_000;

/// The most pictures that wait for one before them.
const MOST_WAITING: u32 = 256;

/// A picture, put together.
#[derive(Debug, PartialEq, Eq)]
pub struct Frame {
    pub id: u32,
    pub keyframe: bool,
    /// HEVC, as an Annex B byte stream.
    pub data: Vec<u8>,
    /// When the first of its packets came, on the caller's clock in microseconds.
    pub came: u64,
    /// Whether some of it was restored, or sent again.
    pub mended: bool,
}

/// Puts pictures together from their packets, and gives them in the order they're to be decoded
/// in. Each shows without flaws: one that's predicted from something that's missing waits for
/// it, or for a later one that isn't.
#[derive(Default)]
pub struct Assembler {
    /// All pictures since the last one given, up to the newest that anything came of.
    making: VecDeque<Making>,
    /// The last picture given.
    last: Option<u32>,
    /// Which were given of those up to the last, that one first.
    given: u64,
    /// What's missing up to this one isn't waited for anymore.
    given_up: Option<u32>,
    decoder: Option<ReedSolomonDecoder>,
    /// To use again.
    spare: Vec<Making>,
    /// When the last packet came, of whatever picture, and how long one takes to follow
    /// another of the same picture, in 1/8 microseconds.
    latest: u64,
    spacing: u64,
    /// How long nothing came for, lately, when more did come.
    hiccup: u64,
    /// Of pictures that are done with, how many packets were sent, and how many arrived.
    sent: u64,
    arrived: u64,
}

/// A picture in the making.
#[derive(Default)]
struct Making {
    id: u32,
    /// What its packets say, once one came. `count` and `recovery` once one knew.
    header: Option<Header>,
    /// It's all there.
    whole: bool,
    mended: bool,
    /// What its packets have of it, and those for recovery, as far as they're there.
    there: Vec<Option<Bytes>>,
    recovery: Vec<Option<Bytes>>,
    /// How many are.
    data_count: usize,
    recovery_count: usize,
    /// How many came without being sent again, except those for recovery.
    unasked: usize,
    /// How much full ones have, and those for recovery, once one came.
    payload: Option<usize>,
    shard_len: Option<usize>,
    /// The picture, once it's all there.
    data: Vec<u8>,
    /// When the first came (or one of a later picture), and the last.
    came: u64,
    latest: u64,
    /// Since when something looks missing; when it was asked for, and how often.
    doubtful: Option<u64>,
    asked: Option<u64>,
    asks: u32,
}

impl Making {
    /// Begins with another picture, in the same memory.
    fn start(&mut self, id: u32, now: u64) {
        let old = mem::take(self);
        let emptied = |mut packets: Vec<_>| {
            packets.clear();
            packets
        };
        *self = Self {
            id,
            there: emptied(old.there),
            recovery: emptied(old.recovery),
            came: now,
            latest: now,
            ..Default::default()
        };
    }

    /// How many packets have the picture, once that's known.
    fn count(&self) -> Option<usize> {
        let count = self.header?.count;
        (count > 0).then_some(count.into())
    }

    fn is_keyframe(&self) -> bool {
        self.header.is_some_and(|header| header.depth == 0)
    }

    /// Takes one of its packets. `None` if it doesn't go with the others, or is there already.
    fn take(&mut self, header: &Header, content: Bytes, now: u64) -> Option<()> {
        let index = usize::from(header.index);
        let told = (header.count > 0).then_some((header.count, header.recovery));
        let before = self.header;
        let known = before
            .filter(|h| h.count > 0)
            .map(|h| (h.count, h.recovery));
        let goes_with_them = before.is_none_or(|before| before.depth == header.depth)
            && match (told, known) {
                (Some(told), Some(known)) => told == known,
                // Those that came didn't know: they aren't the last.
                (Some((count, _)), None) => self.there.len() < count.into(),
                (None, Some((count, _))) => index + 1 < count.into(),
                (None, None) => true,
            };
        let (count, recovery) = told.or(known).unwrap_or_default();
        let for_recovery = match count {
            0 => None,
            count => index.checked_sub(count.into()),
        };
        let (there, at) = match for_recovery {
            Some(i) => (&self.recovery, i),
            None => (&self.there, index),
        };
        let again = there.get(at).is_some_and(Option::is_some);
        // Those for recovery are as long as full ones, if there are any of those.
        let (payload, shard_len) = match for_recovery {
            Some(_) if count > 1 => (Some(content.len()), Some(content.len())),
            Some(_) => (None, Some(content.len())),
            None if header.is_full() => (Some(content.len()), None),
            None => (None, None),
        };
        let as_before = |now: Option<usize>, before: Option<usize>| {
            now.zip(before).is_none_or(|(now, before)| now == before)
        };
        let same_size = as_before(payload, self.payload) && as_before(shard_len, self.shard_len);
        if !goes_with_them || again || !same_size {
            return None;
        }
        if before.is_none() {
            self.came = now;
        }
        self.latest = now;
        self.header = Some(Header {
            count,
            recovery,
            ..*header
        });
        self.payload = self.payload.or(payload);
        self.shard_len = self.shard_len.or(shard_len);
        if known.is_none() && count > 0 {
            self.there.resize(count.into(), None);
        }
        let there = match for_recovery {
            Some(_) => {
                self.recovery_count += 1;
                &mut self.recovery
            }
            None => {
                self.data_count += 1;
                self.unasked += usize::from(!header.resent);
                self.mended |= header.resent;
                &mut self.there
            }
        };
        if there.len() <= at {
            there.resize(at + 1, None);
        }
        there[at] = Some(content);
        Some(())
    }

    /// Finishes it, if enough is there.
    fn finish(&mut self, decoder: &mut Option<ReedSolomonDecoder>) -> Option<()> {
        let count = self.count()?;
        if self.data_count + self.recovery_count < count {
            return None;
        }
        if self.data_count < count {
            self.restore(count, decoder)?;
            self.mended = true;
        }
        let len = self.there.iter().flatten().map(Bytes::len).sum();
        let mut data = Vec::with_capacity(len);
        for packet in self.there.iter().flatten() {
            data.extend_from_slice(packet);
        }
        if data.pop()? != END {
            return None;
        }
        (self.data, self.whole) = (data, true);
        Some(())
    }

    /// Restores what's missing from what's there for recovery.
    fn restore(&mut self, count: usize, decoder: &mut Option<ReedSolomonDecoder>) -> Option<()> {
        let (recovery, len) = (self.header?.recovery.into(), self.shard_len?);
        let decoder = match decoder {
            Some(decoder) => {
                decoder.reset(count, recovery, len).ok()?;
                decoder
            }
            none => none.insert(ReedSolomonDecoder::new(count, recovery, len).ok()?),
        };
        let mut filled = [0; LONGEST];
        for (i, packet) in self.there.iter().enumerate() {
            let Some(packet) = packet else { continue };
            // The last may be shorter. It's filled up, as it was for them.
            let shard = match packet.len() == len {
                true => &packet[..],
                false => {
                    let filled = filled.get_mut(..len)?;
                    filled.get_mut(..packet.len())?.copy_from_slice(packet);
                    &*filled
                }
            };
            decoder.add_original_shard(i, shard).ok()?;
        }
        for (i, packet) in self.recovery.iter().enumerate() {
            if let Some(packet) = packet {
                decoder.add_recovery_shard(i, packet).ok()?;
            }
        }
        for (i, shard) in decoder.decode().ok()?.restored_original_iter() {
            let len = match i + 1 == count {
                // Without what it was filled up with.
                true => shard.iter().rposition(|&byte| byte != 0)? + 1,
                false => shard.len(),
            };
            self.there[i] = Some(Bytes::copy_from_slice(&shard[..len]));
        }
        Some(())
    }

    /// Whether more are missing before the last one that came than recovery can make up for.
    fn lacks(&self) -> bool {
        let last = |there: &[Option<Bytes>]| there.iter().rposition(Option::is_some);
        let seen = match (self.count(), last(&self.recovery)) {
            (Some(count), Some(i)) => count + i + 1,
            _ => last(&self.there).map_or(0, |i| i + 1),
        };
        let recovery = self.header.map_or(0, |header| header.recovery);
        seen - (self.data_count + self.recovery_count) > recovery.into()
    }

    /// Since when something looks missing, or will. `next` is when the next picture began to
    /// come, if it did, and `stalled` when nothing came for too long.
    fn lacks_since(&self, next: Option<u64>, stalled: u64) -> u64 {
        match next {
            Some(next) => next,
            None if self.lacks() => self.latest,
            None => stalled,
        }
    }

    /// The packets it takes to finish it.
    fn gaps(&self) -> Vec<Gap> {
        // With those for recovery that are there, not all are needed.
        let needed = match self.count() {
            Some(count) => count.saturating_sub(self.data_count + self.recovery_count),
            None => usize::MAX,
        };
        let mut gaps = Vec::new();
        let missing = self
            .there
            .iter()
            .enumerate()
            .filter(|(_, there)| there.is_none());
        for (i, _) in missing.take(needed) {
            add_gap(&mut gaps, i as u16, i as u16);
        }
        if self.count().is_none() {
            add_gap(&mut gaps, self.there.len() as u16, u16::MAX);
        }
        gaps
    }
}

impl Assembler {
    /// Takes a packet, at `now` in microseconds.
    pub fn add(&mut self, header: &Header, payload: Bytes, now: u64) {
        // Also what's of no use takes its time on the way, and what's behind it waits.
        let since = now.saturating_sub(mem::replace(&mut self.latest, now));
        let id = header.frame;
        let first = match (self.making.front(), self.last) {
            (Some(front), _) => front.id,
            (None, Some(last)) => last.wrapping_add(1),
            (None, None) => id,
        };
        if is_newer(first, id) {
            return; // it's done with, or nothing can start with it anymore
        }
        let at = id.wrapping_sub(first);
        if at >= MOST_WAITING {
            self.start_over();
            return self.add(header, payload, now);
        }
        while self.making.len() <= at as usize {
            let mut making = self.spare.pop().unwrap_or_default();
            making.start(first.wrapping_add(self.making.len() as u32), now);
            self.making.push_back(making);
        }
        let making = &mut self.making[at as usize];
        let (began, asked) = (making.header.is_some(), making.asked.is_some());
        if making.whole || making.take(header, payload, now).is_none() {
            return;
        }
        if began && !header.resent {
            self.spacing = self.spacing - self.spacing / 8 + since.min(MOST_STALLED);
        }
        if asked && !header.resent {
            self.hiccup = self.hiccup.max(since * 5 / 4).min(MOST_STALLED);
        }
        let _ = making.finish(&mut self.decoder);
        if self.last.is_none() && making.is_keyframe() {
            // It starts here, so what's before is of no use.
            self.let_go(at as usize);
        }
    }

    /// The next picture to decode, if it's there.
    pub fn take(&mut self) -> Option<Frame> {
        let can_go = |making: &Making| making.whole && self.follows(making);
        let at = self.making.iter().position(can_go)?;
        self.let_go(at);
        let mut making = self.making.pop_front()?;
        self.count(&making);
        let passed = self.last.map_or(0, |last| making.id.wrapping_sub(last));
        self.given = self.given.checked_shl(passed).unwrap_or(0) | 1;
        self.last = Some(making.id);
        self.hiccup -= self.hiccup.div_ceil(FORGOTTEN);
        let frame = Frame {
            id: making.id,
            keyframe: making.is_keyframe(),
            data: mem::take(&mut making.data),
            came: making.came,
            mended: making.mended,
        };
        self.spare.push(making);
        Some(frame)
    }

    /// Whether what it's predicted from was given.
    fn follows(&self, making: &Making) -> bool {
        making.is_keyframe() || self.base(making).is_some_and(|base| self.was_given(base))
    }

    /// What it's predicted from.
    fn base(&self, making: &Making) -> Option<u32> {
        Some(making.id.wrapping_sub(making.header?.depth.into()))
    }

    fn was_given(&self, id: u32) -> bool {
        let Some(last) = self.last else { return false };
        let back = last.wrapping_sub(id);
        back < u64::BITS && self.given >> back & 1 == 1
    }

    /// The last picture given won't be decoded after all.
    pub fn take_back(&mut self) {
        self.given &= !1;
    }

    /// Goes on with the next keyframe.
    pub fn start_over(&mut self) {
        self.let_go(self.making.len());
        (self.last, self.given, self.given_up) = (None, 0, None);
    }

    /// Lets go of the first pictures in the making.
    fn let_go(&mut self, pictures: usize) {
        for _ in 0..pictures {
            if let Some(making) = self.making.pop_front() {
                self.count(&making);
                self.spare.push(making);
            }
        }
    }

    /// Counts the packets of a picture that's done with.
    fn count(&mut self, making: &Making) {
        self.sent += making.count().unwrap_or(making.there.len()) as u64;
        self.arrived += making.unasked as u64;
    }

    /// The share of packets that got lost since the last call, if any were sent.
    pub fn take_loss(&mut self) -> Option<f32> {
        let (sent, arrived) = (mem::take(&mut self.sent), mem::take(&mut self.arrived));
        (sent > 0).then(|| (1.0 - arrived as f64 / sent as f64).max(0.0) as f32)
    }

    /// The last picture given.
    pub const fn newest(&self) -> Option<u32> {
        self.last
    }

    /// Whether there's anything to wait for.
    pub fn is_waiting(&self) -> bool {
        !self.making.is_empty()
    }

    /// What to ask the server for, which takes `rtt` to answer: pictures, and which of their
    /// packets are missing. Both times are in microseconds.
    pub fn missing(&mut self, now: u64, rtt: u64) -> Vec<(u32, Vec<Gap>)> {
        let mut missing = Vec::new();
        let takes = (self.spacing / 8 * STALLED_PACKETS).max(self.hiccup);
        let stalled = self.latest + takes.clamp(STALLED, MOST_STALLED);
        let useful = self.useful();
        let mut lacking = 0;
        for (at, _) in useful.iter().enumerate().filter(|(_, useful)| **useful) {
            let next = self.making.get(at + 1).map(|next| next.came);
            let making = &mut self.making[at];
            if making.whole {
                continue;
            }
            if now >= making.lacks_since(next, stalled) + OVERTAKEN {
                making.doubtful.get_or_insert(now);
                lacking += 1;
            } else {
                making.doubtful = None; // more came after all
            }
        }
        if lacking >= MOST_MENDED && self.last.is_some() {
            self.given_up = self.making.back().map(|newest| newest.id);
            return missing;
        }
        for (making, useful) in self.making.iter_mut().zip(useful) {
            if making.whole || making.doubtful.is_none() || !useful {
                continue;
            }
            let again = making.asked.map(|asked| asked + rtt * 5 / 4 + 4_000);
            if again.is_some_and(|again| now < again) || making.asks == MOST_ASKED {
                continue;
            }
            making.asked = Some(now);
            making.asks += 1;
            missing.push((making.id, making.gaps()));
        }
        missing
    }

    fn is_given_up(&self, id: u32) -> bool {
        self.given_up.is_some_and(|last| !is_newer(id, last))
    }

    /// Which of the pictures in the making can be shown once they're whole: what they're
    /// predicted from was given, or can be shown as well.
    fn useful(&self) -> Vec<bool> {
        let mut useful: Vec<bool> = Vec::with_capacity(self.making.len());
        for making in &self.making {
            let in_the_making = |base: u32| {
                let front = self.making.front().map_or(0, |front| front.id);
                useful.get(base.wrapping_sub(front) as usize) == Some(&true)
            };
            let has_base = match self.base(making) {
                _ if making.is_keyframe() => true,
                // Without a start, only a keyframe is of use.
                _ if self.last.is_none() => false,
                Some(base) => self.was_given(base) || in_the_making(base),
                // Nothing came of it. Most are predicted from the one before.
                None => useful.last().is_none_or(|useful| *useful),
            };
            useful.push(has_base && (making.whole || !self.is_given_up(making.id)));
        }
        useful
    }

    /// The pictures that the sharer shouldn't predict from anymore: what they're missing didn't
    /// come in time, after it was asked for, or is too much.
    pub fn lost(&self, now: u64, rtt: u64) -> Option<Lost> {
        self.last?;
        let (first, newest) = (self.making.front()?, self.making.back()?);
        let is_late = |making: &Making| {
            let doubtful = making.doubtful;
            self.is_given_up(making.id)
                || doubtful.is_some_and(|since| now > since + rtt * 5 / 2 + 10_000)
        };
        // One that does without them is on its way.
        let mut later = self.making.iter().skip(1);
        if later.any(|making| self.follows(making) && !is_late(making)) {
            return None;
        }
        if first.whole {
            // What it's predicted from was never given.
            return Some((self.base(first)?, newest.id));
        }
        is_late(first).then_some((first.id, newest.id))
    }

    /// Whether there's nothing to start from, nor on its way.
    pub fn needs_keyframe(&mut self, now: u64) -> bool {
        let first = self.making.front();
        if self.last.is_some() && first.is_some_and(|first| now > first.came + HOPELESS) {
            self.start_over();
        }
        let comes = |m: &Making| m.is_keyframe() && now < m.latest + KEYFRAME_STALLED;
        self.last.is_none() && !self.making.iter().any(comes)
    }
}

#[cfg(test)]
mod tests;
