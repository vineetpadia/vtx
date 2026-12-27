//! Polygon booleans on the integer grid.
use super::{
    check,
    flat::{area, cross, Contours, P},
    sweep::triangulate,
    AtomicBool,
};
pub use i_overlay::core::overlay_rule::OverlayRule as Rule;
use i_overlay::{
    core::{
        fill_rule::FillRule,
        overlay::{IntOverlayOptions, Overlay, ShapeType},
        solver::Solver,
    },
    i_float::int::point::IntPoint,
};

// Snapping to the grid can leave specks between shapes that nearly touch.
const SPECK: u64 = 500; // 5 square micrometres, in square grid units

// Every outer contour is followed by its own holes.
fn run(parts: [&Contours; 2], rule: Rule, fill: FillRule) -> Contours {
    let options = IntOverlayOptions {
        min_output_area: SPECK,
        ..Default::default()
    };
    let size = parts[0].points.len() + parts[1].points.len();
    let mut overlay = Overlay::<i32>::new_custom(size, options, Solver::AUTO);
    for (part, kind) in parts.iter().zip([ShapeType::Subject, ShapeType::Clip]) {
        for contour in part.iter() {
            overlay.add_path_iter(contour.iter().map(|p| IntPoint::new(p[0], p[1])), kind);
        }
    }
    let mut out = Contours::default();
    for contour in overlay.overlay(rule, fill).iter().flatten() {
        if contour.len() >= 3 {
            out.points
                .extend(contour.iter().map(|p| -> P { [p.x, p.y] }));
            out.ends.push(out.points.len() as u32);
        }
    }
    out
}

// Do the shapes lie many deep? Then nearly every edge crosses every other, and
// the number of pieces explodes. Counts how many bounding boxes share a cell of
// about their own size.
fn dense(contours: &Contours) -> bool {
    if contours.ends.len() < 64 {
        return false;
    }
    let boxes: Vec<[P; 2]> = contours
        .iter()
        .map(|c| {
            c.iter().fold([c[0]; 2], |[lo, hi], p| {
                [
                    [lo[0].min(p[0]), lo[1].min(p[1])],
                    [hi[0].max(p[0]), hi[1].max(p[1])],
                ]
            })
        })
        .collect();
    let mut sizes: Vec<i32> = boxes
        .iter()
        .map(|[lo, hi]| (hi[0] - lo[0]).max(hi[1] - lo[1]))
        .collect();
    let half = sizes.len() / 2;
    let cell = (*sizes.select_nth_unstable(half).1).clamp(8, 1 << 28) * 2;
    let mut cells = Vec::with_capacity(4 * boxes.len());
    for b in &boxes {
        let [lo, hi] = b.map(|p| p.map(|v| v.div_euclid(cell)));
        if (hi[0] - lo[0]) as i64 * (hi[1] - lo[1]) as i64 <= 4 {
            for x in lo[0]..=hi[0] {
                cells.extend((lo[1]..=hi[1]).map(|y| (x as u32 as u64) << 32 | y as u32 as u64));
            }
        }
    }
    cells.sort_unstable();
    let squares: usize = cells
        .chunk_by(|a, b| a == b)
        .map(|c| c.len() * c.len())
        .sum();
    squares > 48 * cells.len()
}

// Unite neighbours in input order first, so that covered edges disappear early.
fn thin(contours: &Contours, cancel: &AtomicBool) -> Result<Contours, String> {
    let none = Contours::default();
    let mut parts = Vec::new();
    let mut part = Contours::default();
    for contour in contours.iter() {
        // A hole means nothing without the contour before it.
        if part.ends.len() >= 16 && area(contour) > 0 {
            parts.push(std::mem::take(&mut part));
        }
        part.points.extend_from_slice(contour);
        part.ends.push(part.points.len() as u32);
    }
    parts.push(part);
    loop {
        let mut united = Vec::new();
        for group in parts.chunks(4) {
            check(cancel)?;
            let mut all = Contours::default();
            group.iter().for_each(|c| all.append(c));
            united.push(run([&all, &none], Rule::Subject, FillRule::NonZero));
        }
        if united.len() == 1 {
            return Ok(united.remove(0));
        }
        parts = united;
    }
}

/// Self-crossing polygons can have parts of negative winding, which would
/// cancel other shapes there. A triangulation with only positive triangles is
/// proof that there are none; otherwise resolve the polygon by itself. Returns
/// whether it was crossing.
pub fn settle(out: &mut Contours, cancel: &AtomicBool) -> Result<bool, String> {
    let from = out
        .ends
        .len()
        .checked_sub(2)
        .map_or(0, |i| out.ends[i] as usize);
    let points = &out.points[from..];
    let end = [points.len() as u32];
    let proper = triangulate(points, &end, cancel)?.is_some_and(|t| {
        t.iter().all(|t| {
            let [a, b, c] = t.map(|i| points[i as usize]);
            cross(a, b, c) >= 0
        })
    });
    if proper {
        return Ok(false);
    }
    let part = Contours {
        points: out.points.split_off(from),
        ends: end.to_vec(),
    };
    out.ends.pop();
    let size = area(&part.points);
    let part = run(
        [&part, &Contours::default()],
        Rule::Subject,
        FillRule::NonZero,
    );
    // Contours may touch themselves, as those with bridged holes do.
    let kept: i128 = part.iter().map(area).sum();
    out.append(&part);
    Ok((kept - size).abs() > size / 10_000 + 1000)
}

/// Every input contour is counterclockwise, so overlaps only add up, or else a
/// hole that directly follows the contour it belongs to.
pub fn boolean(
    subject: &Contours,
    clip: &Contours,
    rule: Rule,
    cancel: &AtomicBool,
) -> Result<Contours, String> {
    check(cancel)?;
    let thinned = |c| dense(c).then(|| thin(c, cancel)).transpose();
    let (a, b) = (thinned(subject)?, thinned(clip)?);
    let parts = [a.as_ref().unwrap_or(subject), b.as_ref().unwrap_or(clip)];
    let out = run(parts, rule, FillRule::NonZero);
    check(cancel)?;
    Ok(out)
}

/// What lies outside a region, out to a margin around both of these.
pub fn outside(region: &Contours, art: &Contours) -> Contours {
    let mut frame = Contours::default();
    if let (Some(a), Some(b)) = (region.bounds(), art.bounds()) {
        let lo = [0, 1].map(|j| a[0][j].min(b[0][j]) - 1000);
        let hi = [0, 1].map(|j| a[1][j].max(b[1][j]) + 1000);
        frame
            .points
            .extend([lo, [hi[0], lo[1]], hi, [lo[0], hi[1]]]);
        frame.ends.push(4);
    }
    run([&frame, region], Rule::Difference, FillRule::NonZero)
}

/// Loops inside loops are holes, loops inside those are material again.
pub fn nested(loops: &Contours) -> Contours {
    run(
        [loops, &Contours::default()],
        Rule::Subject,
        FillRule::EvenOdd,
    )
}
