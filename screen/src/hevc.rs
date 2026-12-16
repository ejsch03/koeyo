//! What GPUs want to be told about HEVC (ITU-T H.265) to decode it: its parameter sets, the
//! start of each picture's header, and which pictures it refers to. The GPU does the rest.
//!
//! What's read comes from others, so nothing about it is trusted.

use anyhow::{Context as _, Result, bail, ensure};

/// Reads bits, the highest of each byte first.
struct Bits {
    bytes: Vec<u8>,
    at: usize,
}

impl Bits {
    /// Of a NAL unit without its header, as far as `most` bytes of it.
    fn new(nal: &[u8], most: usize) -> Self {
        // Three zeros would look like the start of another, so there's a 3 among them.
        let (mut bytes, mut zeros) = (Vec::with_capacity(nal.len().min(most)), 0);
        for &byte in nal.iter().take(most) {
            if zeros >= 2 && byte == 3 {
                zeros = 0;
                continue;
            }
            zeros = if byte == 0 { zeros + 1 } else { 0 };
            bytes.push(byte);
        }
        Self { bytes, at: 0 }
    }

    fn bit(&mut self) -> Result<u32> {
        let byte = self.bytes.get(self.at / 8).context("it's cut off")?;
        let bit = byte >> (7 - self.at % 8) & 1;
        self.at += 1;
        Ok(bit.into())
    }

    fn flag(&mut self) -> Result<bool> {
        Ok(self.bit()? == 1)
    }

    /// So many bits, 32 at most.
    fn u(&mut self, bits: u32) -> Result<u32> {
        (0..bits).try_fold(0, |value, _| Ok(value << 1 | self.bit()?))
    }

    fn skip(&mut self, bits: usize) {
        self.at += bits;
    }

    /// A number of any size (Exp-Golomb), which may be `most` at most.
    fn ue(&mut self, most: u32) -> Result<u32> {
        let mut zeros = 0;
        while !self.flag()? {
            zeros += 1;
            ensure!(zeros < 32, "a number is too large");
        }
        let value = (1u64 << zeros) - 1 + u64::from(self.u(zeros)?);
        ensure!(value <= most.into(), "a number is too large ({value})");
        Ok(value as u32)
    }

    /// The same, with a sign.
    fn se(&mut self, most: u32) -> Result<i32> {
        let value = self.ue(most * 2)?;
        Ok(match value % 2 {
            0 => -((value / 2) as i32),
            _ => value.div_ceil(2) as i32,
        })
    }
}

/// The types of NAL units that matter here.
pub mod nal {
    pub const IDR_W_RADL: u8 = 19;
    pub const IDR_N_LP: u8 = 20;
    /// Pictures that decoding can start with.
    pub const IRAP: std::ops::RangeInclusive<u8> = 16..=23;
    /// All that have a part of a picture.
    pub const SLICES: std::ops::Range<u8> = 0..32;
    pub const SPS: u8 = 33;
    pub const PPS: u8 = 34;
}

/// The NAL units of a byte stream, without the marks between them.
pub fn units(stream: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut rest = after_mark(stream);
    std::iter::from_fn(move || {
        let start = rest?;
        // The next mark is 00 00 01, and zeros before it belong to neither.
        let end = find(start);
        rest = end.and_then(|end| after_mark(&start[end..]));
        let unit = &start[..end.unwrap_or(start.len())];
        let len = unit
            .iter()
            .rposition(|&byte| byte != 0)
            .map_or(0, |i| i + 1);
        Some(&unit[..len])
    })
    .filter(|unit| unit.len() > 2)
}

/// Where the next mark is.
fn find(bytes: &[u8]) -> Option<usize> {
    let mut at = 0;
    // It can only be where there's a 1 or a 0 every third byte, which is rare.
    while at + 2 < bytes.len() {
        match bytes[at + 2] {
            0 => at += 1,
            1 if bytes[at] == 0 && bytes[at + 1] == 0 => return Some(at),
            _ => at += 3,
        }
    }
    None
}

fn after_mark(bytes: &[u8]) -> Option<&[u8]> {
    find(bytes).map(|at| &bytes[at + 3..])
}

/// What type a NAL unit is.
pub const fn kind(unit: &[u8]) -> u8 {
    unit[0] >> 1 & 0x3f
}

/// Pictures that may be predicted from, relative to the one that's decoded.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShortTerm {
    /// Those shown before and after it, the nearest first: how far away, and whether this one
    /// is predicted from them (or only later ones are).
    pub before: Vec<(i32, bool)>,
    pub after: Vec<(i32, bool)>,
}

/// The most pictures a decoder keeps.
pub const MOST_KEPT: usize = 16;

impl ShortTerm {
    fn len(&self) -> usize {
        self.before.len() + self.after.len()
    }

    /// Reads one, which may be told by its difference to one of `others`. In a slice, that's
    /// any of them, and otherwise the last. Also returns how many pictures that one has.
    fn read(bits: &mut Bits, others: &[Self], in_slice: bool) -> Result<(Self, u8)> {
        if !others.is_empty() && bits.flag()? {
            let back = match in_slice {
                true => bits.ue(others.len() as u32 - 1)? as usize + 1,
                false => 1,
            };
            let other = &others[others.len() - back];
            let negative = bits.flag()?;
            let distance = bits.ue(0x7fff)? as i32 + 1;
            let shift = if negative { -distance } else { distance };
            return Ok((other.shifted(bits, shift)?, other.len() as u8));
        }
        let before = bits.ue(MOST_KEPT as u32)?;
        let after = bits.ue(MOST_KEPT as u32 - before)?;
        let mut read = |count, sign| {
            let mut away = 0;
            (0..count)
                .map(|_| {
                    away += sign * (bits.ue(0x7fff)? as i32 + 1);
                    Ok((away, bits.flag()?))
                })
                .collect::<Result<Vec<_>>>()
        };
        let (before, after) = (read(before, -1)?, read(after, 1)?);
        Ok((Self { before, after }, 0))
    }

    /// The same pictures seen from one that's `shift` away, with that one, as far as the bits
    /// say. (7.4.8 of the standard.)
    fn shifted(&self, bits: &mut Bits, shift: i32) -> Result<Self> {
        let all = self.before.iter().chain(&self.after).map(|(away, _)| *away);
        let mut kept = Vec::new();
        for away in all.chain([0]) {
            let used = bits.flag()?;
            if used || bits.flag()? {
                kept.push((away + shift, used));
            }
        }
        ensure!(kept.len() <= MOST_KEPT, "too many references");
        let side = |sign: i32| {
            let mut side: Vec<_> = kept.iter().filter(|(away, _)| away * sign > 0).collect();
            side.sort_by_key(|(away, _)| away * sign);
            side.into_iter().copied().collect()
        };
        Ok(Self {
            before: side(-1),
            after: side(1),
        })
    }
}

/// A sequence parameter set: what all pictures have in common.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sps {
    /// What pictures are coded in: multiples of the smallest block.
    pub coded: (u32, u32),
    /// What's to be seen of them, from the top left.
    pub size: (u32, u32),
    pub log2_max_poc_lsb: u32,
    pub max_dec_pic_buffering_minus1: u8,
    pub log2_min_cb_minus3: u8,
    pub log2_diff_max_min_cb: u8,
    pub log2_min_tb_minus2: u8,
    pub log2_diff_max_min_tb: u8,
    pub max_transform_depth_inter: u8,
    pub max_transform_depth_intra: u8,
    pub amp: bool,
    pub sao: bool,
    pub pcm: Option<Pcm>,
    pub short_term: Vec<ShortTerm>,
    /// Long-term references, if there can be any: their order (modulo), and whether pictures
    /// are predicted from them.
    pub long_term: Option<Vec<(u32, bool)>>,
    pub temporal_mvp: bool,
    pub strong_intra_smoothing: bool,
    pub color: Color,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pcm {
    pub depth_luma_minus1: u8,
    pub depth_chroma_minus1: u8,
    pub log2_min_cb_minus3: u8,
    pub log2_diff_max_min_cb: u8,
    pub loop_filter_disabled: bool,
}

/// How to get from Y, U and V to red, green and blue.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Color {
    /// They use all of the range from 0 to 255.
    pub full_range: bool,
    /// BT.709's way, otherwise BT.601's.
    pub bt709: bool,
}

impl Sps {
    /// Returns its number too.
    pub fn read(unit: &[u8]) -> Result<(usize, Self)> {
        let mut sps = Self::default();
        let b = &mut Bits::new(&unit[2..], usize::MAX);
        b.skip(4);
        let sub_layers = b.u(3)? as usize;
        b.skip(1);
        // The profile and the level.
        b.skip(96);
        let mut present = Vec::new();
        for _ in 0..sub_layers {
            present.push((b.flag()?, b.flag()?));
        }
        if sub_layers > 0 {
            b.skip(2 * (8 - sub_layers));
        }
        for (profile, level) in present {
            b.skip(88 * usize::from(profile) + 8 * usize::from(level));
        }

        let id = b.ue(15)? as usize;
        ensure!(b.ue(3)? == 1, "it isn't 4:2:0");
        let (width, height) = (b.ue(8192)?, b.ue(8192)?);
        let cropped = match b.flag()? {
            true => [b.ue(8192)?, b.ue(8192)?, b.ue(8192)?, b.ue(8192)?],
            false => [0; 4],
        };
        let [left, right, top, bottom] = cropped.map(|chroma| chroma * 2);
        ensure!(left == 0 && top == 0, "it's cut off on the left or the top");
        ensure!(right < width && bottom < height, "nothing is left of it");
        ensure!(width >= 16 && height >= 16, "it's too small");
        (sps.coded, sps.size) = ((width, height), (width - right, height - bottom));
        ensure!(b.ue(8)? == 0 && b.ue(8)? == 0, "it has more than 8 bits");
        sps.log2_max_poc_lsb = b.ue(12)? + 4;
        let all = b.flag()?;
        for _ in if all { 0 } else { sub_layers }..=sub_layers {
            sps.max_dec_pic_buffering_minus1 = b.ue(MOST_KEPT as u32 - 1)? as u8;
            b.ue(u32::MAX - 1)?;
            b.ue(u32::MAX - 1)?;
        }
        sps.log2_min_cb_minus3 = b.ue(3)? as u8;
        sps.log2_diff_max_min_cb = b.ue(3)? as u8;
        sps.log2_min_tb_minus2 = b.ue(3)? as u8;
        sps.log2_diff_max_min_tb = b.ue(3)? as u8;
        sps.max_transform_depth_inter = b.ue(4)? as u8;
        sps.max_transform_depth_intra = b.ue(4)? as u8;
        let block = 8 << sps.log2_min_cb_minus3;
        ensure!(width % block == 0 && height % block == 0, "odd size");
        ensure!(!b.flag()?, "it has scaling lists");
        (sps.amp, sps.sao) = (b.flag()?, b.flag()?);
        if b.flag()? {
            sps.pcm = Some(Pcm {
                depth_luma_minus1: b.u(4)? as u8,
                depth_chroma_minus1: b.u(4)? as u8,
                log2_min_cb_minus3: b.ue(2)? as u8,
                log2_diff_max_min_cb: b.ue(2)? as u8,
                loop_filter_disabled: b.flag()?,
            });
        }
        for _ in 0..b.ue(64)? {
            let (set, _) = ShortTerm::read(b, &sps.short_term, false)?;
            sps.short_term.push(set);
        }
        if b.flag()? {
            let sets = (0..b.ue(32)?).map(|_| Ok((b.u(sps.log2_max_poc_lsb)?, b.flag()?)));
            sps.long_term = Some(sets.collect::<Result<_>>()?);
        }
        (sps.temporal_mvp, sps.strong_intra_smoothing) = (b.flag()?, b.flag()?);
        if b.flag()? {
            sps.color = Color::read(b)?;
        }
        Ok((id, sps))
    }
}

impl Color {
    /// What Y, U, V and 1, each from 0 to 1, add to red, green and blue.
    pub fn to_rgb(self) -> [[f32; 4]; 3] {
        let (red, blue) = match self.bt709 {
            true => (0.2126, 0.0722),
            false => (0.299, 0.114),
        };
        let green = 1.0 - red - blue;
        // Otherwise Y is from 16 to 235, and U and V are from 16 to 240.
        let (luma, black, chroma) = match self.full_range {
            true => (1.0, 0.0, 1.0),
            false => (255.0 / 219.0, 16.0 / 255.0, 255.0 / 224.0),
        };
        const NONE: f32 = 128.0 / 255.0;
        let row = |u: f32, v: f32| {
            let (u, v) = (u * chroma, v * chroma);
            [luma, u, v, -luma * black - NONE * (u + v)]
        };
        [
            row(0.0, 2.0 * (1.0 - red)),
            row(
                -2.0 * blue * (1.0 - blue) / green,
                -2.0 * red * (1.0 - red) / green,
            ),
            row(2.0 * (1.0 - blue), 0.0),
        ]
    }

    /// From the start of the "video usability information".
    fn read(b: &mut Bits) -> Result<Self> {
        let mut color = Self::default();
        if b.flag()? && b.u(8)? == 255 {
            b.skip(32);
        }
        if b.flag()? {
            b.skip(1);
        }
        if b.flag()? {
            b.skip(3);
            color.full_range = b.flag()?;
            if b.flag()? {
                b.skip(16);
                color.bt709 = b.u(8)? == 1;
            }
        }
        Ok(color)
    }
}

/// A picture parameter set.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pps {
    /// The number of its [`Sps`].
    pub sps: usize,
    pub dependent_slices: bool,
    pub output_flag_present: bool,
    pub extra_slice_header_bits: u8,
    pub sign_data_hiding: bool,
    pub cabac_init_present: bool,
    pub ref_idx_default_minus1: [u8; 2],
    pub init_qp_minus26: i8,
    pub constrained_intra_pred: bool,
    pub transform_skip: bool,
    /// How deep the QP can change, if it can.
    pub cu_qp_delta_depth: Option<u8>,
    pub cb_qp_offset: i8,
    pub cr_qp_offset: i8,
    pub slice_chroma_qp_offsets: bool,
    pub weighted_pred: bool,
    pub weighted_bipred: bool,
    pub transquant_bypass: bool,
    pub tiles: Option<Tiles>,
    pub entropy_coding_sync: bool,
    pub loop_filter_across_slices: bool,
    pub deblocking_override: bool,
    pub deblocking_disabled: bool,
    pub beta_offset_div2: i8,
    pub tc_offset_div2: i8,
    pub lists_modification: bool,
    pub log2_parallel_merge_minus2: u8,
    pub slice_header_extension: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tiles {
    /// The sizes of columns and rows, minus 1, except the last of each. None if they're
    /// equal.
    pub sizes: Option<(Vec<u16>, Vec<u16>)>,
    pub columns_minus1: u8,
    pub rows_minus1: u8,
    pub loop_filter_across: bool,
}

/// The most columns and rows of tiles.
pub const MOST_TILES: (usize, usize) = (20, 22);

impl Pps {
    /// Returns its number too.
    pub fn read(unit: &[u8]) -> Result<(usize, Self)> {
        let b = &mut Bits::new(&unit[2..], usize::MAX);
        let id = b.ue(63)? as usize;
        let mut pps = Self {
            sps: b.ue(15)? as usize,
            dependent_slices: b.flag()?,
            output_flag_present: b.flag()?,
            extra_slice_header_bits: b.u(3)? as u8,
            sign_data_hiding: b.flag()?,
            cabac_init_present: b.flag()?,
            ref_idx_default_minus1: [b.ue(14)? as u8, b.ue(14)? as u8],
            init_qp_minus26: b.se(26)? as i8,
            constrained_intra_pred: b.flag()?,
            transform_skip: b.flag()?,
            ..Self::default()
        };
        if b.flag()? {
            pps.cu_qp_delta_depth = Some(b.ue(3)? as u8);
        }
        (pps.cb_qp_offset, pps.cr_qp_offset) = (b.se(12)? as i8, b.se(12)? as i8);
        pps.slice_chroma_qp_offsets = b.flag()?;
        (pps.weighted_pred, pps.weighted_bipred) = (b.flag()?, b.flag()?);
        pps.transquant_bypass = b.flag()?;
        let tiles = b.flag()?;
        pps.entropy_coding_sync = b.flag()?;
        if tiles {
            let columns = b.ue(MOST_TILES.0 as u32 - 1)?;
            let rows = b.ue(MOST_TILES.1 as u32 - 1)?;
            let sizes = match b.flag()? {
                true => None,
                false => {
                    let mut read = |count| -> Result<Vec<u16>> {
                        (0..count).map(|_| Ok(b.ue(8191)? as u16)).collect()
                    };
                    Some((read(columns)?, read(rows)?))
                }
            };
            pps.tiles = Some(Tiles {
                sizes,
                columns_minus1: columns as u8,
                rows_minus1: rows as u8,
                loop_filter_across: b.flag()?,
            });
        }
        pps.loop_filter_across_slices = b.flag()?;
        if b.flag()? {
            (pps.deblocking_override, pps.deblocking_disabled) = (b.flag()?, b.flag()?);
            if !pps.deblocking_disabled {
                (pps.beta_offset_div2, pps.tc_offset_div2) = (b.se(6)? as i8, b.se(6)? as i8);
            }
        }
        ensure!(!b.flag()?, "it has scaling lists");
        pps.lists_modification = b.flag()?;
        pps.log2_parallel_merge_minus2 = b.ue(4)? as u8;
        pps.slice_header_extension = b.flag()?;
        Ok((id, pps))
    }
}

/// All parameter sets that came.
pub struct Sets {
    sps: [Option<Sps>; 16],
    pps: [Option<Pps>; 64],
}

impl Default for Sets {
    fn default() -> Self {
        Self {
            sps: [const { None }; 16],
            pps: [const { None }; 64],
        }
    }
}

impl Sets {
    /// Takes it if it's one.
    pub fn take(&mut self, unit: &[u8]) -> Result<()> {
        match kind(unit) {
            nal::SPS => {
                let (id, sps) = Sps::read(unit).context("the sequence's parameters")?;
                self.sps[id] = Some(sps);
            }
            nal::PPS => {
                let (id, pps) = Pps::read(unit).context("the picture's parameters")?;
                self.pps[id] = Some(pps);
            }
            _ => {}
        }
        Ok(())
    }
}

/// What the first slice of a picture tells of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Start<'a> {
    pub sps: &'a Sps,
    pub pps: &'a Pps,
    /// It's one that decoding can start with; and one that nothing before matters to.
    pub irap: bool,
    pub idr: bool,
    /// Its place in the order they're shown in, modulo [`Sps::log2_max_poc_lsb`].
    pub poc_lsb: u32,
    pub short_term: ShortTerm,
    /// Long-term references: their place in that order, whether that's all of it or modulo,
    /// and whether this picture is predicted from them.
    pub long_term: Vec<(i32, bool, bool)>,
    /// How many bits in the slice tell `short_term`, and how many pictures the one has that
    /// it's told by the difference to.
    pub short_term_bits: u16,
    pub other_pictures: u8,
}

impl<'a> Start<'a> {
    /// `None` if it isn't a picture's first slice.
    pub fn read(unit: &[u8], sets: &'a Sets) -> Result<Option<Self>> {
        let kind = kind(unit);
        // Headers are short; the rest is the picture.
        let b = &mut Bits::new(&unit[2..], 1024);
        if !b.flag()? {
            return Ok(None);
        }
        let irap = nal::IRAP.contains(&kind);
        let idr = matches!(kind, nal::IDR_W_RADL | nal::IDR_N_LP);
        if irap {
            b.skip(1);
        }
        let pps = sets.pps[b.ue(63)? as usize].as_ref();
        let pps = pps.context("parameters are missing")?;
        let sps = sets.sps[pps.sps].as_ref();
        let sps = sps.context("parameters are missing")?;
        b.skip(pps.extra_slice_header_bits.into());
        b.ue(2)?;
        if pps.output_flag_present {
            b.skip(1);
        }
        let mut start = Self {
            sps,
            pps,
            irap,
            idr,
            poc_lsb: 0,
            short_term: ShortTerm::default(),
            long_term: Vec::new(),
            short_term_bits: 0,
            other_pictures: 0,
        };
        if idr {
            return Ok(Some(start));
        }
        start.poc_lsb = b.u(sps.log2_max_poc_lsb)?;
        let sets = &sps.short_term;
        if !b.flag()? {
            let before = b.at;
            (start.short_term, start.other_pictures) = ShortTerm::read(b, sets, true)?;
            start.short_term_bits = (b.at - before) as u16;
        } else {
            let set = match sets.len() {
                0 => bail!("it refers to references that aren't there"),
                count => b.u(usize::BITS - (count - 1).leading_zeros())?,
            };
            let set = sets.get(set as usize);
            start.short_term = set.context("there are no such references")?.clone();
        }
        if let Some(sets) = &sps.long_term {
            start.read_long_term(b, sets)?;
        }
        let pictures = start.short_term.len() + start.long_term.len();
        ensure!(pictures <= MOST_KEPT, "too many references");
        Ok(Some(start))
    }

    fn read_long_term(&mut self, b: &mut Bits, sets: &[(u32, bool)]) -> Result<()> {
        let bits = self.sps.log2_max_poc_lsb;
        let from_sets = match sets.len() {
            0 => 0,
            _ => b.ue(MOST_KEPT as u32)?,
        };
        let count = from_sets + b.ue(MOST_KEPT as u32)?;
        let mut cycles = 0;
        for i in 0..count {
            let (lsb, used) = match i < from_sets {
                true => {
                    let set = b.u(usize::BITS - (sets.len() - 1).leading_zeros())?;
                    *sets
                        .get(set as usize)
                        .context("there's no such reference")?
                }
                false => (b.u(bits)?, b.flag()?),
            };
            // They're told by the difference to the one before.
            if i == 0 || i == from_sets {
                cycles = 0;
            }
            let whole = b.flag()?;
            if whole {
                cycles += b.ue(0xffff)?;
            }
            let lsb = lsb as i32;
            let poc = match whole {
                // (Relative to this picture; made absolute once its own is known.)
                true => lsb - self.poc_lsb as i32 - ((cycles as i32) << bits.min(16)),
                false => lsb,
            };
            self.long_term.push((poc, whole, used));
        }
        Ok(())
    }
}

/// Counts pictures in the order they're shown in, from what slices tell of it.
#[derive(Default)]
pub struct Order {
    /// The last one's.
    last: i32,
}

impl Order {
    pub fn count(&mut self, start: &Start) -> i32 {
        if start.irap {
            self.last = start.poc_lsb as i32;
            return self.last;
        }
        // It's the one nearest to the last.
        let cycle = 1 << start.sps.log2_max_poc_lsb;
        let ahead = (start.poc_lsb as i32)
            .wrapping_sub(self.last)
            .rem_euclid(cycle);
        let ahead = if ahead < cycle / 2 {
            ahead
        } else {
            ahead - cycle
        };
        self.last = self.last.wrapping_add(ahead);
        self.last
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_are_found() {
        let stream = [
            &[0, 0, 0, 1, 64, 1, 5][..],
            &[0, 0, 1, 66, 1, 0, 0, 3, 1],
            &[0, 0, 0, 0, 1, 1, 2],
            &[0, 0, 1, 38, 9, 0, 1, 0, 7, 0, 0],
        ]
        .concat();
        let units: Vec<_> = units(&stream).collect();
        assert_eq!(
            units,
            [&[64, 1, 5][..], &[66, 1, 0, 0, 3, 1], &[38, 9, 0, 1, 0, 7]]
        );
        assert_eq!(super::units(&[1, 2, 3]).count(), 0);
        assert_eq!(super::units(&[]).count(), 0);
    }

    #[test]
    fn colors_are_right() {
        let rgb = |color: Color, yuv: [u8; 3]| {
            let [y, u, v] = yuv.map(|value| f32::from(value) / 255.0);
            color.to_rgb().map(|[a, b, c, d]| {
                let value = a * y + b * u + c * v + d;
                (value * 255.0).round() as i32
            })
        };
        let limited = Color::default();
        assert_eq!(rgb(limited, [16, 128, 128]), [0, 0, 0]);
        assert_eq!(rgb(limited, [235, 128, 128]), [255, 255, 255]);
        // Red, as BT.601 has it.
        let [r, g, b] = rgb(limited, [81, 90, 240]);
        assert!((r - 255).abs() < 2 && g.abs() < 2 && b.abs() < 2);
        let full = Color {
            full_range: true,
            bt709: true,
        };
        assert_eq!(rgb(full, [0, 128, 128]), [0, 0, 0]);
        assert_eq!(rgb(full, [255, 128, 128]), [255, 255, 255]);
    }

    #[test]
    fn numbers_are_read() {
        // 1, 010, 011, 00100, 00101 and 0000 as bits, with a 3 that's only there to break up
        // zeros.
        let mut bits = Bits::new(&[0b1010_0110, 0b0100_0010, 0b1000_0000], 9);
        let read: Vec<_> = (0..5).map(|_| bits.ue(9).unwrap()).collect();
        assert_eq!(read, [0, 1, 2, 3, 4]);
        assert!(bits.ue(9).is_err());
        assert_eq!(Bits::new(&[0, 0, 3, 1, 3], 9).bytes, [0, 0, 1, 3]);
        let mut bits = Bits::new(&[0b1010_0110, 0b0100_0010, 0b1000_0000], 9);
        let read: Vec<_> = (0..5).map(|_| bits.se(9).unwrap()).collect();
        assert_eq!(read, [0, 1, -1, 2, -2]);
        assert!(Bits::new(&[0b0010_0000], 9).ue(2).is_err());
    }

    #[test]
    fn order_goes_on_after_it_wraps_around() {
        let (sps, pps) = (
            Sps {
                log2_max_poc_lsb: 4,
                ..Sps::default()
            },
            Pps::default(),
        );
        let mut order = Order::default();
        let mut count = |lsb, irap| {
            order.count(&Start {
                sps: &sps,
                pps: &pps,
                irap,
                idr: irap,
                poc_lsb: lsb,
                short_term: ShortTerm::default(),
                long_term: Vec::new(),
                short_term_bits: 0,
                other_pictures: 0,
            })
        };
        assert_eq!(count(0, true), 0);
        for i in 1..100 {
            assert_eq!(count(i % 16, false), i as i32);
        }
        assert_eq!(count(1, false), 97);
        assert_eq!(count(0, true), 0);
    }

    #[test]
    fn nonsense_is_turned_down() {
        let mut seed = 1u64;
        let mut byte = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 9) as u8
        };
        let mut sets = Sets::default();
        for i in 0..20_000 {
            let kind = [nal::SPS, nal::PPS, 1, nal::IDR_N_LP][i % 4];
            let mut unit = vec![kind << 1, 1];
            unit.extend((0..40).map(|_| byte() & byte()));
            let _ = sets.take(&unit);
            let _ = Start::read(&unit, &sets);
        }
    }
}
