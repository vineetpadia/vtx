//! Filled text: contours with holes, and glyphs cut out of a box.
use super::Pt;
use i_overlay::core::{fill_rule::FillRule, overlay::Overlay, overlay_rule::OverlayRule};
use i_overlay::i_float::int::point::IntPoint;
use std::{convert::TryFrom, f64::consts::TAU, iter::once};

/// Join an outline and its holes into the single doubled-bridge contour that
/// KiCad stores for pours and everything downstream expects.
pub(super) fn fracture(contours: Vec<Vec<Pt>>) -> Option<Vec<Pt>> {
    let mut contours = contours.into_iter();
    let mut path = contours.next()?;
    let mut holes: Vec<_> = contours.filter(|c| c.len() >= 3).collect();
    for hole in &mut holes {
        let first = (0..hole.len()).min_by_key(|&i| hole[i])?;
        hole.rotate_left(first);
    }
    // From left to right, so each can reach the outline or an earlier hole.
    holes.sort_unstable_by_key(|hole| hole[0]);
    path.reserve(holes.iter().map(|h| h.len() + 3).sum());
    if path.capacity().saturating_mul(holes.len()) > 1 << 27 {
        return None; // no text; the search below is quadratic
    }
    for hole in holes {
        let [x, y] = hole[0];
        let mut nearest = None;
        for i in 0..path.len() {
            let (a, b) = (path[i], path[(i + 1) % path.len()]);
            if a[1].min(b[1]) > y || a[1].max(b[1]) < y {
                continue;
            }
            let hit = if a[1] == b[1] {
                if a[0].min(b[0]) > x {
                    continue;
                }
                a[0].max(b[0]).min(x)
            } else {
                let t = (y - a[1]) as f64 / (b[1] - a[1]) as f64;
                a[0] + ((b[0] - a[0]) as f64 * t).round() as i64
            };
            if hit <= x && nearest.is_none_or(|(best, _)| hit > best) {
                nearest = Some((hit, i));
            }
        }
        let (hit, i) = nearest?; // not inside the outline
        let bridge = [hit, y];
        path.splice(
            i + 1..i + 1,
            once(bridge)
                .chain(hole.iter().copied())
                .chain(once([x, y]))
                .chain(once(bridge)),
        );
    }
    Some(path)
}

const PEN: usize = 24; // corners

/// A round pen as a polygon, within 1/200 of its width.
pub(super) fn pen(width: i64) -> [Pt; PEN] {
    let mut out = [[0; 2]; PEN];
    for (i, p) in out.iter_mut().enumerate() {
        let (s, c) = (i as f64 / PEN as f64 * TAU).sin_cos();
        *p = [c, s].map(|v| (v * width as f64 * 0.5).round() as i64);
    }
    out
}

/// The outline of a line drawn with the pen, there and back again. As the pen
/// never turns, this winds around every point it covers at least once, and
/// lines meeting in a glyph share corners instead of crossing at slivers.
pub(super) fn trace(pen: &[Pt; PEN], line: &[Pt]) -> Vec<Pt> {
    const N: i64 = PEN as i64;
    // Per segment, the corner of the pen farthest to the right of it.
    let sides: Vec<i64> = line
        .windows(2)
        .map(|w| {
            let [dx, dy] = [0, 1].map(|j| (w[1][j] - w[0][j]) as f64);
            (dy.atan2(dx) / TAU * PEN as f64).round() as i64 - N / 4
        })
        .collect();
    let mut out = Vec::with_capacity(line.len() * 6 + PEN);
    let mut side = sides.first().copied().unwrap_or(0);
    let mut turn = |[x, y]: Pt, by: i64| {
        for i in 0..=by.abs() {
            let [dx, dy] = pen[(side + i * by.signum()).rem_euclid(N) as usize];
            out.push([x + dx, y + dy]);
        }
        side += by;
    };
    let Some((&end, inner)) = line.split_last() else {
        return Vec::new();
    };
    let corner = |i: usize| (sides[i] - sides[i - 1] + N / 2).rem_euclid(N) - N / 2;
    for i in 1..inner.len() {
        turn(line[i], corner(i));
    }
    turn(end, N / 2);
    for i in (1..inner.len()).rev() {
        turn(line[i], -corner(i));
    }
    if let Some(&start) = inner.first() {
        turn(start, N / 2);
    }
    out
}

/// Twice the signed area.
pub(super) fn area(contour: &[Pt]) -> i128 {
    let Some(&[x, y]) = contour.first() else {
        return 0;
    };
    contour
        .windows(2)
        .map(|w| [w[0][0] - x, w[0][1] - y, w[1][0] - x, w[1][1] - y].map(i128::from))
        .map(|[a, b, c, d]| a * d - b * c)
        .sum()
}

// Positive winding, and 32-bit coordinates about the origin.
fn wound(mut contour: Vec<Pt>, [x, y]: Pt) -> Option<Vec<IntPoint<i32>>> {
    if area(&contour) < 0 {
        contour.reverse();
    }
    let small = |v: i64| i32::try_from(v).ok().filter(|v| v.abs() < 1 << 30);
    contour
        .into_iter()
        .map(|p| Some(IntPoint::new(small(p[0] - x)?, small(p[1] - y)?)))
        .collect()
}

// Glyphs hardly overlap, but a file can hold anything. Don't start on contours
// with millions of crossings: boxes that overlap bound their number.
fn crowded(contours: &[Vec<IntPoint<i32>>]) -> bool {
    let mut edges: Vec<[i32; 4]> = contours
        .iter()
        .flat_map(|c| c.iter().zip(c.iter().cycle().skip(1)))
        .map(|(a, b)| [a.x.min(b.x), a.y.min(b.y), a.x.max(b.x), a.y.max(b.y)])
        .collect();
    let limit = (1024 + edges.len() * 8).min(1 << 19); // usually below 2 each
    let extent = |j: usize| {
        let lo = edges.iter().map(|e| e[j]).min().unwrap_or(0);
        edges.iter().map(|e| e[j + 2]).max().unwrap_or(0) as i64 - lo as i64
    };
    let j = usize::from(extent(1) > extent(0)); // sweep along the text
    edges.sort_unstable_by_key(|e| e[j]);
    let mut active: Vec<[i32; 4]> = Vec::new();
    let (mut work, mut pairs) = (0, 0);
    edges.into_iter().any(|e| {
        active.retain(|a| a[j + 2] >= e[j]);
        work += active.len();
        pairs += active
            .iter()
            .filter(|a| a[1 - j] <= e[3 - j] && a[3 - j] >= e[1 - j])
            .count();
        active.push(e);
        work > 1 << 26 || pairs > limit
    })
}

/// Everything of `plate` not covered by the `ink`.
pub(super) fn cut(plate: Vec<Pt>, ink: Vec<Vec<Pt>>) -> Option<Vec<Vec<Pt>>> {
    // Uniform winding makes the nonzero rule a union of overlapping strokes.
    let origin = *plate.first()?;
    let ink: Option<Vec<_>> = ink.into_iter().map(|c| wound(c, origin)).collect();
    let ink = ink.filter(|ink| !crowded(ink))?;
    let board = |p: IntPoint<i32>| [p.x as i64 + origin[0], p.y as i64 + origin[1]];
    Overlay::with_contours(&[wound(plate, origin)?], &ink)
        .overlay(OverlayRule::Difference, FillRule::NonZero)
        .into_iter()
        .map(|shape| {
            fracture(
                shape
                    .into_iter()
                    .map(|c| c.into_iter().map(board).collect())
                    .collect(),
            )
        })
        .collect()
}
