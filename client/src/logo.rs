// koeyo's logo: a kitten that floats, curled up into a ball, on a round square. Beside the clock,
// there's only the kitten. The same as `website/icon.svg`. The app draws it for its window and the
// tray; the build draws it for the icon that Windows shows for the program. (So the build includes
// this file, and it has no inner doc comments.)

type Point = (f32, f32);
type Color = [f32; 3];

// The colors: from the top of the square to its bottom (halfway, that's Discord's #5865f2), then
// the shadow's, and those of the kitten.
const TOP: Color = [102.0, 115.0, 250.0];
const BOTTOM: Color = [74.0, 87.0, 234.0];
const UNDER: Color = [57.0, 67.0, 196.0];
const WHITE: Color = [255.0, 255.0, 255.0];
const SHADE: Color = [208.0, 212.0, 255.0];
const DARK: Color = [30.0, 36.0, 120.0];
const IRIS: Color = [163.0, 171.0, 255.0];

// The shapes, in a square of 32: where each begins, then its curves, as an SVG has them (two
// points that pull at a curve, then its end).

/// Its head, from the left side over the ears.
#[rustfmt::skip]
const HEAD: &[Point] = &[
    (4.3, 15.7),
    (3.9, 14.0), (4.1, 12.4), (4.7, 10.9),
    (3.5, 9.4), (2.7, 7.7), (2.4, 6.2),
    (2.2, 5.2), (3.1, 4.6), (4.1, 4.8),
    (5.7, 5.3), (7.2, 5.9), (8.5, 6.8),
    (10.8, 5.1), (13.6, 4.5), (16.4, 5.2),
    (17.2, 3.8), (18.3, 2.6), (19.6, 1.5),
    (20.4, 0.9), (21.5, 1.0), (21.7, 2.1),
    (22.0, 3.6), (21.9, 5.5), (21.6, 7.3),
    (22.7, 8.4), (23.5, 9.8), (23.8, 11.5),
    (24.7, 15.5), (20.5, 21.3), (15.9, 22.3),
    (11.3, 23.2), (5.1, 19.6), (4.3, 15.7),
];

/// Its back, which goes around from behind the head.
#[rustfmt::skip]
const BACK: &[Point] = &[
    (19.6, 9.0),
    (26.0, 9.4), (30.0, 14.2), (29.6, 20.0),
    (29.2, 26.1), (23.9, 30.1), (17.7, 29.6),
    (13.3, 29.2), (11.0, 26.3), (11.6, 21.9),
    (11.8, 17.1), (14.8, 12.3), (19.6, 9.0),
];

/// Its tail, only a line, and how thick that is to each side.
#[rustfmt::skip]
const TAIL: &[Point] = &[
    (16.8, 29.0),
    (12.4, 30.7), (7.0, 29.9), (5.6, 26.1),
];
const THICK: f32 = 1.0;

/// All of them, to compare them with the SVG's.
#[cfg(test)]
pub const SHAPES: [&[Point]; 3] = [HEAD, BACK, TAIL];

/// An ellipse: its middle, how far it goes from there to the side and up, and by how many degrees
/// it's turned, clockwise.
type Oval = (Point, Point, f32);

/// The end of its tail, and the foot that it has under its chin.
pub const TIP: Oval = ((5.3, 24.4), (1.7, 2.4), -14.0);
pub const FOOT: Oval = ((13.5, 25.7), (4.0, 2.0), 22.0);

/// Its shadow, far below it, on the square.
pub const SHADOW: Oval = ((16.5, 28.3), (6.0, 0.8), 0.0);

// Its face, as it sees it: from between its eyes, upright.

/// The insides of its ears.
#[rustfmt::skip]
const LEFT_EAR: &[Point] = &[
    (-7.55, -4.12),
    (-8.01, -5.09), (-8.24, -6.12), (-8.21, -6.98),
    (-8.19, -7.55), (-7.63, -7.76), (-7.11, -7.53),
    (-6.3, -7.05), (-5.55, -6.54), (-4.96, -5.88),
    (-5.82, -5.3), (-6.69, -4.71), (-7.55, -4.12),
];
#[rustfmt::skip]
const RIGHT_EAR: &[Point] = &[
    (6.07, -5.64),
    (6.69, -6.3), (7.44, -6.82), (8.29, -7.25),
    (8.8, -7.48), (9.38, -7.29), (9.36, -6.66),
    (9.33, -5.81), (9.04, -4.78), (8.65, -3.84),
    (7.79, -4.44), (6.93, -5.04), (6.07, -5.64),
];
/// Its eyes, which droop and squint, this one more: a fold above, a bag below, the eye itself, its
/// pupil, the light in it, and its lid.
#[rustfmt::skip]
const LEFT_FOLD: &[Point] = &[
    (-7.17, -0.48),
    (-6.54, -1.29), (-3.81, -1.92), (-2.88, -1.47),
];
#[rustfmt::skip]
const LEFT_BAG: &[Point] = &[
    (-6.01, 1.44),
    (-5.16, 1.55), (-3.8, 1.24), (-3.08, 0.76),
];
#[rustfmt::skip]
const LEFT_EYE: &[Point] = &[
    (-7.38, 0.6),
    (-7.45, 0.3), (-6.34, -0.21), (-4.92, -0.54),
    (-3.51, -0.86), (-2.29, -0.89), (-2.22, -0.6),
    (-2.16, -0.34), (-3.28, 0.14), (-4.69, 0.47),
    (-6.1, 0.79), (-7.32, 0.85), (-7.38, 0.6),
];
#[rustfmt::skip]
const LEFT_PUPIL: &[Point] = &[
    (-4.26, -0.12),
    (-4.26, -0.12), (-4.26, -0.12), (-4.26, -0.12),
];
#[rustfmt::skip]
const LEFT_GLINT: &[Point] = &[
    (-4.72, -0.31),
    (-4.72, -0.31), (-4.72, -0.31), (-4.72, -0.31),
];
#[rustfmt::skip]
const LEFT_LID: &[Point] = &[
    (-7.38, 0.6),
    (-7.45, 0.3), (-6.34, -0.21), (-4.92, -0.54),
    (-3.51, -0.86), (-2.29, -0.89), (-2.22, -0.6),
];
/// The same, with the brow up.
#[rustfmt::skip]
const RIGHT_FOLD: &[Point] = &[
    (7.44, -1.67),
    (6.74, -2.19), (4.01, -2.82), (3.02, -2.07),
];
#[rustfmt::skip]
const RIGHT_BAG: &[Point] = &[
    (5.98, 1.54),
    (5.14, 1.65), (3.77, 1.33), (3.06, 0.86),
];
#[rustfmt::skip]
const RIGHT_EYE: &[Point] = &[
    (7.38, 0.6),
    (7.47, 0.21), (6.37, -0.38), (4.96, -0.7),
    (3.55, -1.03), (2.31, -0.98), (2.22, -0.6),
    (2.15, -0.29), (3.26, 0.24), (4.67, 0.57),
    (6.08, 0.89), (7.31, 0.91), (7.38, 0.6),
];
#[rustfmt::skip]
const RIGHT_PUPIL: &[Point] = &[
    (4.31, -0.11),
    (4.31, -0.11), (4.31, -0.11), (4.31, -0.11),
];
#[rustfmt::skip]
const RIGHT_GLINT: &[Point] = &[
    (3.99, -0.48),
    (3.99, -0.48), (3.99, -0.48), (3.99, -0.48),
];
#[rustfmt::skip]
const RIGHT_LID: &[Point] = &[
    (7.38, 0.6),
    (7.47, 0.21), (6.37, -0.38), (4.96, -0.7),
    (3.55, -1.03), (2.31, -0.98), (2.22, -0.6),
];
/// Its whiskers. (What is on both sides is drawn for the left one.)
#[rustfmt::skip]
const WHISKER: &[Point] = &[
    (-6.1, 4.2),
    (-6.9, 4.0), (-7.7, 3.9), (-8.5, 3.9),
];
#[rustfmt::skip]
const LOWER_WHISKER: &[Point] = &[
    (-5.9, 5.3),
    (-6.6, 5.4), (-7.3, 5.6), (-8.0, 5.8),
];
/// Its nose, with a little light on it, and its crooked grin.
#[rustfmt::skip]
const NOSE: &[Point] = &[
    (-2.22, 5.0),
    (-2.22, 4.52), (-1.5, 4.48), (-0.8, 4.48),
    (-0.1, 4.48), (0.62, 4.52), (0.62, 5.0),
    (0.62, 5.5), (-0.25, 6.05), (-0.8, 6.05),
    (-1.35, 6.05), (-2.22, 5.5), (-2.22, 5.0),
];
#[rustfmt::skip]
const SHINE: &[Point] = &[
    (-1.6, 4.86),
    (-1.4, 4.82), (-1.2, 4.8), (-1.0, 4.8),
];
#[rustfmt::skip]
const LIP: &[Point] = &[
    (-0.8, 5.9),
    (-0.8, 6.2), (-0.8, 6.5), (-0.8, 6.75),
];
#[rustfmt::skip]
const GRIN: &[Point] = &[
    (-2.4, 6.6),
    (-2.2, 7.4), (-1.1, 7.5), (-0.8, 6.75),
    (-0.4, 7.8), (1.9, 7.9), (2.9, 6.0),
];
#[rustfmt::skip]
const DIMPLE: &[Point] = &[
    (2.45, 5.75),
    (2.85, 5.7), (3.25, 5.85), (3.45, 6.2),
];
/// Small icons have only so much of it, and thicker.
#[rustfmt::skip]
const SMALL_LEFT_EYE: &[Point] = &[
    (-6.35, 0.46),
    (-5.3, -0.1), (-4.2, -0.35), (-3.2, -0.3),
];
#[rustfmt::skip]
const SMALL_RIGHT_EYE: &[Point] = &[
    (6.35, 0.46),
    (5.3, -0.1), (4.2, -0.35), (3.2, -0.3),
];
#[rustfmt::skip]
const SMALL_NOSE: &[Point] = &[
    (-1.2, 5.2),
    (-1.0, 5.3), (-0.6, 5.3), (-0.4, 5.2),
];
#[rustfmt::skip]
const SMALL_GRIN: &[Point] = &[
    (-0.8, 6.7),
    (0.2, 7.6), (1.9, 7.4), (2.8, 6.0),
];

/// Curves on its face, how thick a line they are (or 0, if they're filled), its color, and whether
/// there's the same on the right side, the other way around.
type Mark = (&'static [Point], f32, Color, bool);

/// The whole face, one above the other.
#[rustfmt::skip]
pub const FACE: &[Mark] = &[
    (LEFT_EAR, 0.0, SHADE, false),
    (RIGHT_EAR, 0.0, SHADE, false),
    (LEFT_FOLD, 0.34, IRIS, false),
    (LEFT_BAG, 0.28, SHADE, false),
    (LEFT_EYE, 0.0, IRIS, false),
    (LEFT_PUPIL, 0.84, DARK, false),
    (LEFT_GLINT, 0.4, WHITE, false),
    (LEFT_EYE, 0.36, DARK, false),
    (LEFT_LID, 0.6, DARK, false),
    (RIGHT_FOLD, 0.34, IRIS, false),
    (RIGHT_BAG, 0.28, SHADE, false),
    (RIGHT_EYE, 0.0, IRIS, false),
    (RIGHT_PUPIL, 0.96, DARK, false),
    (RIGHT_GLINT, 0.4, WHITE, false),
    (RIGHT_EYE, 0.36, DARK, false),
    (RIGHT_LID, 0.6, DARK, false),
    (WHISKER, 0.34, IRIS, true),
    (LOWER_WHISKER, 0.34, IRIS, true),
    (NOSE, 0.0, DARK, false),
    (SHINE, 0.26, IRIS, false),
    (LIP, 0.42, DARK, false),
    (GRIN, 0.42, DARK, false),
    (DIMPLE, 0.34, DARK, false),
];

/// The face of small icons: the lines of the whole one would be thinner than their pixels.
#[rustfmt::skip]
pub const SMALL_FACE: &[Mark] = &[
    (SMALL_LEFT_EYE, 2.1, DARK, false),
    (SMALL_RIGHT_EYE, 2.6, DARK, false),
    (SMALL_NOSE, 1.9, DARK, false),
    (SMALL_GRIN, 0.85, DARK, false),
];

/// With fewer pixels than that to each of the 32, it's the small one.
const SMALL: f32 = 1.1;

/// Where between its eyes is, and by how many degrees the face is turned.
const BETWEEN: Point = (13.2, 11.7);
const TURNED: f32 = -13.0;

/// The line around the kitten beside the clock, outside of it: it's seen on a light taskbar, too,
/// like that.
const LINE: f32 = 1.1;

/// How large the kitten is on the square, and where its top left is.
const SCALE: f32 = 0.74;
const PLACE: Point = (4.16, 3.18);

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
    let kitten = Kitten::new(scale * SCALE);
    move |p| {
        let square = mix(TOP, BOTTOM, (p.1 / 32.0).clamp(0.0, 1.0));
        let square = mix(square, UNDER, inside(oval(p, SHADOW), scale));
        let on_it = ((p.0 - PLACE.0) / SCALE, (p.1 - PLACE.1) / SCALE);
        let (color, away) = kitten.at(on_it, scale * SCALE);
        mix(square, color, inside(away, scale * SCALE))
    }
}

/// Only the kitten, as large as fits: for beside the clock.
#[cfg_attr(target_arch = "wasm32", expect(dead_code))]
pub fn draw_kitten(size: u32) -> Vec<[u8; 4]> {
    let scale = size as f32 / 32.0;
    let kitten = Kitten::new(scale);
    pixels(size, |p| {
        let (color, away) = kitten.at(p, scale);
        let color = mix(DARK, color, inside(away, scale));
        (color, inside(away - LINE, scale))
    })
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
    head: Vec<Point>,
    back: Vec<Point>,
    tail: Vec<Point>,
    face: Vec<(Vec<Point>, Mark)>,
}

impl Kitten {
    /// With so many pixels to each of the 32.
    fn new(scale: f32) -> Self {
        let face = if scale < SMALL { SMALL_FACE } else { FACE };
        Self {
            head: flat(HEAD),
            back: flat(BACK),
            tail: flat(TAIL),
            face: face.iter().map(|mark| (flat(mark.0), *mark)).collect(),
        }
    }

    /// Its color here, and how far outside of it that is, with so many pixels to each of the 32.
    fn at(&self, p: Point, scale: f32) -> (Color, f32) {
        let tail = (line(p, &self.tail) - THICK).min(oval(p, TIP));
        let behind = shape(p, &self.back).min(tail);
        let front = shape(p, &self.head).min(oval(p, FOOT));
        let mut color = mix(SHADE, WHITE, inside(front, scale));
        let on_face = turned((p.0 - BETWEEN.0, p.1 - BETWEEN.1), TURNED);
        for (lines, (_, thick, mark, both)) in &self.face {
            let p = match both {
                true => (-on_face.0.abs(), on_face.1),
                false => on_face,
            };
            let away = match *thick {
                0.0 => shape(p, lines),
                thick => line(p, lines) - thick / 2.0,
            };
            color = mix(color, *mark, inside(away, scale));
        }
        (color, front.min(behind))
    }
}

fn mix(a: Color, b: Color, t: f32) -> Color {
    [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t)
}

/// Where a point is for what's turned by so many degrees, clockwise.
fn turned((x, y): Point, degrees: f32) -> Point {
    let (sin, cos) = degrees.to_radians().sin_cos();
    (x * cos + y * sin, y * cos - x * sin)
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

fn oval((x, y): Point, ((cx, cy), (rx, ry), degrees): Oval) -> f32 {
    let (x, y) = turned((x - cx, y - cy), degrees);
    ((x / rx).hypot(y / ry) - 1.0) * rx.min(ry)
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
