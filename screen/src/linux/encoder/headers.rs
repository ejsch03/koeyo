//! What an HEVC stream says about its pictures (ITU-T H.265). VA-API's encoders only make the
//! pictures themselves; what goes before them is up to whoever uses them.

use crate::hevc::nal;

/// Writes bits, the highest of each byte first.
#[derive(Default)]
struct Bits {
    bytes: Vec<u8>,
    /// How many of the last byte's are used, if not all.
    used: u32,
}

impl Bits {
    fn u(&mut self, bits: u32, value: u32) {
        for bit in (0..bits).rev() {
            if self.used == 0 {
                self.bytes.push(0);
            }
            if let Some(last) = self.bytes.last_mut() {
                *last |= ((value >> bit & 1) as u8) << (7 - self.used);
            }
            self.used = (self.used + 1) % 8;
        }
    }

    fn flag(&mut self, flag: bool) {
        self.u(1, flag.into());
    }

    fn flags(&mut self, flags: &[bool]) {
        for flag in flags {
            self.flag(*flag);
        }
    }

    /// A number of any size (Exp-Golomb).
    fn ue(&mut self, value: u32) {
        let bits = (value + 1).ilog2();
        self.u(bits, 0);
        self.u(bits + 1, value + 1);
    }

    /// The same, with a sign.
    fn se(&mut self, value: i32) {
        self.ue(match value {
            1.. => value as u32 * 2 - 1,
            _ => value.unsigned_abs() * 2,
        });
    }

    /// A NAL unit of this type, with what marks its start.
    fn unit(mut self, kind: u8) -> Vec<u8> {
        self.flag(true); // the end, up to a whole byte
        let mut unit = vec![0, 0, 0, 1, kind << 1, 1];
        let mut zeros = 0;
        for byte in self.bytes {
            // Nothing in it may look like the start of another.
            if zeros == 2 && byte <= 3 {
                unit.push(3);
                zeros = 0;
            }
            zeros = if byte == 0 { zeros + 1 } else { 0 };
            unit.push(byte);
        }
        unit
    }
}

/// What all pictures of a stream have in common.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stream {
    /// What pictures are coded in: whole blocks of 8.
    pub coded: (u32, u32),
    /// What's to be seen of them, from the top left.
    pub size: (u32, u32),
    /// 30 times the level's number.
    pub level: u8,
    /// How many pictures are kept to predict from.
    pub kept: u32,
    /// How large blocks are: 16, 32 or 64.
    pub block: u32,
    /// What the encoder makes use of.
    pub amp: bool,
    pub sao: bool,
    pub transform_skip: bool,
    /// Pictures' quality isn't the same everywhere.
    pub changes_qp: bool,
    /// Pictures are predicted from two others, which are the same one.
    pub twice: bool,
}

/// How the numbers that tell pictures apart go around.
pub const LOG2_MAX_ORDER: u32 = 12;

/// The QP that slices tell the difference to.
pub const INIT_QP: u8 = 26;

/// How many blocks can be taken for a guess, besides the first.
pub const MERGE_CANDIDATES: u8 = 5;

impl Stream {
    /// Which level has room for all of it: 30 times its number.
    pub fn level_for((width, height): (u32, u32), fps: u32, bitrate: u32) -> u8 {
        /// The level, the most pixels a second, and the most kbit/s (of the main tier).
        const LEVELS: [(u8, u64, u32); 6] = [
            (150, 267_386_880, 25_000),
            (153, 534_773_760, 40_000),
            (156, 1_069_547_520, 60_000),
            (180, 1_069_547_520, 60_000),
            (183, 2_139_095_040, 120_000),
            (186, 4_278_190_080, 240_000),
        ];
        let pixels = u64::from(width) * u64::from(height);
        let fits = |&&(level, rate, kbps): &&(u8, u64, u32)| {
            // The most in one picture is for all of 5 the same, and for all of 6.
            let most = if level < 180 { 8_912_896 } else { 35_651_584 };
            pixels <= most && pixels * u64::from(fps) <= rate && bitrate / 1000 <= kbps
        };
        LEVELS.iter().find(fits).map_or(186, |level| level.0)
    }

    /// How many blocks there are across and down.
    pub const fn blocks(&self) -> (u32, u32) {
        let (width, height) = self.coded;
        (width.div_ceil(self.block), height.div_ceil(self.block))
    }

    fn profile(&self, b: &mut Bits) {
        b.u(8, 1); // Main, with no more than usual of anything
        b.u(32, 0x6000_0000); // it's also what "Main 10" decoders take
        b.flags(&[true, false, true, true]); // whole pictures, one after another
        b.u(32, 0);
        b.u(12, 0);
        b.u(8, self.level.into());
    }

    fn kept(&self, b: &mut Bits) {
        b.flag(true);
        b.ue(self.kept); // and the one that's decoded
        b.ue(0); // they're shown in this order...
        b.ue(0); // ...without waiting for others
    }

    /// The parameter sets that go before a keyframe.
    pub fn parameters(&self) -> Vec<u8> {
        [self.vps(), self.sps(), self.pps()].concat()
    }

    fn vps(&self) -> Vec<u8> {
        let mut b = Bits::default();
        b.u(4, 0);
        b.flags(&[true, true]);
        b.u(6, 0);
        b.u(3, 0);
        b.flag(true);
        b.u(16, 0xffff);
        self.profile(&mut b);
        self.kept(&mut b);
        b.u(6, 0);
        b.ue(0);
        b.flag(false); // nothing about time
        b.flag(false);
        b.unit(32)
    }

    fn sps(&self) -> Vec<u8> {
        let mut b = Bits::default();
        b.u(4, 0);
        b.u(3, 0);
        b.flag(true);
        self.profile(&mut b);
        b.ue(0);
        b.ue(1); // 4:2:0
        let (coded, size) = (self.coded, self.size);
        b.ue(coded.0);
        b.ue(coded.1);
        b.flag(coded != size);
        if coded != size {
            b.ue(0);
            b.ue((coded.0 - size.0) / 2);
            b.ue(0);
            b.ue((coded.1 - size.1) / 2);
        }
        b.ue(0); // 8 bits
        b.ue(0);
        b.ue(LOG2_MAX_ORDER - 4);
        self.kept(&mut b);
        // Blocks are divided down to 8, and what's left of them is transformed in 4 to 32.
        b.ue(0);
        b.ue(self.block.ilog2() - 3);
        b.ue(0);
        b.ue(self.largest_transform() - 2);
        b.ue(self.depth());
        b.ue(self.depth());
        b.flags(&[false, self.amp, self.sao, false]);
        b.ue(0); // each picture tells which others it needs
        b.flag(false);
        b.flags(&[false, false]);
        // (BT.601's colors from 16 to 235, which is what it means to say nothing.)
        b.flag(false);
        b.flag(false);
        b.unit(nal::SPS)
    }

    fn pps(&self) -> Vec<u8> {
        let mut b = Bits::default();
        b.ue(0);
        b.ue(0);
        b.flags(&[false, false]);
        b.u(3, 0);
        b.flags(&[false, false]);
        b.ue(0); // predicted from one picture
        b.ue(0);
        b.se(i32::from(INIT_QP) - 26);
        b.flags(&[false, self.transform_skip, self.changes_qp]);
        if self.changes_qp {
            b.ue(0);
        }
        b.se(0);
        b.se(0);
        b.flags(&[false, false, false, false]);
        b.flags(&[false, false]);
        b.flag(true); // filters cross slices
        b.flag(false);
        b.flag(false);
        b.flag(false);
        b.ue(0);
        b.flags(&[false, false]);
        b.unit(nal::PPS)
    }

    /// The largest part that's transformed at once: as a power of two.
    pub fn largest_transform(&self) -> u32 {
        self.block.ilog2().min(5)
    }

    /// How often parts are divided at most before they're transformed.
    pub fn depth(&self) -> u32 {
        (self.block.ilog2() - 2).min(3)
    }

    /// Goes before the picture that has this place in the `order`, which is 0 for keyframes.
    /// `kept` are the places of those that are kept, the newest first, and `base` is the one
    /// among them that it's predicted from.
    pub fn slice(&self, order: u32, kept: &[u32], base: u32) -> Vec<u8> {
        let mut b = Bits::default();
        let is_key = order == 0;
        b.flag(true); // the first slice, and the only one
        if is_key {
            b.flag(false);
        }
        b.ue(0);
        b.ue(match (is_key, self.twice) {
            (true, _) => 2,
            (_, true) => 0,
            (_, false) => 1,
        });
        if !is_key {
            b.u(LOG2_MAX_ORDER, order % (1 << LOG2_MAX_ORDER));
            b.flag(false);
            b.ue(kept.len() as u32);
            b.ue(0);
            let mut last = order;
            for &place in kept {
                b.ue(last - place - 1);
                b.flag(place == base);
                last = place;
            }
        }
        if self.sao {
            b.flags(&[true, true]);
        }
        if !is_key {
            b.flag(false);
            if self.twice {
                b.flag(false);
            }
            b.ue((5 - MERGE_CANDIDATES).into());
        }
        b.se(0);
        b.flag(true); // filters cross slices
        b.unit(if is_key { nal::IDR_W_RADL } else { 1 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hevc::{Color, Sets, ShortTerm, Start, kind, units};

    fn stream(size: (u32, u32), block: u32) -> Stream {
        Stream {
            coded: (
                size.0.next_multiple_of(16),
                size.1.next_multiple_of(16),
            ),
            size,
            level: 153,
            kept: 5,
            block,
            amp: true,
            sao: true,
            transform_skip: false,
            changes_qp: true,
            twice: false,
        }
    }

    #[test]
    fn decoders_understand_it() {
        for (size, block) in [((1920, 1080), 32), ((2560, 1440), 64), ((192, 144), 16)] {
            let stream = stream(size, block);
            let mut sets = Sets::default();
            let parameters = stream.parameters();
            let kinds: Vec<_> = units(&parameters).map(kind).collect();
            assert_eq!(kinds, [32, nal::SPS, nal::PPS]);
            for unit in units(&parameters) {
                sets.take(unit).unwrap();
            }
            let key = stream.slice(0, &[], 0);
            let key = units(&key).next().unwrap();
            let start = Start::read(key, &sets).unwrap().unwrap();
            assert!(start.idr);
            assert_eq!((start.sps.size, start.sps.coded), (size, stream.coded));
            assert_eq!(start.sps.max_dec_pic_buffering_minus1, 5);
            assert_eq!(start.sps.color, Color::default());
            assert_eq!(8 << start.sps.log2_diff_max_min_cb, block);
            assert!(start.sps.sao && start.sps.amp && !start.sps.temporal_mvp);
            assert_eq!(start.pps.cu_qp_delta_depth, Some(0));

            // The last two got lost.
            let next = stream.slice(5000, &[4997, 4996, 4990], 4997);
            let next = units(&next).next().unwrap();
            let start = Start::read(next, &sets).unwrap().unwrap();
            assert!(!start.idr);
            assert_eq!(start.poc_lsb, 5000 % 4096);
            let before = vec![(-3, true), (-4, false), (-10, false)];
            let after = vec![];
            assert_eq!(start.short_term, ShortTerm { before, after });
        }
    }

    #[test]
    fn nothing_looks_like_a_start() {
        let mut b = Bits::default();
        for byte in [0, 0, 0, 0, 1, 0, 0, 3, 0, 0, 4] {
            b.u(8, byte);
        }
        let start = [0, 0, 0, 1, 2, 1];
        let rest = [0, 0, 3, 0, 0, 3, 1, 0, 0, 3, 3, 0, 0, 4, 0x80];
        assert_eq!(b.unit(1), [&start[..], &rest].concat());
    }

    #[test]
    fn levels_have_enough_room() {
        let level = Stream::level_for;
        assert_eq!(level((1920, 1080), 60, 20_000_000), 150);
        assert_eq!(level((3840, 2160), 60, 30_000_000), 153);
        assert_eq!(level((3840, 2160), 120, 30_000_000), 156);
        assert_eq!(level((2560, 1440), 60, 50_000_000), 156);
        assert_eq!(level((7680, 4320), 30, 50_000_000), 180);
        assert_eq!(level((7680, 4320), 240, 1), 186);
    }
}
