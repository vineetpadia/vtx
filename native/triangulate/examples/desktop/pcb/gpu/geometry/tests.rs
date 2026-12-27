use super::super::super::Object;
use super::*;

fn polygon(points: Vec<Pt>, net: usize) -> Object {
    Object {
        uuid: None,
        contour: 0,
        kind: Kind::Zone,
        layers: vec![net % 2],
        net,
        component: None,
        contact: None,
        fill: Default::default(),
        secondary: false,
        width: 0,
        drill: None,
        shapes: vec![Shape::Polygon(points)],
    }
}

fn random(seed: &mut u64) -> i64 {
    *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(11);
    (*seed >> 34) as i64
}

// A ragged ring. Its hole is joined to the outline by a doubled bridge.
fn pour(n: usize, seed: &mut u64) -> Vec<Pt> {
    let mut ring = |radius: i64| -> Vec<Pt> {
        (0..n)
            .map(|i| {
                let (s, c) = (i as f64 / n as f64 * TAU).sin_cos();
                let r = (radius + random(seed) % 5_000_000) as f64;
                [(r * c) as i64, (r * s) as i64 / 1000 * 1000]
            })
            .collect()
    };
    let (mut outline, mut hole) = (ring(100_000_000), ring(50_000_000));
    hole.reverse();
    outline.push(outline[0]);
    hole.insert(0, hole[n - 1]);
    outline.extend(hole);
    outline
}

impl Geometry {
    /// Equal to the last bit, including the order of instances.
    pub(in super::super::super) fn same(&self, other: &Self) -> bool {
        fn stream<T: Pod>(a: &Stream<T>, b: &Stream<T>) -> bool {
            assert_eq!(a.blocks.len(), a.data.len().div_ceil(BLOCK));
            let blocks = |s: &Stream<T>| -> Vec<_> {
                let blocks = s.blocks.iter();
                blocks.map(|b| (b.bounds, b.ids, b.nets)).collect()
            };
            blocks(a) == blocks(b)
                && bytemuck::cast_slice::<_, u8>(&a.data) == bytemuck::cast_slice::<_, u8>(&b.data)
        }
        (&self.warnings, self.bytes, &self.records)
            == (&other.warnings, other.bytes, &other.records)
            && (self.space.unit, self.space.origin) == (other.space.unit, other.space.origin)
            && self.buckets.len() == other.buckets.len()
            && self.buckets.iter().zip(&other.buckets).all(|(a, b)| {
                (a.kind, &a.layers) == (b.kind, &b.layers)
                    && stream(&a.fills, &b.fills)
                    && stream(&a.rects, &b.rects)
                    && stream(&a.lines, &b.lines)
                    && stream(&a.arcs, &b.arcs)
                    && stream(&a.drills, &b.drills)
            })
    }
}

#[test]
fn bands_of_a_large_pour_join_to_the_strips_of_one_sweep() {
    let cancel = AtomicBool::new(false);
    let mut seed = 7;
    let mut joined = 0;
    for n in [20_000, 33_000, 60_000] {
        let mut points = pour(n, &mut seed);
        for broken in [false, true] {
            if broken {
                points.swap(n / 3, n / 3 + 40);
            }
            let mut whole = Vec::new();
            let ok = fill::triangulate(&points, &cancel, |a, b| whole.push((a, b))).unwrap();
            assert_eq!(ok, !broken);
            let rows = fill::rows(&points).unwrap();
            assert!(!rows.first.is_empty());
            let bands: Vec<_> = (0..=rows.first.len())
                .map(|i| fill::band(&points, &rows, i, &cancel, |a, b| (a, b)).unwrap())
                .collect();
            match fill::join(bands, |a, b| (a, b)) {
                Some((strips, true)) => {
                    assert!(ok && strips.concat() == whole);
                    joined += 1;
                }
                Some((_, false)) => assert!(!ok),
                None => (),
            }
        }
    }
    assert!(joined > 0);
}

#[test]
fn threads_agree_on_every_instance() {
    let mut seed = 3;
    let mut board = Board {
        layers: vec!["F.Cu".into(), "B.Cu".into()],
        nets: vec![String::new(); 90],
        ..Default::default()
    };
    for i in 0..30_000 {
        let mut p = || [0; 2].map(|_: i64| random(&mut seed) % 200_000_000);
        let mut o = polygon(vec![p(), p(), p()], i % 90);
        o.kind = [Kind::Track, Kind::Zone, Kind::Pad][i / 100 % 3];
        o.drill = (i % 7 == 0).then(|| (p(), p(), 1000));
        o.shapes.push(Shape::Stroke(p(), p(), 100));
        if i % 5 == 0 {
            o.shapes.push(Shape::Arc(p(), p(), p(), 5000));
            o.shapes.push(Shape::Rect {
                center: p(),
                size: p(),
                angle: 30.,
                radius: 9,
            });
        }
        board.objects.push(o);
    }
    let mut o = polygon(pour(40_000, &mut seed), 4);
    let mut bad = pour(20_000, &mut seed);
    bad.swap(5, 9000);
    o.shapes.push(Shape::Polygon(bad));
    o.shapes.push(Shape::Polygon(pour(300, &mut seed)));
    o.shapes.push(Shape::Polygon(pour(18_000, &mut seed)));
    o.shapes
        .push(Shape::Polygon(vec![[0, 0], [9, 9], [0, 9], [9, 0]]));
    board.objects.insert(100, o);
    let go = AtomicBool::new(false);
    let [a, g] = [1, 6].map(|n| Geometry::build_on(n, &board, &go).unwrap());
    assert!(a.same(&g));
    assert!(g.warnings[0].contains("1 polygon fill(s) failed"));
    assert!(g.buckets.iter().any(|b| b.fills.data.len() > 100_000));

    // The first bad object in the file is reported, whoever finds it.
    board.objects[25_000].layers.clear();
    board.objects[9_000].layers = vec![5];
    let error = Geometry::build_on(6, &board, &AtomicBool::new(false)).err();
    assert!(error.unwrap().contains("object 9000 "));
}

#[test]
fn rounding_matches_the_library() {
    let mut seed = 1;
    let edge = 0.49999999999999994;
    let mut values = vec![
        0.,
        0.5,
        -0.5,
        1.5,
        -2.5,
        edge,
        -edge,
        1e300,
        -1e300,
        f64::NAN,
    ];
    values.extend([
        2147483647.4,
        2147483647.6,
        -2147483648.6,
        4503599627370497.5,
    ]);
    values.extend((0..10_000).map(|_| (random(&mut seed) - (1 << 29)) as f64 / 8.));
    for v in values {
        assert_eq!(round(v), v.round() as i32, "{}", v);
    }
}
