//! What the network learned, as `weights.py` wrote it down.

/// How many weights of a [`Matrix`] have a scale of their own.
const GROUP: usize = 32;

/// The largest weight there, as it's written.
const TOP: f32 = 15.0;

/// A large matrix, by rows: what's added up is whole numbers, as that takes a fourth of the memory.
pub struct Matrix {
    pub weights: Vec<i8>,
    /// What to multiply the weights of each row with.
    pub scales: Vec<f32>,
}

/// Reads one thing after another.
pub struct Reader<'a>(pub &'a [u8]);

impl Reader<'_> {
    fn bytes(&mut self, count: usize) -> Option<&[u8]> {
        let (bytes, left) = self.0.split_at_checked(count)?;
        self.0 = left;
        Some(bytes)
    }

    /// Numbers of 16 bits.
    pub fn numbers(&mut self, count: usize) -> Option<Vec<f32>> {
        let (pairs, _) = self.bytes(count * 2)?.as_chunks();
        Some(pairs.iter().map(|b| half(u16::from_le_bytes(*b))).collect())
    }

    /// Rows of them.
    pub fn rows<const N: usize>(&mut self, count: usize) -> Option<Vec<[f32; N]>> {
        Some(self.numbers(count * N)?.as_chunks().0.to_vec())
    }

    pub fn matrix(&mut self, rows: usize, columns: usize) -> Option<Matrix> {
        let largest = self.numbers(rows)?;
        let shares = self.bytes(rows * columns / GROUP)?.to_vec();
        // Eight weights are in five bytes.
        let (packed, _) = self.bytes(rows * columns / 8 * 5)?.as_chunks::<5>();
        let mut weights = Vec::with_capacity(rows * columns);
        for (packed, share) in packed.as_chunks::<{ GROUP / 8 }>().0.iter().zip(shares) {
            let scale = f32::from(share) / 255.0 * f32::from(i8::MAX) / TOP;
            for &[a, b, c, d, e] in packed {
                let packed = u64::from_le_bytes([a, b, c, d, e, 0, 0, 0]);
                weights.extend((0..8).map(|i| {
                    let weight = (packed >> (i * 5) & 31) as f32 - 16.0;
                    (weight * scale).round() as i8
                }));
            }
        }
        let scales = largest
            .iter()
            .map(|largest| largest * TOP / f32::from(i8::MAX));
        Some(Matrix {
            weights,
            scales: scales.collect(),
        })
    }
}

/// A number of 16 bits (which are never infinite here).
fn half(bits: u16) -> f32 {
    let bits = u32::from(bits);
    let (sign, rest) = (bits >> 15 << 31, bits & 0x7fff);
    let number = match rest >> 10 {
        0 => rest as f32 * 2.0_f32.powi(-24),
        _ => f32::from_bits((rest << 13) + ((127 - 15) << 23)),
    };
    f32::from_bits(number.to_bits() | sign)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_read() {
        let bytes = [0x00, 0x3c, 0x00, 0xc0, 0x00, 0x00, 0x01, 0x80, 0xff, 0x7b];
        let numbers = Reader(&bytes).numbers(5).unwrap();
        assert_eq!(numbers, [1.0, -2.0, 0.0, -(2.0_f32.powi(-24)), 65504.0]);
        assert!(Reader(&bytes).numbers(6).is_none());
    }

    #[test]
    fn matrices_are_read() {
        // One row of 32 weights: -15, 15, and else 0, with half of the row's scale of 2.
        let mut codes = [16_u64; 32];
        (codes[0], codes[1]) = (1, 31);
        let mut bytes = vec![0x00, 0x40, 128];
        for codes in codes.chunks(8) {
            let packed = codes
                .iter()
                .rev()
                .fold(0, |packed, code| packed << 5 | code);
            bytes.extend(&packed.to_le_bytes()[..5]);
        }
        let mut reader = Reader(&bytes);
        let matrix = reader.matrix(1, 32).unwrap();
        assert!(reader.0.is_empty());
        let weight = |i: usize| f32::from(matrix.weights[i]) * matrix.scales[0];
        assert!((weight(0) + 15.0).abs() < 0.2, "{}", weight(0));
        assert!((weight(1) - 15.0).abs() < 0.2, "{}", weight(1));
        assert_eq!(matrix.weights[2..], [0; 30]);
    }
}
