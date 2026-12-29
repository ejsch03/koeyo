//! From pixels to an outline: along where they're half covered, as exactly as how much each is
//! covered tells it.

use kurbo::{BezPath, Point};

/// How far the outline may be from that, in pixels: what doesn't bend more is one line.
const CLOSE: f64 = 0.2;

/// Nothing leads away from there.
const NOWHERE: u32 = u32::MAX;

/// The outline of what's covered in a picture of `size`, with `origin` as its middle, and up being
/// more instead of less.
pub fn outline(alpha: &[u8], size: (usize, usize), origin: (f64, f64)) -> BezPath {
    // (There's nothing around it, so every line ends where it began.)
    let (width, height) = (size.0 + 2, size.1 + 2);
    let at = |x: usize, y: usize| match (x.wrapping_sub(1), y.wrapping_sub(1)) {
        (x, y) if x < size.0 && y < size.1 => f64::from(alpha[y * size.0 + x]) / 255.0,
        _ => 0.0,
    };
    // A line crosses from each square of four pixels into the next one through a side of it:
    // `next` has through which one it goes on.
    let across = |x: usize, y: usize| 2 * (y * width + x);
    let down = |x: usize, y: usize| 2 * (y * width + x) + 1;
    let mut next = vec![NOWHERE; 2 * width * height];
    for y in 0..height - 1 {
        for x in 0..width - 1 {
            let (top, bottom) = (across(x, y), across(x, y + 1));
            let (left, right) = (down(x, y), down(x + 1, y));
            let corners = [at(x, y), at(x + 1, y), at(x + 1, y + 1), at(x, y + 1)];
            let which = corners
                .into_iter()
                .fold(0, |which, v| which << 1 | u32::from(v >= 0.5));
            // (What's covered is always to the right.)
            let lines: &[(usize, usize)] = match which {
                0b0001 => &[(left, bottom)],
                0b0010 => &[(bottom, right)],
                0b0011 => &[(left, right)],
                0b0100 => &[(right, top)],
                0b0101 => &[(right, top), (left, bottom)],
                0b0110 => &[(bottom, top)],
                0b0111 => &[(left, top)],
                0b1000 => &[(top, left)],
                0b1001 => &[(top, bottom)],
                0b1010 => &[(top, left), (bottom, right)],
                0b1011 => &[(top, right)],
                0b1100 => &[(right, left)],
                0b1101 => &[(right, bottom)],
                0b1110 => &[(bottom, left)],
                _ => &[],
            };
            for (from, to) in lines {
                next[*from] = *to as u32;
            }
        }
    }

    let place = |side: usize| {
        let (x, y) = (side / 2 % width, side / 2 / width);
        let is_down = side % 2 == 1;
        let (a, b) = match is_down {
            true => (at(x, y), at(x, y + 1)),
            false => (at(x, y), at(x + 1, y)),
        };
        let on = ((0.5 - a) / (b - a)).clamp(0.0, 1.0);
        let (x, y) = match is_down {
            true => (x as f64, y as f64 + on),
            false => (x as f64 + on, y as f64),
        };
        // (Pixels are where their middles are, and there's one more around.)
        Point::new(x - 0.5 - origin.0, origin.1 - (y - 0.5))
    };
    let mut path = BezPath::new();
    for start in 0..next.len() {
        let mut points = Vec::new();
        let mut side = start;
        while next[side] != NOWHERE {
            points.push(place(side));
            side = std::mem::replace(&mut next[side], NOWHERE) as usize;
        }
        let points = simpler(&points);
        if points.len() < 3 {
            continue;
        }
        path.move_to(points[0]);
        for point in &points[1..] {
            path.line_to(*point);
        }
        path.close_path();
    }
    path
}

/// A line that ends where it began, without the points that are on the way between others anyway.
fn simpler(points: &[Point]) -> Vec<Point> {
    let Some(first) = points.first() else {
        return Vec::new();
    };
    let far = |i: &usize| points[*i].distance_squared(*first);
    let farthest = (0..points.len()).max_by(|a, b| far(a).total_cmp(&far(b)));
    let farthest = farthest.unwrap_or_default();
    let mut kept = vec![false; points.len()];
    (kept[0], kept[farthest]) = (true, true);
    let mut waiting = vec![(0, farthest), (farthest, points.len())];
    while let Some((from, to)) = waiting.pop() {
        let (a, b) = (points[from], points[to % points.len()]);
        let along = b - a;
        let length = along.hypot().max(1e-9);
        let away = |i: usize| (along.cross(points[i] - a) / length).abs();
        let worst = (from + 1..to).max_by(|a, b| away(*a).total_cmp(&away(*b)));
        if let Some(worst) = worst.filter(|worst| away(*worst) > CLOSE) {
            kept[worst] = true;
            waiting.extend([(from, worst), (worst, to)]);
        }
    }
    let kept = points.iter().zip(kept).filter(|(_, kept)| *kept);
    kept.map(|(point, _)| *point).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use kurbo::Shape;

    /// A picture of so many pixels each way, by how much of each is covered.
    fn drawn(side: usize, covered: impl Fn(f64, f64) -> f64) -> Vec<u8> {
        let middle = |i: usize| i as f64 + 0.5;
        let all = (0..side * side).map(|i| covered(middle(i % side), middle(i / side)));
        all.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
            .collect()
    }

    #[test]
    fn a_circle_stays_one() {
        let around = |x: f64, y: f64| (x - 20.0).hypot(y - 20.0);
        let circle = drawn(40, |x, y| 12.5 - around(x, y));
        let path = outline(&circle, (40, 40), (20.0, 20.0));
        let bounds = path.bounding_box();
        for (is, wanted) in [
            (bounds.x0, -12.0),
            (bounds.y0, -12.0),
            (bounds.x1, 12.0),
            (bounds.y1, 12.0),
        ] {
            assert!((is - wanted).abs() < 0.3, "{bounds:?}");
        }
        let area = path.area().abs();
        assert!((area - std::f64::consts::PI * 144.0).abs() < 12.0, "{area}");
        assert!(path.elements().len() < 50);
    }

    #[test]
    fn holes_are_holes_and_up_is_up() {
        let ring = drawn(40, |x, y| {
            let far = (x - 20.0).hypot(y - 20.0);
            (12.5 - far).min(far - 5.5)
        });
        let path = outline(&ring, (40, 40), (20.0, 20.0));
        let wanted = std::f64::consts::PI * (144.0 - 36.0);
        assert!((path.area().abs() - wanted).abs() < 15.0, "{}", path.area());
        assert_eq!(path.winding(Point::ZERO), 0);
        assert_ne!(path.winding(Point::new(9.0, 0.0)), 0);

        // Something at the top of the picture is above the line that's written on.
        let above = drawn(20, |_, y| if y < 5.0 { 1.0 } else { 0.0 });
        let path = outline(&above, (20, 20), (0.0, 20.0));
        let bounds = path.bounding_box();
        assert!(
            (bounds.y0 - 15.0).abs() < 0.6 && (bounds.y1 - 20.0).abs() < 0.6,
            "{bounds:?}"
        );
    }

    #[test]
    fn nothing_has_no_outline() {
        assert!(
            outline(&[0; 100], (10, 10), (0.0, 0.0))
                .elements()
                .is_empty()
        );
        assert!(outline(&[], (0, 0), (0.0, 0.0)).elements().is_empty());
        let full = outline(&[255; 100], (10, 10), (0.0, 0.0));
        assert!((full.area().abs() - 100.0).abs() < 2.0, "{}", full.area());
    }
}
