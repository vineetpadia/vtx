//! Drills: which layers they pass, the tubes that line them, and the substrate
//! they leave.
use super::{
    super::{Board, Kind, Pt},
    check,
    flat::{Builder, Contours, GRID, P},
    mesh::{caps, extrude, Face, Frame},
    region::{boolean, Rule},
    AtomicBool, Mesh, Plan, Stack, MM,
};
use std::collections::{HashMap, HashSet};

const PLATING: i64 = 25_000; // nm, inwards from the drill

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
    // Empty for drills too small to matter.
    fn contour(&self, origin: Pt) -> Contours {
        let mut pen = Builder::new(origin);
        pen.capsule(self.a, self.b, self.diameter);
        pen.out
    }
    fn inset(&self) -> i64 {
        PLATING.min(self.diameter / 4)
    }
    // The inside of the plating, vertex by vertex, so that a tube is a strip.
    fn bore(&self, origin: Pt, outer: &Contours) -> Contours {
        let mut pen = Builder::new(origin);
        let axis = [self.a, self.b].map(|p| pen.local(p));
        let k = 1. - 2. * self.inset() as f64 / self.diameter as f64;
        for p in &outer.points {
            let p = p.map(f64::from);
            let c = foot(p, axis);
            pen.put([0, 1].map(|j| c[j] + (p[j] - c[j]) * k));
        }
        pen.out.close();
        pen.out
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
        // A mask opening repeats the drill as well, but knows nothing of the
        // copper layers it spans.
        let copper = |&l: &usize| stack.layers.contains(&Some(l));
        if object.secondary && !object.layers.iter().any(copper) {
            continue;
        }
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

// The point of a segment nearest to p.
fn foot(p: [f64; 2], [a, b]: [[f64; 2]; 2]) -> [f64; 2] {
    let (u, v) = (b[0] - a[0], b[1] - a[1]);
    let l = u * u + v * v;
    if l < 0.25 {
        return a;
    }
    let t = (((p[0] - a[0]) * u + (p[1] - a[1]) * v) / l).clamp(0., 1.);
    [a[0] + t * u, a[1] + t * v]
}

// Between two segments; zero where they cross.
fn distance(e: [[f64; 2]; 2], f: [[f64; 2]; 2]) -> f64 {
    let turn = |[a, b]: [[f64; 2]; 2], c: [f64; 2]| {
        (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
    };
    if turn(e, f[0]) * turn(e, f[1]) < 0. && turn(f, e[0]) * turn(f, e[1]) < 0. {
        return 0.;
    }
    let away = |p, e| {
        let q = foot(p, e);
        (q[0] - p[0]).hypot(q[1] - p[1])
    };
    let ends = [away(e[0], f), away(e[1], f), away(f[0], e), away(f[1], e)];
    ends.iter().fold(f64::INFINITY, |a, &b| a.min(b))
}

const CELL: f64 = 20_000.; // 2 mm
const MARGIN: f64 = 20.; // 2 um

// Visit the cells around a segment. Long ones go in pieces, to follow the line
// instead of its bounding box. None when out of budget.
fn visit(e: [[f64; 2]; 2], pad: f64, left: &mut usize, f: &mut impl FnMut(P)) -> Option<()> {
    let [a, b] = e;
    let cell = |v: f64| (v / CELL).floor() as i32;
    let lo = [0, 1].map(|j| cell(a[j].min(b[j]) - pad));
    let hi = [0, 1].map(|j| cell(a[j].max(b[j]) + pad));
    let size = [0, 1].map(|j| (hi[j] as i64 - lo[j] as i64 + 1) as usize);
    let count = size[0].saturating_mul(size[1]);
    if count > 16 && (a[0] - b[0]).abs().max((a[1] - b[1]).abs()) > CELL.max(pad) {
        let mid = [0, 1].map(|j| (a[j] + b[j]) * 0.5);
        visit([a, mid], pad, left, f)?;
        return visit([mid, b], pad, left, f);
    }
    *left = left.checked_sub(count)?;
    for x in lo[0]..=hi[0] {
        for y in lo[1]..=hi[1] {
            f([x, y]);
        }
    }
    Some(())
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
    let pen = Builder::new(origin);
    let axes: Vec<_> = holes
        .iter()
        .map(|h| [h.a, h.b].map(|p| pen.local(p).map(|v| v.clamp(-1e9, 1e9))))
        .collect();
    let radius = |i: usize| holes[i].diameter as f64 * 0.5 / GRID + MARGIN;
    let mut grid: HashMap<P, Vec<u32>> = HashMap::new();
    let mut flags = vec![false; holes.len()];
    // Beyond this nothing is sensible. Then take the careful way for all.
    let mut left = 4_000_000;
    let mut near = Vec::new();
    for i in 0..holes.len() {
        near.clear();
        let done = visit(axes[i], radius(i), &mut left, &mut |cell| {
            let cell = grid.entry(cell).or_default();
            near.extend_from_slice(cell);
            cell.push(i as u32);
        });
        if done.is_none() || near.len() > 100_000 {
            return Ok(vec![true; holes.len()]);
        }
        let [a, b] = holes[i].z(stack);
        for j in near.iter().map(|&j| j as usize).filter(|&j| j != i) {
            let [c, d] = holes[j].z(stack);
            if a.max(c) < b.min(d) - 1e-9 && distance(axes[i], axes[j]) < radius(i) + radius(j) {
                flags[i] = true;
                flags[j] = true;
            }
        }
    }
    check(cancel)?;
    for contour in outline.iter() {
        let mut a = contour[contour.len() - 1].map(f64::from);
        for b in contour.iter().map(|b| b.map(f64::from)) {
            let done = visit([a, b], 0., &mut left, &mut |cell| {
                for i in grid.get(&cell).into_iter().flatten().map(|&i| i as usize) {
                    flags[i] = flags[i] || distance(axes[i], [a, b]) < radius(i);
                }
            });
            if done.is_none() {
                return Ok(vec![true; holes.len()]);
            }
            a = b;
        }
    }
    check(cancel)?;
    Ok(flags)
}

/// The tube in each plated hole. Blind ones have a floor.
pub fn barrels(plan: &Plan<'_>) -> Result<Mesh, String> {
    let (frame, stack) = (plan.frame, plan.stack);
    let last = stack.copper.len() - 1;
    let mut mesh = Mesh::default();
    // Those cut by the board edge, or by another hole, need real booleans.
    let mut odd: Vec<(Hole, [Contours; 2])> = Vec::new();
    for (hole, &crowded) in plan.holes.iter().zip(plan.crowded) {
        check(plan.cancel)?;
        let outer = hole.contour(frame.0);
        if !hole.plated || outer.is_empty() {
            continue;
        }
        let bore = hole.bore(frame.0, &outer);
        if !crowded && bore.points.len() == outer.points.len() {
            tube(
                &mut mesh,
                frame,
                [&outer, &bore],
                hole.z(stack),
                hole.reach(last),
            );
            continue;
        }
        let same = |g: &(Hole, _)| g.0.span == hole.span;
        let group = odd.iter().position(same).unwrap_or_else(|| {
            odd.push((*hole, Default::default()));
            odd.len() - 1
        });
        let mut bore = *hole;
        bore.diameter -= 2 * hole.inset();
        let [outers, bores] = &mut odd[group].1;
        outers.append(&outer);
        bores.append(&bore.contour(frame.0));
    }
    for (hole, [outer, bore]) in odd {
        let ring = boolean(&outer, &bore, Rule::Difference, plan.cancel)?;
        let ring = boolean(&ring, plan.outline, Rule::Intersect, plan.cancel)?;
        mesh.append(&extrude(frame, &ring, hole.z(stack), plan.cancel)?);
    }
    Ok(mesh)
}

fn tube(
    mesh: &mut Mesh,
    frame: Frame,
    [outer, bore]: [&Contours; 2],
    [z0, z1]: [f64; 2],
    reach: Reach,
) {
    let n = outer.points.len() as u32;
    let floor = (PLATING as f64 / MM).min((z1 - z0) * 0.25);
    let [y0, y1] = match reach {
        Reach::Top => [z0 + floor, z1],
        Reach::Bottom => [z0, z1 - floor],
        _ => [z0, z1],
    };
    let [o0, o1] = [z0, z1].map(|z| mesh.level(frame, outer, z));
    let [b0, b1] = [y0, y1].map(|z| mesh.level(frame, bore, z));
    mesh.walls(outer, o0, o1);
    mesh.walls(bore, b1, b0); // upside down, so facing inwards
    if reach == Reach::Bottom {
        mesh.fan(o1, n, Face::Up);
        mesh.fan(b1, n, Face::Down);
    } else {
        mesh.walls(outer, o1, b1);
    }
    if reach == Reach::Top {
        mesh.fan(o0, n, Face::Down);
        mesh.fan(b0, n, Face::Up);
    } else {
        mesh.walls(bore, b0, o0);
    }
}

/// The board without its holes. Blind holes are pockets and buried ones closed
/// cavities. Returns how many of those had to be left out: they run into other
/// holes or the board edge.
pub fn substrate(plan: &Plan<'_>) -> Result<(Mesh, usize), String> {
    let (frame, stack, cancel) = (plan.frame, plan.stack, plan.cancel);
    let last = stack.copper.len() - 1;
    let through = contours(frame.0, plan.holes, |h| h.reach(last) == Reach::Through);
    let body = boolean(plan.outline, &through, Rule::Difference, cancel)?;
    let mut mesh = Mesh::default();
    if body.is_empty() {
        return Ok((mesh, 0));
    }
    let mut skipped = 0;
    // From the top and the bottom, with the height of each floor.
    let mut pockets: [(Contours, Vec<f64>); 2] = Default::default();
    let mut cavities = Vec::new();
    for (hole, &crowded) in plan.holes.iter().zip(plan.crowded) {
        let ([z0, z1], reach) = (hole.z(stack), hole.reach(last));
        let ring = hole.contour(frame.0);
        if reach == Reach::Through || ring.is_empty() {
            continue;
        }
        if crowded || !within(plan.outline, ring.points[0].map(f64::from)) {
            skipped += 1;
            continue;
        }
        let (side, floor) = match reach {
            Reach::Top => (0, z0),
            Reach::Bottom => (1, z1),
            _ => {
                cavities.push((ring, [z0, z1]));
                continue;
            }
        };
        pockets[side].0.append(&ring);
        pockets[side].1.push(floor);
    }
    let [low, high] = [0., stack.thickness].map(|z| mesh.level(frame, &body, z));
    mesh.walls(&body, low, high);
    let mut plain = None;
    let sides = [(high, stack.thickness, Face::Up), (low, 0., Face::Down)];
    for ((rims, floors), &(base, z, face)) in Vec::from(pockets).into_iter().zip(&sides) {
        if rims.is_empty() {
            if plain.is_none() {
                plain = Some(caps(&body, cancel)?);
            }
            mesh.cap(plain.as_ref().unwrap(), face, |i| base + i);
            continue;
        }
        let rims = rims.reversed();
        let mut all = body.clone();
        all.append(&rims);
        let n = body.points.len() as u32;
        let rim = mesh.level(frame, &rims, z);
        let index = |i| if i < n { base + i } else { rim + i - n };
        mesh.cap(&caps(&all, cancel)?, face, index);
        // The same rings again, each at the height of its floor.
        let floor = mesh.level(frame, &rims, z);
        let mut start = 0;
        for (&end, &z) in rims.ends.iter().zip(&floors) {
            for p in &mut mesh.positions[(floor + start) as usize..(floor + end) as usize] {
                p[2] = z as f32;
            }
            // Clockwise like the rims, hence the other way around.
            let face = if face == Face::Up {
                Face::Down
            } else {
                Face::Up
            };
            mesh.fan(floor + start, end - start, face);
            start = end;
        }
        if face == Face::Up {
            mesh.walls(&rims, floor, rim);
        } else {
            mesh.walls(&rims, rim, floor);
        }
    }
    for (ring, z) in cavities {
        let mut void = extrude(frame, &ring, z, cancel)?;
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
