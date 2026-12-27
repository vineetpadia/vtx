use super::super::{Contact, Fill, Kind, Object, Stackup, TextStyle};
use super::flat::{area, cross, P};
use super::*;
use std::{f64::consts::PI, sync::Arc};

const LAYERS: [&str; 9] = [
    "F.Cu",
    "In1.Cu",
    "In2.Cu",
    "B.Cu",
    "F.Mask",
    "B.Mask",
    "F.SilkS",
    "B.SilkS",
    "Edge.Cuts",
];
const EDGE: usize = 8;

fn mm(v: f64) -> i64 {
    (v * MM).round() as i64
}
fn at(x: f64, y: f64) -> Pt {
    [mm(x), mm(y)]
}
fn object(kind: Kind, layers: &[usize], shapes: Vec<Shape>) -> Object {
    Object {
        uuid: None,
        contour: 0,
        kind,
        layers: layers.to_vec(),
        net: 0,
        component: None,
        contact: None,
        fill: Fill::None,
        secondary: false,
        width: mm(0.1),
        drill: None,
        shapes,
    }
}
fn lines(points: &[(f64, f64)]) -> Vec<Shape> {
    let next = points.iter().cycle().skip(1);
    points
        .iter()
        .zip(next)
        .map(|(a, b)| Shape::Stroke(at(a.0, a.1), at(b.0, b.1), mm(0.1)))
        .collect()
}
fn drilled(
    kind: Kind,
    contact: &str,
    layers: &[usize],
    ends: [Pt; 2],
    drill: f64,
    size: f64,
) -> Object {
    let mut o = object(
        kind,
        layers,
        vec![Shape::Stroke(ends[0], ends[1], mm(size))],
    );
    o.drill = Some((ends[0], ends[1], mm(drill)));
    o.contact = Some(Arc::new(Contact {
        kind: contact.into(),
        at: ends[0],
        ..Default::default()
    }));
    o
}
/// 40 x 30 mm with its corner at (100, 50).
fn board(objects: Vec<Object>) -> Board {
    let mut all = vec![object(
        Kind::Graphic,
        &[EDGE],
        lines(&[(100., 50.), (140., 50.), (140., 80.), (100., 80.)]),
    )];
    all.extend(objects);
    Board {
        layers: LAYERS.map(String::from).to_vec(),
        objects: all,
        ..Default::default()
    }
}
fn solid(board: &Board) -> Solid {
    let options = Options {
        inner_copper: true,
        ..Default::default()
    };
    let solid = build(board, &options, &AtomicBool::new(false)).unwrap();
    solid.parts.iter().for_each(|p| closed(&p.name, &p.mesh));
    solid
}
impl Solid {
    fn part(&self, name: &str) -> &Mesh {
        let part = self.parts.iter().find(|p| p.name == name);
        &part
            .unwrap_or_else(|| panic!("no {name}: {:?}", self.warnings))
            .mesh
    }
}

/// Every directed edge has exactly one opposite.
fn closed(name: &str, mesh: &Mesh) {
    let mut edges: Vec<[u32; 2]> = mesh
        .triangles
        .iter()
        .flat_map(|&[a, b, c]| [[a, b], [b, c], [c, a]])
        .collect();
    edges.sort_unstable();
    assert!(
        edges.windows(2).all(|w| w[0] != w[1]),
        "{}: repeated edge",
        name
    );
    for &[a, b] in &edges {
        assert!((a as usize) < mesh.positions.len());
        assert!(edges.binary_search(&[b, a]).is_ok(), "{}: open edge", name);
    }
}
fn volume(mesh: &Mesh) -> f64 {
    let o = mesh.positions[0].map(f64::from);
    mesh.triangles
        .iter()
        .map(|t| {
            let [a, b, c] = t.map(|i| {
                let p = mesh.positions[i as usize];
                [0, 1, 2].map(|k| p[k] as f64 - o[k])
            });
            a[0] * (b[1] * c[2] - b[2] * c[1])
                + a[1] * (b[2] * c[0] - b[0] * c[2])
                + a[2] * (b[0] * c[1] - b[1] * c[0])
        })
        .sum::<f64>()
        / 6.
}
fn range(mesh: &Mesh, axis: usize) -> [f64; 2] {
    let v = mesh.positions.iter().map(|p| p[axis] as f64);
    [
        v.clone().fold(f64::MAX, f64::min),
        v.fold(f64::MIN, f64::max),
    ]
}
fn near(a: f64, b: f64, tolerance: f64) {
    assert!(
        (a - b).abs() <= tolerance,
        "{} is not {} +- {}",
        a,
        b,
        tolerance
    );
}
// What chords of up to 5 um error can take from a circle.
fn chords(radius: f64) -> f64 {
    2. * PI * radius * 0.005
}

#[test]
fn board_with_cutout_hole_and_slot() {
    let mut o = vec![object(
        Kind::Graphic,
        &[EDGE],
        lines(&[(110., 60.), (110., 65.), (120., 65.), (120., 60.)]),
    )];
    o.push(drilled(
        Kind::Pad,
        "np_thru_hole",
        &[0, 1, 2, 3, 4, 5],
        [at(130., 70.); 2],
        3.2,
        3.2,
    ));
    o.push(drilled(
        Kind::Pad,
        "thru_hole",
        &[0, 1, 2, 3, 4, 5],
        [at(104., 74.), at(107., 74.)],
        1.,
        2.,
    ));
    let s = solid(&board(o));
    assert_eq!(s.warnings, [""; 0]);
    let holes = 50. + PI * 1.6 * 1.6 + (PI * 0.25 + 3.);
    let t = 1.6 - 2. * 0.045;
    let body = s.part("Substrate");
    near(
        volume(body),
        (1200. - holes) * t,
        (chords(1.6) + chords(0.5)) * t,
    );
    for (axis, [lo, hi]) in [[100., 140.], [-80., -50.], [0., t]]
        .iter()
        .copied()
        .enumerate()
    {
        let [a, b] = range(body, axis);
        near(a, lo, 1e-5);
        near(b, hi, 1e-5);
    }
    near(s.top as f64, t + 0.035, 1e-6);
    near(s.bottom as f64, -0.035, 1e-6);
    // Only the slot is plated, and the bare pad of the other leaves no copper.
    let wall = 0.025;
    let ring = PI * (0.25 - (0.5 - wall) * (0.5 - wall)) + 2. * 3. * wall;
    near(volume(s.part("Plated holes")), ring * (t + 0.07), 0.02);
    let pad = PI + 6. - (PI * 0.25 + 3.);
    near(volume(s.part("F.Cu")), pad * 0.035, chords(1.) * 0.035);
    near(range(s.part("F.Cu"), 0)[0], 103., 1e-4);
    // Openings around both, down to just inside the substrate.
    let mask = 1200. - 50. - (PI + 6.) - PI * 1.6 * 1.6;
    near(volume(s.part("F.Mask")), mask * (0.045 + SINK), 0.02);
}

#[test]
fn sides_and_orientation() {
    let rect = |layers: &[usize]| {
        object(
            Kind::Pad,
            layers,
            vec![Shape::Rect {
                center: at(105., 60.),
                size: at(4., 2.),
                angle: 30.,
                radius: 0,
            }],
        )
    };
    let s = solid(&board(vec![rect(&[0]), rect(&[3, 5])]));
    let t = 1.51;
    for (name, z) in [("F.Cu", [t, t + 0.035]), ("B.Cu", [-0.035, 0.])] {
        let m = s.part(name);
        near(volume(m), 8. * 0.035, 1e-4); // positive: outward on either side
        let [a, b] = range(m, 2);
        near(a, z[0], 1e-6);
        near(b, z[1], 1e-6);
        near(range(m, 1)[0] + range(m, 1)[1], -120., 1e-4);
        // Counterclockwise with Y up: the right end is the higher one.
        let right = m
            .positions
            .iter()
            .fold([0f32; 3], |a, &b| if b[0] > a[0] { b } else { a });
        assert!(right[1] > -60.);
        for t in &m.triangles {
            let [a, b, c] = t.map(|i| m.positions[i as usize]);
            if a[2] == b[2] && b[2] == c[2] {
                let up = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
                assert_eq!(up > 0., (a[2] as f64 - z[1]).abs() < 1e-6);
            }
        }
    }
    near(volume(s.part("F.Mask")), 1200. * (0.045 + SINK), 0.01);
    near(volume(s.part("B.Mask")), 1192. * (0.045 + SINK), 0.01);
}

fn stackup() -> Vec<Stackup> {
    let row = |name: &str, kind: &str, t: f64, color: &str| Stackup {
        name: name.into(),
        kind: kind.into(),
        thickness: mm(t),
        color: color.into(),
    };
    vec![
        row("F.SilkS", "Top Silk Screen", 0., "Black"),
        row("F.Mask", "Top Solder Mask", 0.02, "#102030"),
        row("F.Cu", "copper", 0.05, ""),
        row("dielectric 1", "prepreg", 0.2, ""),
        row("In1.Cu", "copper", 0.03, ""),
        row("dielectric 2", "core", 1., ""),
        row("In2.Cu", "copper", 0.03, ""),
        row("dielectric 3", "prepreg", 0.2, ""),
        row("B.Cu", "copper", 0.05, ""),
        row("B.Mask", "Bottom Solder Mask", 0.02, "Blue"),
    ]
}

#[test]
fn stacked_blind_and_buried_vias() {
    let p = [at(120., 65.); 2];
    let via = |kind, layers: &[usize]| drilled(Kind::Via, kind, layers, p, 0.4, 0.8);
    let mut b = board(vec![
        via("blind", &[0, 1]),
        via("buried", &[1, 2]),
        via("blind", &[2, 3]),
        drilled(
            Kind::Via,
            "through",
            &[0, 1, 2, 3],
            [at(130., 65.); 2],
            0.4,
            0.8,
        ),
    ]);
    b.stackup = stackup();
    let s = solid(&b);
    assert_eq!(s.warnings, [""; 0]);
    let hole = PI * 0.04;
    let t = 1.46;
    // Together the three are one hole through everything but no single one is.
    near(
        volume(s.part("Substrate")),
        (1200. - 2. * hole) * t,
        chords(0.4) * t,
    );
    let [ring, disk] = [PI * 0.16 - hole, PI * 0.16];
    for (name, landed, height) in [
        ("F.Cu", ring, 0.05),
        ("In1.Cu", ring, 0.03), // drilled by the buried one
        ("In2.Cu", ring, 0.03),
        ("B.Cu", ring, 0.05),
    ] {
        near(
            volume(s.part(name)),
            (ring + landed) * height,
            2. * chords(0.4) * height,
        );
    }
    near(range(s.part("In1.Cu"), 2)[1], 1.26, 1e-6);
    let mask = s.parts.iter().find(|p| p.name == "F.Mask").unwrap();
    assert_eq!(mask.color, [0x10, 0x20, 0x30, 212]);
    near(range(&mask.mesh, 2)[1], 1.46 + 0.07, 1e-6);

    // One blind via alone: a pocket with a copper floor on intact copper.
    let mut b = board(vec![via("blind", &[0, 1])]);
    b.stackup = stackup();
    let s = solid(&b);
    near(volume(s.part("Substrate")), 1200. * t - hole * 0.2, 0.002);
    near(volume(s.part("In1.Cu")), disk * 0.03, chords(0.4) * 0.03);
    assert!(s.parts.iter().all(|p| p.name != "B.Cu"));
    let cup = s.part("Plated holes");
    let [lo, hi] = range(cup, 2);
    near(lo, 1.26, 1e-6);
    near(hi, 1.51, 1e-6);
    let bore = PI * 0.175 * 0.175;
    near(volume(cup), hole * 0.25 - bore * 0.225, 0.001);
}

#[test]
fn crowded_holes_stay_closed() {
    let hole = |kind, x: f64, y: f64| drilled(Kind::Pad, kind, &[0, 3], [at(x, y); 2], 1., 1.6);
    let mut blind = drilled(Kind::Via, "blind", &[0, 1], [at(120., 60.6); 2], 0.4, 0.8);
    blind.contact = Some(Arc::new(Contact {
        kind: "blind".into(),
        ..Default::default()
    }));
    let b = board(vec![
        hole("thru_hole", 100., 60.), // castellated
        hole("thru_hole", 120., 60.),
        hole("thru_hole", 120.6, 60.), // overlapping
        hole("np_thru_hole", 140., 80.),
        blind,
    ]);
    let s = solid(&b);
    assert_eq!(s.warnings.len(), 1, "{:?}", s.warnings);
    near(range(s.part("Plated holes"), 0)[0], 100., 1e-4);
    near(range(s.part("F.Cu"), 0)[0], 99.2, 1e-4);
    let options = Options {
        clip_copper: true,
        ..Default::default()
    };
    let clipped = build(&b, &options, &AtomicBool::new(false)).unwrap();
    closed("F.Cu", clipped.part("F.Cu"));
    near(range(clipped.part("F.Cu"), 0)[0], 100., 1e-4);
    // A half, two sharing a lens, and a quarter in the corner.
    let lens = 0.5 * 0.6f64.acos() - 0.3 * 0.8;
    let holes = PI * 0.25 * 2.75 - lens;
    near(
        volume(s.part("Substrate")),
        (1200. - holes) * 1.51,
        4. * chords(0.5) * 1.51,
    );
}

#[test]
fn silkscreen_is_clipped() {
    let text = Shape::Text {
        at: at(101., 60.),
        size: at(1., 1.),
        angle: 0.,
        mirror: false,
        style: TextStyle::default(),
        text: "HELLO".into(),
    };
    let bar = Shape::Stroke(at(90., 70.), at(150., 70.), mm(2.));
    let s = solid(&board(vec![
        object(Kind::Text, &[6], vec![text]),
        object(Kind::Graphic, &[6], vec![bar]),
        drilled(
            Kind::Pad,
            "thru_hole",
            &[0, 3, 4, 5],
            [at(120., 70.); 2],
            1.,
            1.6,
        ),
    ]));
    let ink = s.part("F.Silkscreen");
    let [lo, hi] = range(ink, 0);
    near(lo, 100., 1e-4);
    near(hi, 140., 1e-4);
    let [lo, hi] = range(ink, 2);
    near(lo, 1.51 + 0.045, 1e-6);
    near(hi, 1.51 + 0.055, 1e-6);
    let bar = 80. - PI * 0.64;
    assert!(volume(ink) > bar * 0.01);
    near(volume(ink), bar * 0.01, 0.03);
}

fn outlined(objects: Vec<Object>) -> (f64, Vec<String>) {
    let mut b = board(objects);
    b.objects.remove(0);
    let s = solid(&b);
    let body = s.parts.iter().find(|p| p.role == Role::Substrate);
    (body.map_or(0., |p| volume(&p.mesh) / 1.51), s.warnings)
}
fn edge(shape: Shape) -> Object {
    object(Kind::Graphic, &[EDGE], vec![shape])
}

#[test]
fn outlines_are_chained() {
    let line = |a: [f64; 2], b: [f64; 2]| edge(Shape::Stroke(at(a[0], a[1]), at(b[0], b[1]), 1));
    let arc = |a: [f64; 2], m: [f64; 2], b: [f64; 2]| {
        edge(Shape::Arc(
            at(a[0], a[1]),
            at(m[0], m[1]),
            at(b[0], b[1]),
            1,
        ))
    };
    let d = 0.5f64.sqrt();
    let stadium = |gap: f64| {
        vec![
            line([10., 0.], [0., 0.]),
            arc([10., 2.], [10. + d, 1. + d], [10. + 1., 1.]),
            line([0., 2.], [10., 2. + gap]),
            arc([0., 0.], [-1., 1.], [0., 2.]),
            line([10., 0.], [0., 0.]), // again
            arc([10., 0.], [10. + d, 1. - d], [11., 1.]),
        ]
    };
    let (area, warnings) = outlined(stadium(0.));
    near(area, 20. + PI, chords(1.));
    assert_eq!(warnings, [""; 0]);
    let (area, warnings) = outlined(stadium(0.03));
    near(area, 20. + PI, 0.2);
    assert!(warnings[0].contains("0.030 mm"), "{:?}", warnings);
    // Too far apart: the bounding box, and say so.
    let (area, warnings) = outlined(stadium(0.5));
    near(area, 12. * 2.5, 1e-3);
    assert!(warnings[0].contains("not closed"), "{:?}", warnings);

    let rect = |x: f64, y: f64, w: f64, h: f64| {
        object(
            Kind::Footprint,
            &[EDGE],
            lines(&[(x, y), (x + w, y), (x + w, y + h), (x, y + h)]),
        )
    };
    let circle = |x: f64, r: f64| {
        object(
            Kind::Graphic,
            &[EDGE],
            vec![
                Shape::Arc(at(x - r, 5.), at(x, 5. - r), at(x + r, 5.), 1),
                Shape::Arc(at(x + r, 5.), at(x, 5. + r), at(x - r, 5.), 1),
            ],
        )
    };
    // Two boards, one with a cutout, drawn twice, around an island.
    let (area, warnings) = outlined(vec![
        rect(0., 0., 10., 10.),
        rect(20., 0., 10., 10.),
        circle(5., 4.),
        circle(5., 4.),
        circle(5., 1.),
    ]);
    near(area, 200. - 16. * PI + PI, chords(5.));
    assert_eq!(warnings, [""; 0]);
    // A divided panel with a stray line inside.
    let (area, warnings) = outlined(vec![
        rect(0., 0., 10., 10.),
        rect(10., 0., 10., 10.),
        line([2., 2.], [3., 3.]),
    ]);
    near(area, 200., 1e-3);
    assert_eq!(warnings.len(), 2, "{:?}", warnings);
    // Nothing but copper.
    let (area, warnings) = outlined(vec![object(
        Kind::Track,
        &[0],
        vec![Shape::Stroke(at(0., 0.), at(9., 0.), mm(1.))],
    )]);
    near(area, 10., 1e-3);
    assert_eq!(warnings.len(), 1);
    assert_eq!(outlined(vec![]).0, 0.);
}

struct Random(u64);
impl Random {
    fn below(&mut self, n: i64) -> i64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as i64 % n
    }
}

fn tiled(contours: &Contours) {
    let t = sweep::triangulate(&contours.points, &contours.ends, &AtomicBool::new(false));
    let t = t.unwrap().expect("no triangulation");
    let sizes = t.iter().map(|t| {
        let [a, b, c] = t.map(|i| contours.points[i as usize]);
        cross(a, b, c) as i128
    });
    assert!(sizes.clone().all(|s| s >= 0));
    assert_eq!(sizes.sum::<i128>(), contours.iter().map(area).sum::<i128>());
}

#[test]
fn sweep_handles_contacts() {
    let shape = |parts: &[&[P]]| {
        let mut c = Contours::default();
        for part in parts {
            c.points.extend_from_slice(part);
            c.ends.push(c.points.len() as u32);
        }
        tiled(&c);
    };
    // Corner to corner, a corner on an edge, and holes doing the same.
    shape(&[
        &[[0, 0], [4, 0], [4, 4], [0, 4]],
        &[[4, 4], [8, 4], [8, 8], [4, 8]],
    ]);
    shape(&[
        &[[0, 0], [9, 0], [9, 9], [0, 9]],
        &[[9, 4], [12, 1], [12, 7]],
    ]);
    shape(&[
        &[[0, 0], [9, 0], [9, 9], [0, 9]],
        &[[0, 4], [3, 6], [3, 2]],
        &[[3, 6], [6, 8], [6, 6]],
        &[[5, 0], [4, 2], [6, 2]],
        &[[9, 9], [9, 7], [7, 8]],
    ]);
    // An island in a hole in a board, all touching in one point.
    shape(&[
        &[[0, 0], [20, 0], [10, 20], [-10, 20]],
        &[[0, 0], [-6, 18], [10, 16]],
        &[[0, 0], [6, 14], [0, 14]],
    ]);
    // Bridged hole, as KiCad stores fills.
    shape(&[&[
        [0, 0],
        [9, 0],
        [9, 9],
        [0, 9],
        [0, 4],
        [3, 4],
        [5, 6],
        [5, 2],
        [3, 4],
        [0, 4],
    ]]);
}

#[test]
fn booleans_triangulate_exactly() {
    let mut random = Random(0x9e3779b97f4a7c15);
    let cancel = AtomicBool::new(false);
    for round in 0..400 {
        // A small range forces contacts, collinear edges and snapping.
        let span = [12, 40, 3000, 1_000_000_000][round % 4];
        let mut sets = [Contours::default(), Contours::default()];
        for (i, set) in sets.iter_mut().enumerate() {
            for _ in 0..random.below(30) + 1 {
                let n = 3 + random.below(4) * (1 - i as i64);
                for _ in 0..n {
                    let p = [0, 1].map(|_| (random.below(span) - span / 2) as i32);
                    set.points.push(p);
                }
                if set.close() {
                    region::settle(set, &cancel).unwrap();
                }
            }
        }
        for rule in [Rule::Difference, Rule::Intersect, Rule::Union] {
            let out = boolean(&sets[0], &sets[1], rule, &cancel).unwrap();
            tiled(&out);
            let mesh = extrude(Frame([0; 2]), &out, [0., 1.], &cancel).unwrap();
            closed("random", &mesh);
        }
    }
}

#[test]
fn nonsense_is_survived() {
    let mut random = Random(42);
    for _ in 0..60 {
        let mut objects = Vec::new();
        for _ in 0..40 {
            let far = [1, 1000, 1 << 24, 1 << 40, i64::MAX / 2][random.below(5) as usize];
            let mut p = || [0, 1].map(|_| random.below(2 * far) - far);
            let [a, b, c, d] = [p(), p(), p(), p()];
            let w = [0, 1, -5, 100_000, far][random.below(5) as usize];
            let shape = match random.below(5) {
                0 => Shape::Stroke(a, b, w),
                1 => Shape::Arc(a, b, c, w),
                2 => Shape::Rect {
                    center: a,
                    size: b,
                    angle: w as f64,
                    radius: c[0],
                },
                3 => Shape::Polygon(vec![a, b, c, d, a, c]),
                _ => Shape::Text {
                    at: a,
                    size: b,
                    angle: 0.,
                    mirror: true,
                    style: TextStyle::default(),
                    text: "x{\n".into(),
                },
            };
            let mut o = drilled(
                Kind::Via,
                "blind",
                &[random.below(4) as usize],
                [a, b],
                0.,
                0.,
            );
            o.layers.push(random.below(9) as usize);
            o.drill = Some((a, b, w));
            o.shapes = vec![shape];
            o.width = w;
            objects.push(o);
        }
        solid(&board(objects));
    }
}

#[test]
fn piled_strokes_and_cancelling() {
    let pile = |layers: &[usize], r: f64| {
        let stroke = |i| {
            let (s, c) = (i as f64 * 0.7).sin_cos();
            Shape::Stroke(
                at(120. - r * c, 65. - r * s),
                at(120. + r * c, 65. + r * s),
                mm(0.5),
            )
        };
        object(Kind::Graphic, layers, (0..2000).map(stroke).collect())
    };
    let b = board(vec![pile(&[0, 6], 1.), pile(&[4], 0.25)]);
    let start = std::time::Instant::now();
    let s = solid(&b);
    // Run the full stress case in CI too, but measure the performance
    // budget only with optimizations (the desktop regression job is debug).
    if !cfg!(debug_assertions) {
        assert!(start.elapsed().as_secs() < 10);
    }
    near(volume(s.part("F.Cu")), PI * 1.5625 * 0.035, 0.002);
    near(volume(s.part("F.Silkscreen")), PI * 1.3125 * 0.01, 0.001);
    near(volume(s.part("F.Mask")), (1200. - PI * 0.25) * 0.055, 0.01);
    assert!(build(&b, &Options::default(), &AtomicBool::new(true)).is_err());
}

/// Report on real boards, and with VTX_PCB_OBJ write one for other viewers.
#[test]
#[ignore]
fn fixture() {
    let path = std::env::var_os("VTX_PCB_FIXTURE").expect("set VTX_PCB_FIXTURE");
    let cancel = AtomicBool::new(false);
    let board = super::super::parse(&std::fs::read(path).unwrap(), &cancel).unwrap();
    let options = Options {
        inner_copper: std::env::var_os("VTX_PCB_INNER").is_some(),
        ..Default::default()
    };
    let mut best = f64::MAX;
    let mut result = Solid::default();
    for _ in 0..5 {
        let start = std::time::Instant::now();
        result = build(&board, &options, &cancel).unwrap();
        best = best.min(start.elapsed().as_secs_f64() * 1e3);
    }
    let count: usize = result.parts.iter().map(|p| p.mesh.triangles.len()).sum();
    println!("{best:.1} ms, {count} triangles, {:?}", result.warnings);
    for p in &result.parts {
        println!(
            "  {:14} {:9} {:12.4} mm3",
            p.name,
            p.mesh.triangles.len(),
            volume(&p.mesh)
        );
        closed(&p.name, &p.mesh);
    }
    let Some(path) = std::env::var_os("VTX_PCB_OBJ").map(std::path::PathBuf::from) else {
        return;
    };
    use std::fmt::Write;
    let library = path.with_extension("mtl");
    let (mut obj, mut mtl) = (String::new(), String::new());
    writeln!(
        obj,
        "mtllib {}",
        library.file_name().unwrap().to_str().unwrap()
    )
    .unwrap();
    let mut base = 1;
    for (i, p) in result.parts.iter().enumerate() {
        let [r, g, b, a] = p.color.map(|v| v as f32 / 255.);
        writeln!(mtl, "newmtl m{i}\nKd {r} {g} {b}\nd {a}").unwrap();
        writeln!(obj, "o {}\nusemtl m{i}", p.name).unwrap();
        for [x, y, z] in &p.mesh.positions {
            writeln!(obj, "v {x} {y} {z}").unwrap();
        }
        for t in &p.mesh.triangles {
            let [a, b, c] = t.map(|i| i + base);
            writeln!(obj, "f {a} {b} {c}").unwrap();
        }
        base += p.mesh.positions.len() as u32;
    }
    std::fs::write(&path, obj).unwrap();
    std::fs::write(library, mtl).unwrap();
}

// From the file, not hand-made objects: an untented blind via gets a separate
// mask opening that repeats its drill, and unused rings are not copper.
#[test]
fn mask_opening_of_a_blind_via_does_not_drill_through_the_board() {
    let read = |via: &str| {
        let text = format!(
            r#"(kicad_pcb (version 20260206) (general (thickness 1.6))
            (layers (0 F.Cu signal) (4 In1.Cu signal) (6 In2.Cu signal) (2 B.Cu signal)
                (1 F.Mask user) (3 B.Mask user) (25 Edge.Cuts user))
            (gr_rect (start 0 0) (end 10 10) (stroke (width .1) (type solid)) (layer Edge.Cuts))
            (via {via} (at 5 5) (size .8) (drill .4) (tenting (front no) (back no)) (net "A")))"#
        );
        super::super::parse(text.as_bytes(), &AtomicBool::new(false)).unwrap()
    };
    let blind = read("blind (layers F.Cu In1.Cu)");
    assert!(blind
        .objects
        .iter()
        .any(|o| o.secondary && o.drill.is_some()));
    let s = solid(&blind);
    // The far side stays whole.
    near(range(s.part("Substrate"), 2)[0], 0., 1e-6);
    let mask = &s.parts.iter().find(|p| p.name == "B.Mask").unwrap().mesh;
    let height = range(mask, 2);
    near(volume(mask), 100. * f64::from(height[1] - height[0]), 1e-3);

    let through = read("(layers F.Cu B.Cu) (remove_unused_layers yes) (keep_end_layers yes)");
    let via = through
        .objects
        .iter()
        .find(|o| o.kind == Kind::Via && !o.secondary)
        .unwrap();
    assert_eq!(via.bare().len(), 2);
    let options = Options {
        inner_copper: true,
        ..Default::default()
    };
    let s = build(&through, &options, &AtomicBool::new(false)).unwrap();
    for part in s.parts.iter().filter(|p| p.name.starts_with("In")) {
        assert!(part.mesh.triangles.is_empty(), "{}", part.name);
    }
}
