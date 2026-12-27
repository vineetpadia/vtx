//! Drills: which layers they pass, the tubes that line them, and the substrate
//! they leave.
use super::{
    super::{Board, Kind, Pt},
    check,
    flat::{Builder, Contours, GRID, P},
    mesh::{caps, Face, Frame},
    region::{boolean, Rule},
    AtomicBool, Mesh, Stack,
};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Hole {
    pub a: Pt,
    pub b: Pt,
    pub diameter: i64,
    pub plated: bool,
    /// First and last copper layer, in stack order.
    pub span: [usize; 2],
}

/// How far a hole reaches. Blind holes stop on the copper they connect to, so
/// stacked vias meet without overlapping; buried ones pass both of theirs.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Reach {
    Through,
    Top,
    Bottom,
    Buried,
}

impl Hole {
    pub fn reach(&self, last: usize) -> Reach {
        match self.span {
            [0, b] if b >= last => Reach::Through,
            [0, _] => Reach::Top,
            [_, b] if b >= last => Reach::Bottom,
            _ => Reach::Buried,
        }
    }
    pub fn cuts(&self, copper: usize, last: usize) -> bool {
        let [a, b] = self.span;
        match self.reach(last) {
            Reach::Through => true,
            Reach::Top => copper < b,
            Reach::Bottom => copper > a,
            Reach::Buried => (a..=b).contains(&copper),
        }
    }
    // Lower and upper end in mm.
    fn z(&self, stack: &Stack) -> [f64; 2] {
        let [a, b] = self.span;
        let last = stack.copper.len() - 1;
        let [a, b] = [a.min(last), b.min(last)].map(|i| stack.copper[i]);
        match self.reach(last) {
            Reach::Top => [b[1], a[1]],
            Reach::Bottom => [b[0], a[0]],
            _ => [b[0], a[1]],
        }
    }
    fn draw(&self, pen: &mut Builder, inset: i64) -> usize {
        let start = pen.out.points.len();
        // The same number of chords inside and out, so that a tube is a strip.
        let mut outer = Builder::new(pen.origin);
        outer.capsule(self.a, self.b, self.diameter);
        if inset > 0 {
            let k = 1. - 2. * inset as f64 / self.diameter as f64;
            let [a, b] = [self.a, self.b].map(|p| pen.local(p));
            for p in &outer.out.points {
                let p = p.map(f64::from);
                // Shrink towards the axis between the two centers.
                let (u, v) = (b[0] - a[0], b[1] - a[1]);
                let l = u * u + v * v;
                let t = if l < 0.25 {
                    0.
                } else {
                    (((p[0] - a[0]) * u + (p[1] - a[1]) * v) / l).clamp(0., 1.)
                };
                let c = [a[0] + t * u, a[1] + t * v];
                pen.put([0, 1].map(|j| c[j] + (p[j] - c[j]) * k));
            }
            pen.out.ends.push(pen.out.points.len() as u32);
        } else {
            pen.out.append(&outer.out);
        }
        pen.out.points.len() - start
    }
}

pub fn collect(board: &Board, stack: &Stack, cancel: &AtomicBool) -> Result<Vec<Hole>, String> {
    let last = stack.copper.len() - 1;
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for object in &board.objects {
        check(cancel)?;
        let (Some((a, b, diameter)), Some(contact)) = (object.drill, &object.contact) else {
            continue;
        };
        let via = object.kind == Kind::Via;
        // Surface pads can carry a leftover drill size.
        if diameter <= 0 || !via && !contact.kind.ends_with("thru_hole") {
            continue;
        }
        let mut span = [0, last];
        if via && contact.kind != "through" {
            let places = object
                .layers
                .iter()
                .filter_map(|&l| stack.layers.iter().position(|&s| s == Some(l)));
            let (lo, hi) = places.fold((usize::MAX, 0), |(lo, hi), i| (lo.min(i), hi.max(i)));
            if lo < hi {
                span = [lo, hi];
            }
        }
        let hole = Hole {
            a,
            b,
            diameter,
            plated: contact.kind != "np_thru_hole",
            span,
        };
        // Padstack variants repeat the drill of their pad.
        if seen.insert(hole) {
            out.push(hole);
        }
    }
    Ok(out)
}

pub fn contours(origin: Pt, holes: &[Hole], keep: impl Fn(&Hole) -> bool) -> Contours {
    let mut pen = Builder::new(origin);
    for hole in holes.iter().filter(|h| keep(h)) {
        pen.capsule(hole.a, hole.b, hole.diameter);
    }
    pen.out
}

// Distance between two segments; zero where they cross.
fn distance(a: [P; 2], b: [P; 2]) -> f64 {
    let f = |p: P| p.map(f64::from);
    let ([a, b], [c, d]) = (a.map(f), b.map(f));
    let turn = |a: [f64; 2], b: [f64; 2], c: [f64; 2]| {
        (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
    };
    if turn(a, b, c) * turn(a, b, d) < 0. && turn(c, d, a) * turn(c, d, b) < 0. {
        return 0.;
    }
    let point = |p: [f64; 2], a: [f64; 2], b: [f64; 2]| {
        let (u, v) = (b[0] - a[0], b[1] - a[1]);
        let l = u * u + v * v;
        let t = if l == 0. {
            0.
        } else {
            (((p[0] - a[0]) * u + (p[1] - a[1]) * v) / l).clamp(0., 1.)
        };
        (a[0] + t * u - p[0]).hypot(a[1] + t * v - p[1])
    };
    point(a, c, d)
        .min(point(b, c, d))
        .min(point(c, a, b))
        .min(point(d, a, b))
}

/// Holes that run into the board edge or into each other, where simple rings of
/// vertices would intersect. Vias stacked on top of each other do not.
pub fn crowded(
    origin: Pt,
    holes: &[Hole],
    outline: &Contours,
    stack: &Stack,
    cancel: &AtomicBool,
) -> Result<Vec<bool>, String> {
    const CELL: i32 = 20_000; // 2 mm
    const MARGIN: f64 = 20.; // 2 um
    let pen = Builder::new(origin);
    let axis = |h: &Hole| {
        [h.a, h.b].map(|p| pen.local(p).map(|v| v.round().clamp(-5e8, 5e8) as i32))
    };
    let radius = |h: &Hole| h.diameter as f64 * 0.5 / GRID;
    let cells = |[a, b]: [P; 2], pad: f64| {
        let lo = [0, 1].map(|j| ((a[j].min(b[j]) as f64 - pad) as i32).div_euclid(CELL));
        let hi = [0, 1].map(|j| ((a[j].max(b[j]) as f64 + pad) as i32).div_euclid(CELL));
        (lo, hi)
    };
    let mut grid: HashMap<P, Vec<u32>> = HashMap::new();
    let mut flags = vec![false; holes.len()];
    for (i, hole) in holes.iter().enumerate() {
        let (lo, hi) = cells(axis(hole), radius(hole) + MARGIN);
        // Nothing sensible is this large. Treat it the careful way.
        if (hi[0] - lo[0]) as i64 * (hi[1] - lo[1]) as i64 > 10_000 {
            flags.fill(true);
            return Ok(flags);
        }
        for x in lo[0]..=hi[0] {
            for y in lo[1]..=hi[1] {
                let cell = grid.entry([x, y]).or_default();
                for &j in cell.iter().take(1000) {
                    let other = &holes[j as usize];
                    let ([a, b], [c, d]) = (hole.z(stack), other.z(stack));
                    if a.max(c) >= b.min(d) - 1e-9 {
                        continue;
                    }
                    if distance(axis(hole), axis(other)) < radius(hole) + radius(other) + MARGIN {
                        flags[i] = true;
                        flags[j as usize] = true;
                    }
                }
                cell.push(i as u32);
            }
        }
    }
    check(cancel)?;
    for contour in outline.iter() {
        let mut a = contour[contour.len() - 1];
        for &b in contour {
            // Long edges visit their cells column by column.
            let (lo, hi) = cells([a, b], MARGIN);
            let columns = hi[0] as i64 - lo[0] as i64 + 1;
            for x in lo[0]..=hi[0] {
                let t = |x: f64| {
                    let d = (b[0] - a[0]) as f64;
                    if columns == 1 || d == 0. {
                        return None;
                    }
                    let t = ((x * CELL as f64 - a[0] as f64) / d).clamp(0., 1.);
                    Some(a[1] as f64 + t * (b[1] - a[1]) as f64)
                };
                let (y0, y1) = match (t(x as f64), t(x as f64 + 1.)) {
                    (Some(p), Some(q)) => (
                        ((p.min(q) - MARGIN) as i32).div_euclid(CELL),
                        ((p.max(q) + MARGIN) as i32).div_euclid(CELL),
                    ),
                    _ => (lo[1], hi[1]),
                };
                for y in y0..=y1 {
                    for &i in grid.get(&[x, y]).into_iter().flatten() {
                        let hole = &holes[i as usize];
                        if !flags[i as usize]
                            && distance(axis(hole), [a, b]) < radius(hole) + MARGIN
                        {
                            flags[i as usize] = true;
                        }
                    }
                }
            }
            a = b;
        }
    }
    check(cancel)?;
    Ok(flags)
}

/// The tube in each plated hole. Blind ones have a floor.
pub fn barrels(
    frame: Frame,
    holes: &[Hole],
    crowded: &[bool],
    outline: &Contours,
    stack: &Stack,
    wall: i64,
    cancel: &AtomicBool,
) -> Result<Mesh, String> {
    let mut mesh = Mesh::default();
    let last = stack.copper.len() - 1;
    let inset = |h: &Hole| wall.min(h.diameter / 4);
    // Those cut by the board edge, or by another hole, need real booleans.
    let mut odd: Vec<([usize; 2], [Contours; 2])> = Vec::new();
    for (hole, &crowded) in holes.iter().zip(crowded) {
        if !hole.plated {
            continue;
        }
        check(cancel)?;
        let mut pen = Builder::new(frame.0);
        if hole.draw(&mut pen, 0) == 0 {
            continue;
        }
        let outer = std::mem::take(&mut pen.out);
        hole.draw(&mut pen, inset(hole).max(1));
        let inner = pen.out;
        if crowded || inner.points.len() != outer.points.len() {
            let mut pen = Builder::new(frame.0);
            pen.capsule(hole.a, hole.b, hole.diameter - 2 * inset(hole));
            let group = odd.iter().position(|g| g.0 == hole.span).unwrap_or_else(|| {
                odd.push((hole.span, Default::default()));
                odd.len() - 1
            });
            odd[group].1[0].append(&outer);
            odd[group].1[1].append(&pen.out);
            continue;
        }
        tube(&mut mesh, frame, &outer, &inner, hole.z(stack), hole.reach(last), wall);
    }
    for (span, [outer, inner]) in odd {
        let ring = boolean(&outer, &inner, Rule::Difference, cancel)?;
        let ring = boolean(&ring, outline, Rule::Intersect, cancel)?;
        let hole = Hole { a: [0; 2], b: [0; 2], diameter: 0, plated: true, span };
        mesh.append(&super::mesh::extrude(frame, &ring, hole.z(stack), cancel)?);
    }
    Ok(mesh)
}

fn tube(
    mesh: &mut Mesh,
    frame: Frame,
    outer: &Contours,
    inner: &Contours,
    [z0, z1]: [f64; 2],
    reach: Reach,
    wall: i64,
) {
    let n = outer.points.len() as u32;
    let floor = (wall as f64 / super::MM).min((z1 - z0) * 0.25);
    let (y0, y1) = match reach {
        Reach::Top => (z0 + floor, z1),
        Reach::Bottom => (z0, z1 - floor),
        _ => (z0, z1),
    };
    let [o0, o1] = [z0, z1].map(|z| mesh.level(frame, outer, z));
    let [i0, i1] = [y0, y1].map(|z| mesh.level(frame, inner, z));
    mesh.walls(outer, o0, o1);
    // The opening faces the other way.
    mesh.walls(inner, i1, i0);
    let mut ring = |outer: u32, inner: u32, up: bool| {
        let mut i = n - 1;
        for j in 0..n {
            let (a, b, c, d) = (outer + i, outer + j, inner + j, inner + i);
            if up {
                mesh.triangles.extend([[a, b, c], [a, c, d]]);
            } else {
                mesh.triangles.extend([[a, c, b], [a, d, c]]);
            }
            i = j;
        }
    };
    if reach != Reach::Bottom {
        ring(o1, i1, true);
    }
    if reach != Reach::Top {
        ring(o0, i0, false);
    }
    // A convex polygon is a fan.
    let mut disk = |base: u32, up: bool| {
        for j in 1..n - 1 {
            let [a, b] = if up { [j, j + 1] } else { [j + 1, j] };
            mesh.triangles.push([base, base + a, base + b]);
        }
    };
    match reach {
        Reach::Top => {
            disk(o0, false);
            disk(i0, true);
        }
        Reach::Bottom => {
            disk(o1, true);
            disk(i1, false);
        }
        _ => (),
    }
}

/// The board without its holes. Blind holes are pockets and buried ones closed
/// cavities. Returns how many of those had to be left out: they run into other
/// holes or the board edge.
pub fn substrate(
    frame: Frame,
    outline: &Contours,
    holes: &[Hole],
    crowded: &[bool],
    stack: &Stack,
    cancel: &AtomicBool,
) -> Result<(Mesh, usize), String> {
    let last = stack.copper.len() - 1;
    let through = contours(frame.0, holes, |h| h.reach(last) == Reach::Through);
    let body = boolean(outline, &through, Rule::Difference, cancel)?;
    let mut skipped = 0;
    let mut pockets: [(Contours, Vec<f64>); 2] = Default::default(); // from the top, bottom
    let mut cavities = Vec::new();
    for (hole, &crowded) in holes.iter().zip(crowded) {
        let reach = hole.reach(last);
        if reach == Reach::Through {
            continue;
        }
        let mut pen = Builder::new(frame.0);
        let [z0, z1] = hole.z(stack);
        if crowded || !within(outline, pen.local(hole.a)) {
            skipped += 1;
            continue;
        }
        hole.draw(&mut pen, 0);
        match reach {
            Reach::Top => {
                pockets[0].0.append(&pen.out);
                pockets[0].1.push(z0);
            }
            Reach::Bottom => {
                pockets[1].0.append(&pen.out);
                pockets[1].1.push(z1);
            }
            _ => cavities.push((pen.out, [z0, z1])),
        }
    }
    let mut mesh = Mesh::default();
    if body.is_empty() {
        return Ok((mesh, skipped));
    }
    let [low, high] = [0., stack.thickness].map(|z| mesh.level(frame, &body, z));
    mesh.walls(&body, low, high);
    let plain = pockets.iter().any(|p| p.0.is_empty()).then(|| caps(&body, cancel)).transpose()?;
    for (side, (rims, floors)) in Vec::from(pockets).into_iter().enumerate() {
        let up = side == 0;
        let (z, base) = if up { (stack.thickness, high) } else { (0., low) };
        let face = if up { Face::Up } else { Face::Down };
        if rims.is_empty() {
            mesh.cap(plain.as_ref().unwrap(), face, |i| base + i);
            continue;
        }
        let rims = rims.reversed();
        let mut all = body.clone();
        all.append(&rims);
        let flat = caps(&all, cancel)?;
        let n = body.points.len() as u32;
        let rim = mesh.level(frame, &rims, z);
        mesh.cap(&flat, face, |i| if i < n { base + i } else { rim + i - n });
        // Same rings again, each at the depth of its own floor.
        let floor = mesh.positions.len() as u32;
        let mut start = 0;
        for (&end, &z) in rims.ends.iter().zip(&floors) {
            let ring = rim + start..rim + end;
            for i in ring {
                let [x, y, _] = mesh.positions[i as usize];
                mesh.positions.push([x, y, z as f32]);
            }
            // Clockwise rings, so a fan faces down until it is turned over.
            for j in 1..end - start - 1 {
                let [a, b] = if up { [j + 1, j] } else { [j, j + 1] };
                let base = floor + start;
                mesh.triangles.push([base, base + a, base + b]);
            }
            start = end;
        }
        if up {
            mesh.walls(&rims, floor, rim);
        } else {
            mesh.walls(&rims, rim, floor);
        }
    }
    for (ring, z) in cavities {
        let mut void = super::mesh::extrude(frame, &ring, z, cancel)?;
        void.triangles.iter_mut().for_each(|t| t.swap(1, 2));
        mesh.append(&void);
    }
    Ok((mesh, skipped))
}

fn within(outline: &Contours, p: [f64; 2]) -> bool {
    let mut odd = false;
    for contour in outline.iter() {
        let mut a = contour[contour.len() - 1].map(f64::from);
        for b in contour.iter().map(|b| b.map(f64::from)) {
            if (a[1] > p[1]) != (b[1] > p[1]) {
                let x = a[0] + (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]);
                odd ^= p[0] < x;
            }
            a = b;
        }
    }
    odd
}
