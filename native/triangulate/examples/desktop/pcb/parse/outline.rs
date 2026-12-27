//! Filled text: contours with holes, and glyphs cut out of a box.
use super::Pt;
use i_overlay::core::{fill_rule::FillRule, overlay::Overlay, overlay_rule::OverlayRule};
use i_overlay::i_float::int::point::IntPoint;
use std::iter::once;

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

/// Approximate a round-capped stroke to within 1/200 of its width.
pub(super) fn capsule([a, b]: [f64; 2], [c, d]: [f64; 2], width: f64) -> Vec<Pt> {
    const CAP: usize = 12;
    let start = (a - c).atan2(d - b); // a quarter turn before the direction
    (0..2 * CAP + 2)
        .map(|i| {
            let end = i > CAP;
            let turn = (i - end as usize) as f64 / CAP as f64 * std::f64::consts::PI;
            let (s, c0) = (start + turn).sin_cos();
            let [x, y] = if end { [a, b] } else { [c, d] };
            [
                (x + c0 * width * 0.5).round() as i64,
                (y + s * width * 0.5).round() as i64,
            ]
        })
        .collect()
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

fn wound(mut contour: Vec<Pt>) -> Vec<IntPoint<i64>> {
    if area(&contour) < 0 {
        contour.reverse();
    }
    contour
        .into_iter()
        .map(|[x, y]| IntPoint::new(x, y))
        .collect()
}

/// Everything of `plate` not covered by the `ink`.
pub(super) fn cut(plate: Vec<Pt>, ink: Vec<Vec<Pt>>) -> Option<Vec<Vec<Pt>>> {
    // Uniform winding makes the nonzero rule a union of overlapping strokes.
    let ink: Vec<_> = ink.into_iter().map(wound).collect();
    Overlay::with_contours(&[wound(plate)], &ink)
        .overlay(OverlayRule::Difference, FillRule::NonZero)
        .into_iter()
        .map(|shape| {
            fracture(
                shape
                    .into_iter()
                    .map(|c| c.into_iter().map(|p| [p.x, p.y]).collect())
                    .collect(),
            )
        })
        .collect()
}
