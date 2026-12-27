//! Closed meshes from contours: flat caps that share every vertex with the
//! vertical walls between them.
use super::super::{Pt, MM};
use super::{
    flat::{Contours, GRID, P},
    sweep::triangulate,
    AtomicBool, Mesh,
};

/// Where the integer grid sits on the board.
#[derive(Clone, Copy)]
pub struct Frame(pub Pt);
impl Frame {
    fn place(self, [x, y]: P, z: f64) -> [f32; 3] {
        let mm = |origin: f64, v: i32| ((origin + v as f64 * GRID) / MM) as f32;
        [
            mm(self.0[0] as f64, x),
            mm(-(self.0[1] as f64), y),
            z as f32,
        ]
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Face {
    Up,
    Down,
}

impl Mesh {
    pub(super) fn append(&mut self, other: &Mesh) {
        let base = self.positions.len() as u32;
        self.positions.extend_from_slice(&other.positions);
        self.triangles
            .extend(other.triangles.iter().map(|t| t.map(|i| i + base)));
    }
    /// One ring of vertices per contour at this height. Returns its first index.
    pub(super) fn level(&mut self, frame: Frame, contours: &Contours, z: f64) -> u32 {
        let base = self.positions.len() as u32;
        self.positions
            .extend(contours.points.iter().map(|&p| frame.place(p, z)));
        base
    }
    /// Strips from the ring at `low` to the one at `high`, material on the left
    /// of every contour.
    pub(super) fn walls(&mut self, contours: &Contours, low: u32, high: u32) {
        self.triangles.reserve(2 * contours.points.len());
        let mut start = 0;
        for &end in &contours.ends {
            let mut i = end - 1;
            for j in start..end {
                self.triangles.push([low + i, low + j, high + j]);
                self.triangles.push([low + i, high + j, high + i]);
                i = j;
            }
            start = end;
        }
    }
    /// A convex counterclockwise ring needs no sweep.
    pub(super) fn fan(&mut self, base: u32, n: u32, face: Face) {
        for i in 1..n - 1 {
            let (a, b) = (base + i, base + i + 1);
            let turned = if face == Face::Up { [a, b] } else { [b, a] };
            self.triangles.push([base, turned[0], turned[1]]);
        }
    }
    pub(super) fn cap(&mut self, triangles: &[[u32; 3]], face: Face, index: impl Fn(u32) -> u32) {
        self.triangles.extend(triangles.iter().map(|&t| {
            let [a, b, c] = t.map(&index);
            if face == Face::Up {
                [a, b, c]
            } else {
                [a, c, b]
            }
        }));
    }
}

pub fn caps(contours: &Contours, cancel: &AtomicBool) -> Result<Vec<[u32; 3]>, String> {
    triangulate(&contours.points, &contours.ends, cancel)?
        .ok_or_else(|| "inconsistent contours".into())
}

/// A slab with these contours from z[0] up to z[1].
pub fn extrude(
    frame: Frame,
    contours: &Contours,
    z: [f64; 2],
    cancel: &AtomicBool,
) -> Result<Mesh, String> {
    let mut mesh = Mesh::default();
    if contours.is_empty() {
        return Ok(mesh);
    }
    let flat = caps(contours, cancel)?;
    let n = contours.points.len();
    mesh.positions.reserve(2 * n);
    mesh.triangles.reserve(2 * n + 2 * flat.len());
    let [low, high] = z.map(|z| mesh.level(frame, contours, z));
    mesh.cap(&flat, Face::Down, |i| low + i);
    mesh.cap(&flat, Face::Up, |i| high + i);
    mesh.walls(contours, low, high);
    Ok(mesh)
}
