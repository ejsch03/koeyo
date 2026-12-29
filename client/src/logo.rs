// koeyo's logo: a kitten that's a speech bubble, whose tail is the bubble's. It flies across a
// round square, with a trail behind it. Beside the clock, there's only the kitten. The same as
// `website/icon.svg`. The app draws it for its window and the tray; the build draws it for the
// icon that Windows shows for the program. (So the build includes this file, and it has no
// inner doc comments.)

type Point = (f32, f32);
type Color = [f32; 3];

// The colors: from the top of the square to its bottom, then what's on it.
const TOP: Color = [142.0, 156.0, 255.0];
const BOTTOM: Color = [111.0, 124.0, 246.0];
const FUR: Color = [255.0, 253.0, 250.0];
const PATCH: Color = [122.0, 135.0, 250.0];
const PINK: Color = [255.0, 158.0, 190.0];
const INK: Color = [29.0, 31.0, 43.0];

// The shapes, in a square of 32: where each begins, then its curves, as an SVG has them (two
// points that pull at a curve, then its end).

/// The kitten, from its left side over the ears to the tail.
#[rustfmt::skip]
const KITTEN: &[Point] = &[
    (3.0, 17.5),
    (3.0, 13.5), (3.2, 8.8), (4.1, 5.0),
    (4.6, 3.0), (6.4, 2.6), (7.8, 3.7),
    (9.6, 5.1), (11.0, 6.5), (12.2, 7.8),
    (14.6, 7.3), (17.4, 7.3), (19.8, 7.8),
    (21.0, 6.5), (22.4, 5.1), (24.2, 3.7),
    (25.6, 2.6), (27.4, 3.0), (27.9, 5.0),
    (28.8, 8.8), (29.0, 13.5), (29.0, 17.5),
    (29.0, 24.2), (24.2, 27.4), (16.0, 27.4),
    (14.3, 27.4), (12.7, 27.3), (11.3, 27.0),
    (9.8, 28.7), (7.8, 30.0), (5.6, 30.4),
    (4.7, 30.5), (4.4, 29.8), (4.9, 29.2),
    (6.0, 27.9), (6.4, 26.6), (6.3, 25.1),
    (4.1, 23.3), (3.0, 20.8), (3.0, 17.5),
];

/// Where its fur has another color: around one ear. (Only what's on the kitten shows.)
#[rustfmt::skip]
const AROUND_EAR: &[Point] = &[
    (18.4, 3.0),
    (18.2, 8.5), (18.4, 12.5), (21.6, 13.4),
    (25.4, 14.3), (28.0, 13.0), (31.0, 12.0),
    (32.0, 8.0), (31.0, 1.0), (27.0, 0.0),
    (20.0, 0.0), (18.0, 0.0), (18.4, 3.0),
];

/// The inside of the left ear. The right one's is the same, the other way around.
#[rustfmt::skip]
const EAR: &[Point] = &[
    (5.6, 9.6),
    (5.6, 8.2), (5.8, 7.0), (6.1, 5.9),
    (6.3, 5.3), (6.8, 5.2), (7.3, 5.6),
    (8.4, 6.5), (9.4, 7.5), (10.2, 8.4),
    (8.5, 8.8), (6.9, 9.2), (5.6, 9.6),
];

#[rustfmt::skip]
const MOUTH: &[Point] = &[
    (13.5, 20.4),
    (13.7, 22.2), (15.8, 22.2), (16.0, 20.6),
    (16.2, 22.2), (18.3, 22.2), (18.5, 20.4),
];

/// The first stripe of the trail.
#[rustfmt::skip]
const STRIPE: &[Point] = &[
    (-1.0, 10.4),
    (1.0, 9.0), (3.0, 9.0), (5.0, 10.4),
    (7.0, 11.8), (9.0, 11.8), (11.0, 10.4),
    (11.0, 11.4), (11.0, 12.4), (11.0, 13.4),
    (9.0, 14.8), (7.0, 14.8), (5.0, 13.4),
    (3.0, 12.0), (1.0, 12.0), (-1.0, 13.4),
    (-1.0, 12.4), (-1.0, 11.4), (-1.0, 10.4),
];

/// All of them, to compare them with the SVG's.
#[cfg(test)]
pub const SHAPES: [&[Point]; 5] = [KITTEN, AROUND_EAR, EAR, MOUTH, STRIPE];

/// How far below the one before each stripe is, and how much of them shows.
const STRIPE_STEP: f32 = 4.0;
const STRIPES: [f32; 3] = [0.6, 0.42, 0.26];

/// The line around the kitten, outside of it: it's seen on a light taskbar, too, like that.
const LINE: f32 = 1.2;

/// How large the kitten is on the square, and where its top left is.
const SCALE: f32 = 0.76;
const PLACE: Point = (5.44, 3.58);

/// How large the logo's middle is where it fills all of the square.
#[allow(dead_code)]
const ROOM: f32 = 0.8;

/// The logo, `size` pixels wide and high: red, green, blue and alpha, row after row.
pub fn draw(size: u32) -> Vec<[u8; 4]> {
    let scale = size as f32 / 32.0;
    let on = colors(scale);
    pixels(size, |p| (on(p), inside(round_square(p), scale)))
}

/// The logo on all of the square, with room around the kitten: phones cut a circle out of it, or
/// whatever else their icons look like. (That's made while koeyo is built.)
#[allow(dead_code)]
pub fn draw_full(size: u32) -> Vec<[u8; 4]> {
    let on = colors(size as f32 / 32.0 * ROOM);
    let from_middle = |v: f32| (v - 16.0) / ROOM + 16.0;
    pixels(size, |p| (on((from_middle(p.0), from_middle(p.1))), 1.0))
}

/// The logo's color at each place, with so many pixels to each of the 32.
fn colors(scale: f32) -> impl Fn(Point) -> Color {
    let (kitten, stripe) = (Kitten::new(), flat(STRIPE));
    move |p| {
        let mut color = mix(TOP, BOTTOM, (p.1 / 32.0).clamp(0.0, 1.0));
        for (i, shows) in STRIPES.into_iter().enumerate() {
            let p = (p.0, p.1 - STRIPE_STEP * i as f32);
            color = mix(color, FUR, inside(shape(p, &stripe), scale) * shows);
        }
        let on_it = ((p.0 - PLACE.0) / SCALE, (p.1 - PLACE.1) / SCALE);
        let (fur, alpha) = kitten.at(on_it, scale * SCALE);
        mix(color, fur, alpha)
    }
}

/// Only the kitten, as large as fits: for beside the clock.
#[cfg_attr(target_arch = "wasm32", expect(dead_code))]
pub fn draw_kitten(size: u32) -> Vec<[u8; 4]> {
    let kitten = Kitten::new();
    pixels(size, |p| kitten.at(p, size as f32 / 32.0))
}

/// Pixels of a color and an alpha for each place in the square of 32.
fn pixels(size: u32, at: impl Fn(Point) -> (Color, f32)) -> Vec<[u8; 4]> {
    let place = |i: u32| (i as f32 + 0.5) * 32.0 / size as f32;
    let pixel = |i: u32| {
        let (color, alpha) = at((place(i % size), place(i / size)));
        let [r, g, b] = color.map(|c| c.round() as u8);
        [r, g, b, (alpha * 255.0).round() as u8]
    };
    (0..size * size).map(pixel).collect()
}

struct Kitten {
    outline: Vec<Point>,
    around_ear: Vec<Point>,
    ear: Vec<Point>,
    mouth: Vec<Point>,
}

impl Kitten {
    fn new() -> Self {
        Self {
            outline: flat(KITTEN),
            around_ear: flat(AROUND_EAR),
            ear: flat(EAR),
            mouth: flat(MOUTH),
        }
    }

    /// Its color here, and how much of it there is, with so many pixels to each of the 32.
    fn at(&self, p: Point, scale: f32) -> (Color, f32) {
        let away = shape(p, &self.outline);
        let alpha = inside(away - LINE, scale);
        let fur = inside(away, scale);
        if fur == 0.0 {
            return (INK, alpha);
        }
        // What it has on both sides is drawn for the left one.
        let left = (16.0 - (p.0 - 16.0).abs(), p.1);
        let mut color = mix(FUR, PATCH, inside(shape(p, &self.around_ear), scale));
        let cheek = ellipse(left, (6.6, 21.6), (1.9, 1.25));
        color = mix(
            color,
            PINK,
            inside(shape(left, &self.ear).min(cheek), scale),
        );
        let eye = ellipse(left, (10.2, 17.6), (2.15, 2.6));
        let mouth = line(p, &self.mouth) - 0.55;
        color = mix(color, INK, inside(eye.min(mouth), scale));
        // (The light comes from the left in both eyes. In tiny ones, it would only make them gray.)
        if scale > 0.9 {
            let right = (p.0 - 11.6, p.1);
            for p in [p, right] {
                let light = ellipse(p, (9.6, 16.6), (0.85, 0.85));
                let glint = ellipse(p, (10.9, 18.8), (0.4, 0.4));
                color = mix(color, FUR, inside(light.min(glint), scale));
            }
        }
        (mix(INK, color, fur), alpha)
    }
}

fn mix(a: Color, b: Color, t: f32) -> Color {
    [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t)
}

/// How much of a pixel is inside of a shape whose edge is this far away.
fn inside(away: f32, scale: f32) -> f32 {
    (0.5 - away * scale).clamp(0.0, 1.0)
}

/// Curves, as short straight lines.
fn flat(curves: &[Point]) -> Vec<Point> {
    const STEPS: u8 = 10;
    let mut points = vec![curves[0]];
    for curve in curves[1..].as_chunks::<3>().0 {
        let from = points[points.len() - 1];
        points.extend((1..=STEPS).map(|step| {
            let t = f32::from(step) / f32::from(STEPS);
            let rest = 1.0 - t;
            let on = |of: fn(Point) -> f32| {
                rest * rest * (rest * of(from) + 3.0 * t * of(curve[0]))
                    + t * t * (3.0 * rest * of(curve[1]) + t * of(curve[2]))
            };
            (on(|p| p.0), on(|p| p.1))
        }));
    }
    points
}

// How far a point is outside of each shape: less than 0 inside of it.

fn round_square((x, y): Point) -> f32 {
    const CORNER: f32 = 9.0;
    let over = |v: f32| (v - 16.0).abs() - 16.0 + CORNER;
    let (dx, dy) = (over(x), over(y));
    dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - CORNER
}

fn ellipse((x, y): Point, (cx, cy): Point, (rx, ry): Point) -> f32 {
    (((x - cx) / rx).hypot((y - cy) / ry) - 1.0) * rx.min(ry)
}

/// What's within these lines, which end where they begin.
fn shape(p: Point, lines: &[Point]) -> f32 {
    // From inside, there's an odd number of them to the right.
    let crossed = lines.windows(2).filter(|ends| {
        let (a, b) = (ends[0], ends[1]);
        (a.1 > p.1) != (b.1 > p.1) && p.0 < a.0 + (b.0 - a.0) * (p.1 - a.1) / (b.1 - a.1)
    });
    match crossed.count() % 2 {
        0 => line(p, lines),
        _ => -line(p, lines),
    }
}

/// These lines themselves.
fn line((x, y): Point, lines: &[Point]) -> f32 {
    let away = lines.windows(2).map(|ends| {
        let ((ax, ay), (bx, by)) = (ends[0], ends[1]);
        let (dx, dy) = (bx - ax, by - ay);
        let long = (dx * dx + dy * dy).max(f32::EPSILON);
        let along = (((x - ax) * dx + (y - ay) * dy) / long).clamp(0.0, 1.0);
        let (dx, dy) = (x - ax - dx * along, y - ay - dy * along);
        dx * dx + dy * dy
    });
    away.fold(f32::MAX, f32::min).sqrt()
}
