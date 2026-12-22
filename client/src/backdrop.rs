//! What's behind the settings: the rest of the window, blurred. Slint can't blur, so this takes
//! a picture of the window, and blurs that. It's done as the settings open, and again when the
//! window changes, so it costs nothing while they're open.

use crate::{AppWindow, Prefs};
use koeyo_screen::{sources::Thumbnail, surface::Area};
use slint::{ComponentHandle, Image, Rgb8Pixel, Rgba8Pixel, SharedPixelBuffer};
use tracing::warn;

/// What's watched, which Slint knows nothing of: how it looks, what of the window it takes, and
/// where all of it would be.
pub struct Watched {
    pub look: Thumbnail,
    pub seen: Area,
    pub picture: Area,
}

/// How wide the squares are that become one color each, in the window's own measure...
const SQUARE: f32 = 6.0;

/// ...and how far those are blurred, in squares. (With less, the squares show.)
const SIGMA: f32 = 1.5;

/// Draws what's behind the settings, and shows them if they're about to open. The window is
/// drawn meanwhile, so nothing that this calls may be borrowed.
pub fn show(window: &AppWindow, watched: Option<&Watched>) {
    let prefs = window.global::<Prefs>();
    if !prefs.get_opening() && !prefs.get_shown() {
        return; // they're closed again
    }
    prefs.set_away(true);
    let taken = window.window().take_snapshot();
    prefs.set_away(false);
    prefs.set_backdrop(match taken {
        Ok(mut picture) => {
            if let Some(watched) = watched {
                put_in(&mut picture, watched);
            }
            let square = (SQUARE * window.window().scale_factor()).round().max(1.0);
            Image::from_rgb8(blur(&picture, square as usize))
        }
        Err(e) => {
            warn!("no picture of the window: {e}");
            Image::default()
        }
    });
    prefs.set_opening(false);
    prefs.set_shown(true);
}

/// Puts what's watched where it is. (Its pixels become squares, which are blurred anyway.)
fn put_in(window: &mut SharedPixelBuffer<Rgba8Pixel>, watched: &Watched) {
    let Watched {
        look,
        seen,
        picture,
    } = watched;
    let (width, height) = (window.width() as i32, window.height() as i32);
    let (across, down) = (look.size.0 as i32, look.size.1 as i32);
    if picture.width < 1 || picture.height < 1 || across < 1 || down < 1 {
        return;
    }
    let left = seen.x.max(picture.x).clamp(0, width);
    let right = (seen.x + seen.width)
        .min(picture.x + picture.width)
        .clamp(left, width);
    let top = seen.y.max(picture.y).clamp(0, height);
    let bottom = (seen.y + seen.height)
        .min(picture.y + picture.height)
        .clamp(top, height);
    let columns: Vec<usize> = (left..right)
        .map(|x| ((x - picture.x) * across / picture.width) as usize)
        .collect();
    let (from, _) = look.pixels.as_chunks::<4>();
    let to = window.make_mut_slice();
    for y in top..bottom {
        let row = ((y - picture.y) * down / picture.height * across) as usize;
        let row = &from[row..row + across as usize];
        let at = (y * width + left) as usize;
        for (pixel, column) in to[at..].iter_mut().zip(&columns) {
            let [r, g, b, _] = row[*column];
            *pixel = Rgba8Pixel::new(r, g, b, 255);
        }
    }
}

type Color = [f32; 3];

/// Blurs a picture. It's made smaller first, which most of the work is spared by, and as large
/// as it was in the end.
fn blur(picture: &SharedPixelBuffer<Rgba8Pixel>, square: usize) -> SharedPixelBuffer<Rgb8Pixel> {
    let (width, height) = (picture.width() as usize, picture.height() as usize);
    let mut blurred = SharedPixelBuffer::new(picture.width(), picture.height());
    if width == 0 || height == 0 {
        return blurred;
    }
    let across = width.div_ceil(square);
    let mut squares = shrink(picture.as_slice(), width, square);
    let weights = weights();
    // Along the rows, then along the columns.
    let mut row = Vec::new();
    for line in squares.chunks_mut(across) {
        row.clear();
        row.extend_from_slice(line);
        for (x, color) in line.iter_mut().enumerate() {
            *color = around(&weights, x, across, |x| row[x]);
        }
    }
    let before = squares.clone();
    let down = squares.len() / across;
    for (i, color) in squares.iter_mut().enumerate() {
        let (x, y) = (i % across, i / across);
        *color = around(&weights, y, down, |y| before[y * across + x]);
    }
    enlarge(&squares, across, square, blurred.make_mut_slice(), width);
    blurred
}

/// What squares of `square` pixels have on average, row by row.
fn shrink(pixels: &[Rgba8Pixel], width: usize, square: usize) -> Vec<Color> {
    let mut squares = Vec::new();
    let mut sums = vec![[0u32; 3]; width.div_ceil(square)];
    for rows in pixels.chunks(width * square) {
        sums.fill([0; 3]);
        for row in rows.chunks(width) {
            for (sum, part) in sums.iter_mut().zip(row.chunks(square)) {
                for pixel in part {
                    sum[0] += u32::from(pixel.r);
                    sum[1] += u32::from(pixel.g);
                    sum[2] += u32::from(pixel.b);
                }
            }
        }
        let high = rows.len() / width;
        squares.extend(sums.iter().enumerate().map(|(x, sum)| {
            let wide = square.min(width - x * square);
            sum.map(|sum| sum as f32 / (wide * high) as f32)
        }));
    }
    squares
}

/// How much the squares around one add to it, by how far they are from it.
fn weights() -> [f32; 6] {
    let weights: [f32; 6] =
        std::array::from_fn(|i| (-((i * i) as f32) / (2.0 * SIGMA * SIGMA)).exp());
    let sum = 2.0 * weights.iter().sum::<f32>() - weights[0];
    weights.map(|weight| weight / sum)
}

/// What's around the one at `at` of `count`, which go on beyond the ends as they are there.
fn around(weights: &[f32], at: usize, count: usize, color: impl Fn(usize) -> Color) -> Color {
    let mut sum = color(at).map(|it| it * weights[0]);
    for (far, weight) in weights.iter().enumerate().skip(1) {
        let (before, after) = (
            color(at.saturating_sub(far)),
            color((at + far).min(count - 1)),
        );
        for i in 0..3 {
            sum[i] += (before[i] + after[i]) * weight;
        }
    }
    sum
}

/// Makes a picture of squares again, going from one's middle to the next one's.
fn enlarge(squares: &[Color], across: usize, square: usize, to: &mut [Rgb8Pixel], width: usize) {
    /// What's added before it's rounded down, so that slow changes don't show as stripes.
    const DITHER: [[f32; 4]; 4] = [
        [0.03, 0.53, 0.16, 0.66],
        [0.78, 0.28, 0.91, 0.41],
        [0.22, 0.72, 0.09, 0.59],
        [0.97, 0.47, 0.84, 0.34],
    ];
    let down = squares.len() / across;
    // The two that a pixel is between, and how far it is on its way.
    let between = |at: usize, count: usize| {
        let place = ((at as f32 + 0.5) / square as f32 - 0.5).clamp(0.0, (count - 1) as f32);
        let first = place as usize;
        (first, (first + 1).min(count - 1), place - first as f32)
    };
    let columns: Vec<_> = (0..width).map(|x| between(x, across)).collect();
    let mut row = vec![[0.0; 3]; across];
    for (y, line) in to.chunks_mut(width).enumerate() {
        let (above, below, part) = between(y, down);
        let above = &squares[above * across..][..across];
        let below = &squares[below * across..][..across];
        for ((color, above), below) in row.iter_mut().zip(above).zip(below) {
            *color = std::array::from_fn(|i| above[i] + (below[i] - above[i]) * part);
        }
        let dither = &DITHER[y % 4];
        for ((x, pixel), &(left, right, part)) in line.iter_mut().enumerate().zip(&columns) {
            let (left, right) = (&row[left], &row[right]);
            let [r, g, b] = std::array::from_fn(|i| {
                (left[i] + (right[i] - left[i]) * part + dither[x % 4]) as u8
            });
            *pixel = Rgb8Pixel { r, g, b };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(
        (width, height): (u32, u32),
        color: impl Fn(u32, u32) -> [u8; 3],
    ) -> SharedPixelBuffer<Rgba8Pixel> {
        let mut picture = SharedPixelBuffer::new(width, height);
        for (i, pixel) in picture.make_mut_slice().iter_mut().enumerate() {
            let [r, g, b] = color(i as u32 % width, i as u32 / width);
            *pixel = Rgba8Pixel::new(r, g, b, 255);
        }
        picture
    }

    #[test]
    fn one_color_stays_that_color() {
        for size in [(1, 1), (7, 3), (64, 48), (101, 67)] {
            let blurred = blur(&picture(size, |_, _| [21, 0, 255]), 8);
            assert_eq!((blurred.width(), blurred.height()), size);
            let same = |pixel: &Rgb8Pixel| (pixel.r, pixel.g, pixel.b) == (21, 0, 255);
            assert!(blurred.as_slice().iter().all(same), "{size:?}");
        }
        assert_eq!(blur(&SharedPixelBuffer::new(0, 5), 8).as_slice().len(), 0);
    }

    #[test]
    fn edges_become_slopes_and_details_vanish() {
        // Black beside white, with a thin line in both.
        let blurred = blur(
            &picture((400, 40), |x, _| {
                [if x % 50 == 7 {
                    128
                } else if x < 200 {
                    0
                } else {
                    255
                }; 3]
            }),
            8,
        );
        let row: Vec<i32> = blurred.as_slice()[20 * 400..][..400]
            .iter()
            .map(|pixel| pixel.r.into())
            .collect();
        let steepest = row.windows(2).map(|two| (two[1] - two[0]).abs()).max();
        assert!(steepest <= Some(10), "{steepest:?}");
        assert!(row[100] < 12 && row[300] > 243, "{} {}", row[100], row[300]);
        assert!((100..156).contains(&row[200]), "{}", row[200]);
    }

    #[test]
    fn what_is_watched_is_where_it_shows() {
        let area = |x, y, width, height| Area {
            x,
            y,
            width,
            height,
        };
        let mut window = picture((100, 60), |_, _| [0; 3]);
        // Red on the left, green on the right, and the upper half covered.
        let look = Thumbnail {
            pixels: [[255, 0, 0, 255], [0, 255, 0, 255]].concat(),
            size: (2, 1),
        };
        let mut watched = Watched {
            look,
            seen: area(20, 30, 40, 20),
            picture: area(20, 10, 40, 40),
        };
        put_in(&mut window, &watched);
        let at = |x: usize, y: usize| {
            let pixel = window.as_slice()[y * 100 + x];
            [pixel.r, pixel.g, pixel.b]
        };
        assert_eq!([at(20, 30), at(39, 49)], [[255, 0, 0]; 2]);
        assert_eq!([at(40, 30), at(59, 49)], [[0, 255, 0]; 2]);
        for (x, y) in [(19, 40), (60, 40), (30, 29), (30, 50)] {
            assert_eq!(at(x, y), [0; 3], "{x}, {y}");
        }
        // The window may just have become smaller, or have no room for it.
        watched.seen = area(-10, -10, 500, 500);
        watched.picture = area(-10, -10, 500, 500);
        put_in(&mut window, &watched);
        watched.picture = area(0, 0, 0, 0);
        put_in(&mut window, &watched);
    }
}
