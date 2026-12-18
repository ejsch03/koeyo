// koeyo's logo: a speech bubble with a small face, on a round square. The same as
// `website/icon.svg`. The app draws it for its window and the tray; the build draws it for the
// icon that Windows shows for the program. (So the build includes this file, and it has no
// inner doc comments.)

// The colors: from the top of the square to its bottom, then what's on it.
const TOP: [f32; 3] = [142.0, 156.0, 255.0];
const BOTTOM: [f32; 3] = [111.0, 124.0, 246.0];
const BUBBLE: [f32; 3] = [255.0, 255.0, 255.0];
const FACE: [f32; 3] = [29.0, 31.0, 43.0];
const CHEEKS: [f32; 3] = [255.0, 174.0, 201.0];

/// The logo, `size` pixels wide and high: red, green, blue and alpha, row after row.
pub fn draw(size: u32) -> Vec<[u8; 4]> {
    // Everything is where it is in a square of 32, as in the SVG.
    let scale = size as f32 / 32.0;
    // How much of a pixel is inside of a shape whose edge is this far away.
    let inside = |away: f32| (0.5 - away * scale).clamp(0.0, 1.0);
    let mix = |a: [f32; 3], b: [f32; 3], t: f32| [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t);
    let pixel = |i: u32| {
        let at = |i: u32| (i as f32 + 0.5) / scale;
        let p = (at(i % size), at(i / size));
        let bubble = capsule(p, (14.0, 15.0), (18.0, 15.0), 8.0);
        let tail = triangle(p, (9.6, 20.0), (14.0, 22.6), (8.2, 26.4)) - 0.4;
        let bubble = smooth_min(bubble, tail, 1.0);
        let eyes = circle(p, (12.4, 14.2), 1.8).min(circle(p, (19.6, 14.2), 1.8));
        let smile = arc(p, (16.0, 15.4), 2.5, 0.8);
        let cheeks = ellipse(p, (9.9, 17.6), (1.6, 1.0)).min(ellipse(p, (22.1, 17.6), (1.6, 1.0)));
        let mut color = mix(TOP, BOTTOM, p.1 / 32.0);
        color = mix(color, BUBBLE, inside(bubble));
        color = mix(color, CHEEKS, inside(cheeks) * 0.9);
        color = mix(color, FACE, inside(eyes).max(inside(smile)));
        let [r, g, b] = color.map(|c| c.round() as u8);
        [r, g, b, (inside(round_square(p)) * 255.0).round() as u8]
    };
    (0..size * size).map(pixel).collect()
}

// How far a point is outside of each shape: less than 0 inside of it.

fn round_square((x, y): (f32, f32)) -> f32 {
    const CORNER: f32 = 9.0;
    let over = |v: f32| (v - 16.0).abs() - 16.0 + CORNER;
    let (dx, dy) = (over(x), over(y));
    dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - CORNER
}

fn circle((x, y): (f32, f32), (cx, cy): (f32, f32), r: f32) -> f32 {
    (x - cx).hypot(y - cy) - r
}

fn ellipse((x, y): (f32, f32), (cx, cy): (f32, f32), (rx, ry): (f32, f32)) -> f32 {
    (((x - cx) / rx).hypot((y - cy) / ry) - 1.0) * rx.min(ry)
}

/// Round at both ends, `r` around the line from `a` to `b`.
fn capsule((x, y): (f32, f32), (ax, ay): (f32, f32), (bx, by): (f32, f32), r: f32) -> f32 {
    let (dx, dy) = (bx - ax, by - ay);
    let along = (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
    (x - ax - dx * along).hypot(y - ay - dy * along) - r
}

fn triangle(p: (f32, f32), a: (f32, f32), b: (f32, f32), c: (f32, f32)) -> f32 {
    let sub = |u: (f32, f32), v: (f32, f32)| (u.0 - v.0, u.1 - v.1);
    let dot = |u: (f32, f32), v: (f32, f32)| u.0 * v.0 + u.1 * v.1;
    let cross = |u: (f32, f32), v: (f32, f32)| u.0 * v.1 - u.1 * v.0;
    let sides = [(a, sub(b, a)), (b, sub(c, b)), (c, sub(a, c))];
    // Which way around it goes, for which side is inside.
    let turn = cross(sides[0].1, sides[2].1).signum();
    let (mut near, mut outside) = (f32::MAX, false);
    for (from, side) in sides {
        let to = sub(p, from);
        let along = (dot(to, side) / dot(side, side)).clamp(0.0, 1.0);
        let off = sub(to, (side.0 * along, side.1 * along));
        near = near.min(dot(off, off));
        outside |= turn * cross(to, side) < 0.0;
    }
    match outside {
        true => near.sqrt(),
        false => -near.sqrt(),
    }
}

/// The lower part of a circle, from one side to the other, `half` as thick on either side of it.
fn arc((x, y): (f32, f32), (cx, cy): (f32, f32), r: f32, half: f32) -> f32 {
    // (Down is where y grows, so the angles that go down are positive.)
    const FROM: f32 = 0.52;
    const TO: f32 = 2.62;
    let (dx, dy) = (x - cx, y - cy);
    let away = match (FROM..=TO).contains(&dy.atan2(dx)) {
        true => (dx.hypot(dy) - r).abs(),
        false => {
            let end = |angle: f32| (dx - r * angle.cos()).hypot(dy - r * angle.sin());
            end(FROM).min(end(TO))
        }
    };
    away - half
}

/// Where two shapes meet is rounded, by about `k`.
fn smooth_min(a: f32, b: f32, k: f32) -> f32 {
    let h = (0.5 + 0.5 * (b - a) / k).clamp(0.0, 1.0);
    b + (a - b) * h - k * h * (1.0 - h)
}
