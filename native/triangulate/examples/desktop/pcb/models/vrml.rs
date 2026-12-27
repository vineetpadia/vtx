//! The part of VRML97 and VRML 1.0 that component libraries use: polygon
//! meshes, primitives, materials and nested transforms. One schema-free parser
//! reads both; unknown nodes and fields are stepped over by bracket structure.
use super::Point;
use std::{
    collections::{BTreeSet, HashMap},
    convert::TryFrom,
};

/// One VRML unit is a tenth of an inch. But KiCad takes a scaled Transform at the
/// top of a VRML97 file as the author's own conversion to millimetres: the unit
/// is 1 mm for everything after that node's translation, later nodes included.
/// Users have placed their models to match, so do the same.
const UNIT: f64 = 2.54;
const OWN_SCALE: f64 = 1e-3;
const MAX_NESTING: usize = 200;
/// USE makes the scene a graph, so a small file can describe an enormous tree.
const MAX_VISITS: usize = 4_000_000;
const MAX_TRIANGLES: usize = 32_000_000;
const SEGMENTS: usize = 32;

#[derive(Default)]
pub struct Mesh {
    pub positions: Vec<Point>, // mm
    pub colors: Vec<[u8; 4]>,
    pub triangles: Vec<[u32; 3]>,
    /// Kinds of geometry that were present but not converted.
    pub skipped: BTreeSet<String>,
    pub bad_faces: usize,
}

enum Value<'a> {
    Floats(Vec<f32>),
    Ints(Vec<i32>),
    Nodes(Vec<usize>),
    Word(&'a str),
}
struct Node<'a> {
    kind: &'a str,
    fields: Vec<(&'a str, Value<'a>)>,
}
impl<'a> Node<'a> {
    fn get(&self, name: &str) -> Option<&Value<'a>> {
        self.fields.iter().find(|f| f.0 == name).map(|f| &f.1)
    }
    fn floats(&self, name: &str) -> &[f32] {
        match self.get(name) {
            Some(Value::Floats(v)) => v,
            _ => &[],
        }
    }
    fn ints(&self, name: &str) -> &[i32] {
        match self.get(name) {
            Some(Value::Ints(v)) => v,
            _ => &[],
        }
    }
    fn nodes(&self, name: &str) -> &[usize] {
        match self.get(name) {
            Some(Value::Nodes(v)) => v,
            _ => &[],
        }
    }
    fn is(&self, name: &str, word: &str) -> bool {
        matches!(self.get(name), Some(Value::Word(w)) if *w == word)
    }
    fn number(&self, name: &str, default: f64) -> f64 {
        self.floats(name).first().map_or(default, |&v| v.into())
    }
    fn vector(&self, name: &str, default: f64) -> [f64; 3] {
        match self.floats(name) {
            [x, y, z, ..] => [*x, *y, *z].map(f64::from),
            _ => [default; 3],
        }
    }
}

/// VRML 1.0 children have no field name.
const CHILDREN: &str = "children";

struct Parser<'a> {
    text: &'a [u8],
    at: usize,
    nodes: Vec<Node<'a>>,
    names: HashMap<&'a str, usize>,
    prototypes: BTreeSet<&'a str>,
}

fn delimiter(b: u8) -> bool {
    b.is_ascii_whitespace()
        || matches!(
            b,
            b',' | b'{' | b'}' | b'[' | b']' | b'(' | b')' | b'"' | b'#'
        )
}
fn number_start(b: u8) -> bool {
    b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.')
}

impl<'a> Parser<'a> {
    fn peek(&mut self) -> Option<u8> {
        loop {
            match *self.text.get(self.at)? {
                b'#' => {
                    let rest = &self.text[self.at..];
                    let line = |b: &u8| matches!(b, b'\n' | b'\r');
                    self.at += rest.iter().position(line).unwrap_or(rest.len());
                }
                b if b == b',' || b.is_ascii_whitespace() => self.at += 1,
                b => return Some(b),
            }
        }
    }
    /// The next word, empty in front of punctuation.
    fn word(&mut self) -> &'a str {
        self.peek();
        let rest = &self.text[self.at..];
        let n = rest
            .iter()
            .position(|&b| delimiter(b))
            .unwrap_or(rest.len());
        self.at += n;
        std::str::from_utf8(&rest[..n]).unwrap_or("?")
    }
    fn string(&mut self) {
        self.at += 1;
        while let Some(&b) = self.text.get(self.at) {
            self.at += 1 + usize::from(b == b'\\');
            if b == b'"' {
                break;
            }
        }
    }
    /// Never fails: an unreadable number becomes NaN, which keeps the following
    /// coordinates aligned and drops only the faces that use it.
    fn number(&mut self) -> f64 {
        let rest = &self.text[self.at..];
        let (value, n) = fast_float::parse_partial::<f64, _>(rest).unwrap_or((f64::NAN, 0));
        self.at += n;
        if n > 0 && self.text.get(self.at).is_none_or(|&b| delimiter(b)) {
            return value;
        }
        let tail = &self.text[self.at..];
        self.at += tail
            .iter()
            .position(|&b| delimiter(b))
            .unwrap_or(tail.len());
        f64::NAN
    }
    /// Step over a bracketed group of any kind, without recursion.
    fn skip_group(&mut self) -> Result<(), String> {
        let mut depth = 0usize;
        loop {
            match self.peek().ok_or("unexpected end of file")? {
                b'"' => self.string(),
                b'{' | b'[' | b'(' => {
                    depth += 1;
                    self.at += 1;
                }
                b'}' | b']' | b')' => {
                    self.at += 1;
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return Ok(());
                    }
                }
                _ => {
                    self.word();
                }
            }
        }
    }

    /// A node in front of the cursor. None for NULL, unknown names, prototypes
    /// and routes, which have been stepped over.
    fn node(&mut self, depth: usize) -> Result<Option<usize>, String> {
        let kind = self.word();
        self.node_named(kind, depth)
    }
    fn node_named(&mut self, kind: &'a str, depth: usize) -> Result<Option<usize>, String> {
        if depth > MAX_NESTING {
            return Err("nodes are nested too deeply".into());
        }
        match kind {
            "DEF" => {
                let name = self.word();
                let node = self.node(depth + 1)?;
                // Registered only once complete, so no node can contain itself.
                if let Some(id) = node {
                    self.names.insert(name, id);
                }
                return Ok(node);
            }
            "USE" => {
                let name = self.word();
                return Ok(self.names.get(name).copied());
            }
            "PROTO" | "EXTERNPROTO" => {
                let name = self.word();
                self.prototypes.insert(name);
                self.skip_group()?;
                // PROTO has a body, EXTERNPROTO a URL list or a single URL.
                match self.peek() {
                    Some(b'"') => self.string(),
                    Some(b'{' | b'[') => self.skip_group()?,
                    _ => (),
                }
                return Ok(None);
            }
            "ROUTE" => {
                for _ in 0..3 {
                    self.word();
                }
                return Ok(None);
            }
            _ => (),
        }
        if self.peek() != Some(b'{') {
            return Ok(None);
        }
        self.at += 1;
        let mut fields: Vec<(&'a str, Value<'a>)> = Vec::new();
        let mut children = Vec::new();
        loop {
            match self.peek().ok_or("unexpected end of file")? {
                b'}' => {
                    self.at += 1;
                    break;
                }
                b'"' => self.string(),
                b'{' | b'[' | b'(' => self.skip_group()?,
                b']' | b')' => self.at += 1,
                b if number_start(b) => {
                    self.number();
                }
                _ => {
                    let word = self.word();
                    if word.is_empty() {
                        self.at += 1;
                    } else if matches!(word, "DEF" | "USE" | "PROTO" | "EXTERNPROTO" | "ROUTE")
                        || self.peek() == Some(b'{')
                    {
                        children.extend(self.node_named(word, depth + 1)?);
                    } else if let Some(value) = self.value(word, depth)? {
                        fields.push((word, value));
                    }
                }
            }
        }
        if !children.is_empty() {
            fields.push((CHILDREN, Value::Nodes(children)));
        }
        self.nodes.push(Node { kind, fields });
        Ok(Some(self.nodes.len() - 1))
    }

    fn value(&mut self, field: &str, depth: usize) -> Result<Option<Value<'a>>, String> {
        let list = match self.peek().ok_or("unexpected end of file")? {
            b'[' => {
                self.at += 1;
                true
            }
            b'(' => {
                self.skip_group()?;
                return Ok(None);
            }
            _ => false,
        };
        let integers = field.ends_with("Index");
        // Normals and texture coordinates are often half of the file.
        let keep = !matches!(
            field,
            "vector" | "texCoordIndex" | "normalIndex" | "textureCoordIndex"
        );
        let (mut floats, mut ints, mut nodes) = (Vec::new(), Vec::new(), Vec::new());
        loop {
            let Some(b) = self.peek() else {
                return Err("unexpected end of file".into());
            };
            if number_start(b) {
                let v = self.number();
                if !keep {
                } else if integers {
                    ints.push(if v.is_finite() { v as i32 } else { i32::MAX });
                } else {
                    floats.push(v as f32);
                }
                continue;
            }
            match b {
                b']' if list => {
                    self.at += 1;
                    break;
                }
                b'"' => self.string(),
                b'[' | b'{' | b'(' if list => self.skip_group()?,
                b')' | b'}' if list => self.at += 1,
                b']' | b'}' | b')' | b'[' | b'{' | b'(' => break,
                _ if !list && !(floats.is_empty() && ints.is_empty()) => break,
                _ => {
                    let start = self.at;
                    let word = self.word();
                    let node = matches!(word, "DEF" | "USE") || self.peek() == Some(b'{');
                    if node {
                        nodes.extend(self.node_named(word, depth + 1)?);
                    } else if !list {
                        // A skipped numeric field ends at the next field name.
                        if !keep {
                            self.at = start;
                            break;
                        }
                        return Ok((word != "NULL").then_some(Value::Word(word)));
                    }
                    if !list {
                        break;
                    }
                }
            }
        }
        Ok(if !nodes.is_empty() {
            Some(Value::Nodes(nodes))
        } else if !ints.is_empty() {
            Some(Value::Ints(ints))
        } else if !floats.is_empty() {
            floats.shrink_to_fit();
            Some(Value::Floats(floats))
        } else {
            None
        })
    }
}

type Matrix = [[f64; 4]; 3];
const IDENTITY: Matrix = [[1., 0., 0., 0.], [0., 1., 0., 0.], [0., 0., 1., 0.]];
fn times(a: &Matrix, b: &Matrix) -> Matrix {
    let mut m = [[0.; 4]; 3];
    for (row, a) in m.iter_mut().zip(a) {
        for (j, out) in row.iter_mut().enumerate() {
            *out = (0..3).map(|k| a[k] * b[k][j]).sum::<f64>();
        }
        row[3] += a[3];
    }
    m
}
fn translate([x, y, z]: [f64; 3]) -> Matrix {
    [[1., 0., 0., x], [0., 1., 0., y], [0., 0., 1., z]]
}
fn scaling([x, y, z]: [f64; 3]) -> Matrix {
    [[x, 0., 0., 0.], [0., y, 0., 0.], [0., 0., z, 0.]]
}
fn rotation(v: &[f32]) -> Matrix {
    let [x, y, z, angle] = match v {
        [x, y, z, a, ..] => [*x, *y, *z, *a].map(f64::from),
        _ => return IDENTITY,
    };
    let n = (x * x + y * y + z * z).sqrt();
    if !(n > 0.) {
        return IDENTITY;
    }
    let [x, y, z] = [x / n, y / n, z / n];
    let (s, c) = angle.sin_cos();
    let t = 1. - c;
    [
        [t * x * x + c, t * x * y - s * z, t * x * z + s * y, 0.],
        [t * x * y + s * z, t * y * y + c, t * y * z - s * x, 0.],
        [t * x * z - s * y, t * y * z + s * x, t * z * z + c, 0.],
    ]
}
fn shift(n: &Node<'_>, unit: f64) -> Matrix {
    translate(n.vector("translation", 0.).map(|v| v * unit))
}
/// `unit` applies to lengths, not to factors.
fn transform(n: &Node<'_>, scale: &str, unit: f64) -> Matrix {
    let center = n.vector("center", 0.).map(|v| v * unit);
    let orient = n.floats("scaleOrientation");
    let mut back = [0f32; 4];
    if let [x, y, z, a, ..] = orient {
        back = [*x, *y, *z, -*a];
    }
    [
        translate(center),
        rotation(n.floats("rotation")),
        rotation(orient),
        scaling(n.vector(scale, 1.)),
        rotation(&back),
        translate(center.map(|v| -v)),
    ]
    .iter()
    .fold(shift(n, unit), |m, next| times(&m, next))
}

#[derive(Clone)]
struct State {
    matrix: Matrix,
    // VRML 1.0 properties apply to every later sibling.
    coordinates: Option<usize>,
    material: Option<usize>,
    binding: Option<usize>,
    hints: Option<usize>,
}

enum Paint<'a> {
    One([u8; 4]),
    /// Palette, optional indirection, one entry per corner (else per face).
    Each(Vec<[u8; 4]>, &'a [i32], bool),
}

struct Builder<'n, 'a> {
    nodes: &'n [Node<'a>],
    prototypes: &'n BTreeSet<&'a str>,
    old: bool, // VRML 1.0
    unit: f64,
    visits: usize,
    out: Mesh,
    remap: Vec<u32>,
}

fn byte(v: f32) -> u8 {
    (v * 255.).round() as u8 // saturates; NaN becomes 0
}
fn palette(n: Option<&Node<'_>>) -> Vec<[u8; 4]> {
    let grey = [0.8f32; 3];
    let Some(n) = n else {
        return vec![[byte(grey[0]), byte(grey[1]), byte(grey[2]), 255]];
    };
    let clear = n.floats("transparency");
    let mut diffuse = n.floats("diffuseColor");
    // Some exporters describe a plain colour as pure emission.
    let glow = n.floats("emissiveColor");
    if !diffuse.is_empty() && diffuse.iter().all(|&v| v == 0.) && glow.iter().any(|&v| v > 0.) {
        diffuse = glow;
    }
    if diffuse.len() < 3 {
        diffuse = &grey;
    }
    let alpha = |i: usize| 1. - clear.get(i).or(clear.first()).copied().unwrap_or(0.);
    diffuse
        .chunks_exact(3)
        .enumerate()
        .map(|(i, c)| [byte(c[0]), byte(c[1]), byte(c[2]), byte(alpha(i))])
        .collect()
}

impl<'n, 'a> Builder<'n, 'a> {
    fn walk(&mut self, id: usize, state: &mut State, depth: usize) -> Result<(), String> {
        self.visits += 1;
        if self.visits > MAX_VISITS || depth > MAX_NESTING {
            return Err("the scene repeats too many nodes".into());
        }
        let nodes = self.nodes;
        let node = &nodes[id];
        match node.kind {
            "Transform" if self.old && node.nodes(CHILDREN).is_empty() => {
                state.matrix = times(&state.matrix, &transform(node, "scaleFactor", self.unit))
            }
            "Translation" => state.matrix = times(&state.matrix, &shift(node, self.unit)),
            "Rotation" => state.matrix = times(&state.matrix, &rotation(node.floats("rotation"))),
            "Scale" => {
                state.matrix = times(&state.matrix, &scaling(node.vector("scaleFactor", 1.)))
            }
            "MatrixTransform" => {
                // Row vectors: translation is in the last row.
                if let Ok(v) = <&[f32; 16]>::try_from(node.floats("matrix")) {
                    let at = |r: usize, c: usize| f64::from(v[4 * c + r]);
                    let unit = self.unit;
                    let m = [0, 1, 2].map(|r| [at(r, 0), at(r, 1), at(r, 2), unit * at(r, 3)]);
                    state.matrix = times(&state.matrix, &m);
                }
            }
            "Coordinate3" => state.coordinates = Some(id),
            "Material" => state.material = Some(id),
            "MaterialBinding" => state.binding = Some(id),
            "ShapeHints" => state.hints = Some(id),
            "Shape" => {
                let mut inner = state.clone();
                let look = node.nodes("appearance").first();
                let material = look.and_then(|&a| nodes[a].nodes("material").first());
                inner.material = material.copied();
                for &g in node.nodes("geometry") {
                    self.geometry(g, &inner)?;
                }
            }
            "Transform" | "Group" | "Anchor" | "Collision" | "Billboard" | "Separator"
            | "TransformSeparator" | "WWWAnchor" | "Switch" | "LOD" | "LevelOfDetail" => {
                let mut inner = state.clone();
                if node.kind == "Transform" {
                    inner.matrix = times(&inner.matrix, &transform(node, "scale", self.unit));
                    let scale = node.vector("scale", 1.);
                    if depth == 0 && scale.iter().any(|v| (v - 1.).abs() > OWN_SCALE) {
                        self.unit = 1.;
                    }
                }
                let mut list = node.nodes(CHILDREN);
                if node.kind == "Switch" {
                    let choice = node.nodes("choice");
                    if !choice.is_empty() {
                        list = choice;
                    }
                    let pick = node.number("whichChoice", node.number("whichChild", -1.));
                    // -3 is "all" in VRML 1.0; -1 shows nothing.
                    if pick >= 0. {
                        list = list.get(pick as usize..).unwrap_or(&[]);
                        list = &list[..list.len().min(1)];
                    } else if pick != -3. {
                        list = &[];
                    }
                } else if matches!(node.kind, "LOD" | "LevelOfDetail") {
                    let level = node.nodes("level");
                    list = if level.is_empty() { list } else { level };
                    list = &list[..list.len().min(1)]; // finest first
                }
                for &child in list {
                    self.walk(child, &mut inner, depth + 1)?;
                }
                // In VRML 1.0 only separators keep changes to themselves.
                if self.old && matches!(node.kind, "Group" | "Switch") {
                    *state = inner;
                } else if node.kind == "TransformSeparator" {
                    inner.matrix = state.matrix;
                    *state = inner;
                }
            }
            _ => self.geometry(id, state)?,
        }
        Ok(())
    }

    fn geometry(&mut self, id: usize, state: &State) -> Result<(), String> {
        let nodes = self.nodes;
        let node = &nodes[id];
        let mut colors = palette(state.material.map(|m| &nodes[m]));
        let first = colors[0];
        match node.kind {
            "IndexedFaceSet" => {
                let coord = node.nodes("coord").first().copied().or(state.coordinates);
                let Some(coord) = coord else { return Ok(()) };
                let points = nodes[coord].floats("point");
                let mut paint = Paint::One(first);
                if let Some(&c) = node.nodes("color").first() {
                    let list = nodes[c].floats("color");
                    let alpha = first[3];
                    let list: Vec<_> = list
                        .chunks_exact(3)
                        .map(|c| [byte(c[0]), byte(c[1]), byte(c[2]), alpha])
                        .collect();
                    let corner = !node.is("colorPerVertex", "FALSE");
                    if !list.is_empty() {
                        paint = Paint::Each(list, node.ints("colorIndex"), corner);
                    }
                } else if self.old && colors.len() > 1 {
                    let value = state.binding.and_then(|b| nodes[b].get("value"));
                    if let Some(Value::Word(w)) = value {
                        let index = node.ints("materialIndex");
                        if w.starts_with("PER_FACE") {
                            paint = Paint::Each(std::mem::take(&mut colors), index, false);
                        } else if w.starts_with("PER_VERTEX") {
                            paint = Paint::Each(std::mem::take(&mut colors), index, true);
                        }
                    }
                }
                let clockwise = state
                    .hints
                    .is_some_and(|h| nodes[h].is("vertexOrdering", "CLOCKWISE"));
                let flip = clockwise || node.is("ccw", "FALSE");
                self.faces(points, node.ints("coordIndex"), flip, &paint, &state.matrix)?;
            }
            "Box" | "Cube" => {
                let [mut x, mut y, mut z] = node.vector("size", 2.);
                if node.kind == "Cube" {
                    x = node.number("width", 2.);
                    y = node.number("height", 2.);
                    z = node.number("depth", 2.);
                }
                let m = times(&state.matrix, &scaling([x / 2., y / 2., z / 2.]));
                let points: Vec<f32> = (0..8usize)
                    .flat_map(|i| [i & 1, i >> 1 & 1, i >> 2].map(|b| b as f32 * 2. - 1.))
                    .collect();
                const SIDES: [i32; 30] = [
                    0, 2, 3, 1, -1, 4, 5, 7, 6, -1, 0, 1, 5, 4, -1, 2, 6, 7, 3, -1, 0, 4, 6, 2, -1,
                    1, 3, 7, 5, -1,
                ];
                self.faces(&points, &SIDES, false, &Paint::One(first), &m)?;
            }
            "Cylinder" | "Cone" | "Sphere" => {
                let radius = node.number(
                    if node.kind == "Cone" {
                        "bottomRadius"
                    } else {
                        "radius"
                    },
                    1.,
                );
                let half = node.number("height", 2.) / 2.;
                // Profile from bottom to top as (radius, height) of each ring.
                let (rings, m): (Vec<(f64, f64)>, _) = match node.kind {
                    "Cylinder" => (vec![(1., -1.), (1., 1.)], [radius, half, radius]),
                    "Cone" => (vec![(1., -1.), (0., 1.)], [radius, half, radius]),
                    _ => (
                        (0..=SEGMENTS / 2)
                            .map(|i| i as f64 * std::f64::consts::TAU / SEGMENTS as f64)
                            .map(|a| (a.sin(), -a.cos()))
                            .collect(),
                        [radius; 3],
                    ),
                };
                let mut points = Vec::new();
                for (r, y) in &rings {
                    for i in 0..SEGMENTS {
                        let a = i as f64 * std::f64::consts::TAU / SEGMENTS as f64;
                        points.extend([(r * a.sin()) as f32, *y as f32, (r * a.cos()) as f32]);
                    }
                }
                let n = SEGMENTS as i32;
                let mut index: Vec<i32> = Vec::new();
                for ring in 0..rings.len() as i32 - 1 {
                    for i in 0..n {
                        let (a, b) = (ring * n + i, ring * n + (i + 1) % n);
                        index.extend([a, b, b + n, a + n, -1]);
                    }
                }
                index.extend((0..n).rev().chain([-1]));
                index.extend(((rings.len() as i32 - 1) * n..rings.len() as i32 * n).chain([-1]));
                let m = times(&state.matrix, &scaling(m));
                self.faces(&points, &index, false, &Paint::One(first), &m)?;
            }
            "Extrusion" | "ElevationGrid" | "Text" | "AsciiText" | "Inline" | "WWWInline" => {
                self.out.skipped.insert(node.kind.to_owned());
            }
            kind if self.prototypes.contains(kind) => {
                self.out.skipped.insert("PROTO".to_owned());
            }
            // Lines and points carry no surface; the rest is not geometry.
            _ => (),
        }
        Ok(())
    }

    fn faces(
        &mut self,
        points: &[f32],
        index: &[i32],
        flip: bool,
        paint: &Paint<'_>,
        matrix: &Matrix,
    ) -> Result<(), String> {
        let count = points.len() / 3;
        if index.is_empty() || count == 0 {
            return Ok(());
        }
        self.visits += (index.len() + count) / 1024;
        let m = matrix;
        let det = m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
            - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
        let flip = flip ^ (det < 0.);
        let unit = self.unit;
        let place = |i: usize| -> Point {
            let p = [0, 1, 2].map(|k| unit * f64::from(points[3 * i + k]));
            [0, 1, 2].map(|r| (m[r][0] * p[0] + m[r][1] * p[1] + m[r][2] * p[2] + m[r][3]) as f32)
        };
        let single = matches!(paint, Paint::One(_));
        if single {
            self.remap.clear();
            self.remap.resize(count, u32::MAX);
        }
        let out = &mut self.out;
        let mut polygon: Vec<u32> = Vec::new();
        let (mut face, mut start) = (0usize, 0usize);
        while start < index.len() {
            let end = index[start..]
                .iter()
                .position(|&i| i < 0)
                .map_or(index.len(), |n| start + n);
            let ids = &index[start..end];
            let ordinal = face;
            let from = start;
            start = end + 1;
            if ids.is_empty() {
                continue;
            }
            face += 1;
            if ids.len() < 3 || ids.iter().any(|&i| i as usize >= count) {
                out.bad_faces += usize::from(ids.len() >= 3);
                continue;
            }
            polygon.clear();
            for (k, &i) in ids.iter().enumerate() {
                let i = i as usize;
                let color = match paint {
                    Paint::One(c) => {
                        if self.remap[i] != u32::MAX {
                            polygon.push(self.remap[i]);
                            continue;
                        }
                        *c
                    }
                    Paint::Each(list, indirect, corner) => {
                        let slot = match (corner, indirect.is_empty()) {
                            (true, false) => indirect.get(from + k).copied(),
                            (true, true) => Some(i as i32),
                            (false, false) => indirect.get(ordinal).copied(),
                            (false, true) => i32::try_from(ordinal).ok(),
                        };
                        let slot = slot.and_then(|s| usize::try_from(s).ok());
                        slot.and_then(|s| list.get(s)).copied().unwrap_or(list[0])
                    }
                };
                let id = u32::try_from(out.positions.len()).map_err(|_| "too many vertices")?;
                out.positions.push(place(i));
                out.colors.push(color);
                if single {
                    self.remap[i] = id;
                }
                polygon.push(id);
            }
            if flip {
                polygon.reverse();
            }
            if !fill(&polygon, &out.positions, &mut out.triangles) {
                out.bad_faces += 1;
            }
            if out.triangles.len() > MAX_TRIANGLES {
                return Err("the model has too many triangles".into());
            }
        }
        Ok(())
    }
}

/// False when the outline cannot be filled. A face without area is not an error.
fn fill(polygon: &[u32], points: &[Point], out: &mut Vec<[u32; 3]>) -> bool {
    if let [a, b, c] = *polygon {
        out.push([a, b, c]);
        return true;
    }
    let p = |i: usize| points[polygon[i % polygon.len()] as usize].map(f64::from);
    let turn = |i: usize| {
        let (a, b, c) = (p(i), p(i + 1), p(i + 2));
        super::cross(super::sub(b, a), super::sub(c, b))
    };
    let n = polygon.len();
    let origin = p(0);
    let normal = (1..n - 1).fold([0.; 3], |sum: [f64; 3], i| {
        let v = super::cross(super::sub(p(i), origin), super::sub(p(i + 1), origin));
        [0, 1, 2].map(|k| sum[k] + v[k])
    });
    let area = super::dot(normal, normal).sqrt();
    if !area.is_finite() {
        return false;
    }
    let reach = (1..n)
        .map(|i| super::sub(p(i), origin))
        .map(|d| super::dot(d, d))
        .fold(0., f64::max);
    if area <= (1e-6 * reach).max(1e-10) {
        return true; // collapsed to a line or point
    }
    // Every corner turns the same way and the outline goes round once.
    let slack = -1e-6 * area * area;
    let convex = (0..n).all(|i| super::dot(turn(i), normal) >= slack)
        && (1..n - 1).all(|i| {
            let v = super::cross(super::sub(p(i), origin), super::sub(p(i + 1), origin));
            super::dot(v, normal) >= slack
        });
    if convex {
        out.extend((1..n - 1).map(|i| [polygon[0], polygon[i], polygon[i + 1]]));
        return true;
    }
    crate::obj::polygon(polygon, points, out).is_ok()
}

pub fn read(text: &[u8]) -> Result<Mesh, String> {
    let text = text.strip_prefix(b"\xef\xbb\xbf").unwrap_or(text);
    let head = &text[..text.len().min(64)];
    if !head.trim_ascii_start().starts_with(b"#VRML") {
        return Err("not a VRML file".into());
    }
    let old = head.windows(4).any(|w| w == b"V1.0");
    let mut parser = Parser {
        text,
        at: 0,
        nodes: Vec::new(),
        names: HashMap::new(),
        prototypes: BTreeSet::new(),
    };
    let mut roots = Vec::new();
    while let Some(b) = parser.peek() {
        let before = parser.at;
        if b == b'"' {
            parser.string();
        } else if matches!(b, b'{' | b'[' | b'(') {
            parser.skip_group()?;
        } else {
            roots.extend(parser.node(0)?);
        }
        parser.at += usize::from(parser.at == before);
    }
    let mut builder = Builder {
        nodes: &parser.nodes,
        prototypes: &parser.prototypes,
        old,
        unit: UNIT,
        visits: 0,
        out: Mesh::default(),
        remap: Vec::new(),
    };
    let mut state = State {
        matrix: IDENTITY,
        coordinates: None,
        material: None,
        binding: None,
        hints: None,
    };
    for root in roots {
        builder.walk(root, &mut state, 0)?;
    }
    Ok(builder.out)
}

#[cfg(test)]
mod tests;
