//! Board outline: chain loose Edge.Cuts items into loops. The pen width is
//! irrelevant, the center line is the edge.
use super::{
    super::{Board, Object, Pt, Shape, MM},
    check,
    flat::{area, turns, Builder, Circle, Contours, GRID, P},
    region, AtomicBool,
};
use std::collections::HashMap;

const SAME: i64 = 1_000; // nm; rounding of rotated footprints, not worth a word
const GAP: i64 = 50_000; // still obviously meant to be joined, but reported

struct Edge {
    ends: [Pt; 2],
    mid: Pt,
    curved: bool,
}

struct Find(Vec<u32>);
impl Find {
    fn root(&mut self, mut i: u32) -> u32 {
        while self.0[i as usize] != i {
            self.0[i as usize] = self.0[self.0[i as usize] as usize];
            i = self.0[i as usize];
        }
        i
    }
    fn join(&mut self, a: u32, b: u32) {
        let (a, b) = (self.root(a), self.root(b));
        self.0[a.max(b) as usize] = a.min(b);
    }
}

fn apart(a: Pt, b: Pt) -> f64 {
    ((a[0] as f64) - b[0] as f64).hypot(a[1] as f64 - b[1] as f64)
}

// Each point and everything within `reach` of it, found on a coarse grid.
fn neighbours(points: &[Pt], reach: i64, mut found: impl FnMut(u32, u32, f64)) {
    let cell = |p: Pt| p.map(|v| v.div_euclid(reach));
    let mut grid: HashMap<Pt, Vec<u32>> = HashMap::new();
    for (i, &p) in points.iter().enumerate() {
        let [x, y] = cell(p);
        for u in -1..=1 {
            for v in -1..=1 {
                // A cell that is crowded beyond reason is one cluster already.
                for &j in grid.get(&[x + u, y + v]).into_iter().flatten().take(64) {
                    let d = apart(p, points[j as usize]);
                    if d <= reach as f64 {
                        found(j, i as u32, d);
                    }
                }
            }
        }
        grid.entry([x, y]).or_default().push(i as u32);
    }
}

// Closed shapes go straight to `loops`, open ones to `edges`.
fn collect(object: &Object, pen: &mut Builder, edges: &mut Vec<Edge>) {
    let filled = object.shapes.iter().any(|s| matches!(s, Shape::Polygon(_)));
    for shape in &object.shapes {
        match *shape {
            Shape::Polygon(ref points) => {
                pen.polygon(points);
            }
            // The outline of a filled polygon repeats it.
            Shape::Stroke(..) if filled => (),
            // A filled circle or rectangle includes its pen.
            Shape::Stroke(a, b, width) if a == b => pen.capsule(a, b, width - object.width),
            Shape::Stroke(a, b, _) => edges.push(Edge {
                ends: [a, b],
                mid: [0, 1].map(|j| a[j] / 2 + b[j] / 2),
                curved: false,
            }),
            Shape::Arc(a, m, b, _) => edges.push(Edge {
                ends: [a, b],
                mid: m,
                curved: true,
            }),
            Shape::Rect {
                center,
                size,
                angle,
                radius,
            } => pen.shape(&Shape::Rect {
                center,
                size: size.map(|v| v - object.width),
                angle,
                radius: (radius - object.width / 2).max(0),
            }),
            Shape::Text { .. } => (),
        }
    }
}

// Interior points of an edge, in the direction of its ends.
fn bend(edge: &Edge, pen: &Builder) -> Vec<[f64; 2]> {
    let [a, b] = edge.ends.map(|p| pen.local(p));
    let Some(circle) = edge
        .curved
        .then(|| Circle::through(a, pen.local(edge.mid), b))
        .flatten()
    else {
        return Vec::new();
    };
    let part = circle.sweep.abs() / std::f64::consts::TAU;
    let n = ((turns(circle.radius, 0.02) as f64 * part).ceil() as usize).max(1);
    (1..n)
        .map(|i| circle.at(circle.sweep * i as f64 / n as f64))
        .collect()
}

fn distinct(loops: Contours) -> Contours {
    // The same circle or rectangle drawn twice is one cutout, not none.
    let near = (10_000. / GRID) as i32;
    let mut list: Vec<(i128, [P; 2], &[P])> = loops
        .iter()
        .map(|c| {
            let (mut lo, mut hi) = (c[0], c[0]);
            for p in c {
                for j in 0..2 {
                    lo[j] = lo[j].min(p[j]);
                    hi[j] = hi[j].max(p[j]);
                }
            }
            (area(c), [lo, hi], c)
        })
        .collect();
    list.sort_by_key(|l| l.0);
    let mut out = Contours::default();
    for (i, (size, bounds, points)) in list.iter().enumerate() {
        let repeated = list[..i].iter().rev().take(64).any(|(s, b, _)| {
            (size - s) * 1000 <= *size
                && (0..4).all(|k| (b[k / 2][k % 2] - bounds[k / 2][k % 2]).abs() <= near)
        });
        if !repeated {
            out.points.extend_from_slice(points);
            out.ends.push(out.points.len() as u32);
        }
    }
    out
}

pub struct Outline {
    pub region: Contours,
    pub warnings: Vec<String>,
}

fn rectangle(pen: &mut Builder, [lo, hi]: [[f64; 2]; 2]) {
    for p in [lo, [hi[0], lo[1]], hi, [lo[0], hi[1]]] {
        pen.put(p);
    }
    pen.out.close();
}

pub fn build(board: &Board, origin: Pt, cancel: &AtomicBool) -> Result<Outline, String> {
    let mut warnings = Vec::new();
    let mut pen = Builder::new(origin);
    let mut edges = Vec::new();
    if let Some(layer) = board.layers.iter().position(|l| l == "Edge.Cuts") {
        for object in &board.objects {
            check(cancel)?;
            if object.layers.contains(&layer) {
                collect(object, &mut pen, &mut edges);
            }
        }
    }
    edges.retain(|e| e.ends[0] != e.ends[1] || e.curved && e.mid != e.ends[0]);

    // One node per place where edges meet.
    let points: Vec<Pt> = edges.iter().flat_map(|e| e.ends).collect();
    let mut nodes = Find((0..points.len() as u32).collect());
    neighbours(&points, SAME, |a, b, _| nodes.join(a, b));
    check(cancel)?;
    let mut degree = vec![0u32; points.len()];
    // Repeated edges would otherwise enclose nothing between them.
    let mut seen: HashMap<[u32; 2], Vec<Pt>> = HashMap::new();
    let mut alive: Vec<bool> = Vec::with_capacity(edges.len());
    for (i, edge) in edges.iter().enumerate() {
        let [a, b] = [2 * i, 2 * i + 1].map(|k| nodes.root(k as u32));
        let mids = seen.entry([a.min(b), a.max(b)]).or_default();
        let new = !mids
            .iter()
            .take(64)
            .any(|&m| apart(m, edge.mid) <= 10. * SAME as f64)
            && (a != b || edge.curved);
        if new {
            mids.push(edge.mid);
            degree[a as usize] += 1;
            degree[b as usize] += 1;
        }
        alive.push(new);
    }
    // Join what is left loose, nearest first.
    let loose: Vec<u32> = (0..points.len() as u32)
        .filter(|&i| nodes.root(i) == i && degree[i as usize] == 1)
        .collect();
    let at: Vec<Pt> = loose.iter().map(|&i| points[i as usize]).collect();
    let mut pairs = Vec::new();
    neighbours(&at, GAP, |a, b, d| pairs.push((d, a as usize, b as usize)));
    pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (mut joined, mut widest) = (0, 0f64);
    for (d, a, b) in pairs {
        let [a, b] = [loose[a], loose[b]];
        if degree[a as usize] == 1 && degree[b as usize] == 1 {
            nodes.join(a, b);
            degree[a as usize] = 0;
            degree[b as usize] = 0;
            degree[nodes.root(a) as usize] = 2;
            joined += 1;
            widest = widest.max(d);
        }
    }
    if joined > 0 {
        warnings.push(format!(
            "Board outline: closed {joined} gap(s) of up to {:.3} mm",
            widest / MM
        ));
    }

    // Peel off dead ends, then walk what remains.
    let mut leaving: Vec<Vec<u32>> = vec![Vec::new(); points.len()]; // half-edges by node
    for i in 0..edges.len() {
        if alive[i] {
            for k in [2 * i, 2 * i + 1] {
                leaving[nodes.root(k as u32) as usize].push(k as u32);
            }
        }
    }
    let mut dead: Vec<u32> = (0..points.len() as u32)
        .filter(|&i| leaving[i as usize].len() == 1)
        .collect();
    let mut open = Vec::new();
    while let Some(node) = dead.pop() {
        let Some(&half) = leaving[node as usize].first() else {
            continue;
        };
        let (edge, other) = (half as usize / 2, nodes.root(half ^ 1) as usize);
        alive[edge] = false;
        open.push(edge);
        leaving[node as usize].clear();
        leaving[other].retain(|&h| h != half ^ 1);
        if leaving[other].len() == 1 {
            dead.push(other as u32);
        }
    }
    let bends: Vec<Vec<[f64; 2]>> = edges.iter().map(|e| bend(e, &pen)).collect();
    check(cancel)?;
    // Leave every node by the next edge clockwise from the one of arrival. This
    // follows both sides of all edges; the outer side of each connected group
    // runs clockwise. Divisions inside it do not cut anything.
    let mut branches = 0;
    for list in &mut leaving {
        if list.len() > 2 {
            branches += 1;
            list.sort_by(|&a, &b| {
                let angle = |h: u32| {
                    let (e, back) = (h as usize / 2, h as usize & 1);
                    let from = pen.local(edges[e].ends[back]);
                    let bend = &bends[e];
                    let to = if back == 0 { bend.first() } else { bend.last() };
                    let to = to
                        .copied()
                        .unwrap_or_else(|| pen.local(edges[e].ends[1 - back]));
                    (to[1] - from[1]).atan2(to[0] - from[0])
                };
                angle(a).total_cmp(&angle(b))
            });
        }
    }
    let mut after = vec![0u32; points.len()]; // by the twin of the arriving half-edge
    for list in &leaving {
        for (i, &h) in list.iter().enumerate() {
            after[h as usize] = list[(i + list.len() - 1) % list.len()];
        }
    }
    let mut walked = vec![false; points.len()];
    for first in 0..points.len() as u32 {
        if !alive[first as usize / 2] || walked[first as usize] {
            continue;
        }
        let start = pen.out.points.len();
        let mut half = first;
        while !std::mem::replace(&mut walked[half as usize], true) {
            let (e, back) = (half as usize / 2, half as usize & 1);
            let node = nodes.root(half) as usize;
            pen.put(pen.local(points[node]));
            if back == 0 {
                bends[e].iter().for_each(|&p| pen.put(p));
            } else {
                bends[e].iter().rev().for_each(|&p| pen.put(p));
            }
            half = after[(half ^ 1) as usize];
        }
        if area(&pen.out.points[start..]) < 0 {
            pen.out.close();
        } else {
            pen.out.points.truncate(start);
        }
    }
    if branches > 0 {
        warnings.push(format!(
            "Board outline branches at {branches} point(s); lines inside it are not cut"
        ));
    }

    let mut loops = distinct(std::mem::take(&mut pen.out));
    let bounds = loops.bounds().map(|b| b.map(|p| p.map(f64::from)));
    let mut around = [[f64::INFINITY; 2], [f64::NEG_INFINITY; 2]];
    let include = |around: &mut [[f64; 2]; 2], p: [f64; 2]| {
        for j in 0..2 {
            around[0][j] = around[0][j].min(p[j]);
            around[1][j] = around[1][j].max(p[j]);
        }
    };
    for &e in &open {
        let ends = edges[e].ends.map(|p| pen.local(p));
        ends.iter()
            .chain(&bends[e])
            .for_each(|&p| include(&mut around, p));
    }
    // Loose lines within the board are clutter. Beyond the closed part they are
    // the outline itself, and that part is at most its cutouts.
    let slack = 100_000. / GRID;
    let beyond = !open.is_empty()
        && bounds.map_or(true, |[lo, hi]| {
            (0..2).any(|j| around[0][j] < lo[j] - slack || around[1][j] > hi[j] + slack)
        });
    if beyond {
        let worst = loose
            .iter()
            .map(|&i| points[i as usize])
            .next()
            .unwrap_or_default();
        warnings.push(format!(
            "Board outline is not closed near ({:.3}, {:.3}) mm; showing its bounding box",
            worst[0] as f64 / MM,
            worst[1] as f64 / MM
        ));
        if let Some([lo, hi]) = bounds {
            include(&mut around, lo);
            include(&mut around, hi);
        }
        rectangle(&mut pen, around);
        loops.append(&std::mem::take(&mut pen.out));
        loops = distinct(loops);
    } else if !open.is_empty() {
        warnings.push(format!(
            "Board outline: ignored {} loose line(s)",
            open.len()
        ));
    }
    let mut region = region::nested(&loops);
    if region.is_empty() {
        warnings.push("No board outline; showing the bounding box of the copper".into());
        for object in board.objects.iter().filter(|o| super::is_copper(board, o)) {
            check(cancel)?;
            object.shapes.iter().for_each(|s| pen.shape(s));
        }
        if let Some([lo, hi]) = std::mem::take(&mut pen.out).bounds() {
            rectangle(&mut pen, [lo, hi].map(|p| p.map(f64::from)));
            region = std::mem::take(&mut pen.out);
        }
    }
    if pen.clamped {
        warnings.push("Board outline has coordinates beyond the supported size".into());
    }
    check(cancel)?;
    Ok(Outline { region, warnings })
}
