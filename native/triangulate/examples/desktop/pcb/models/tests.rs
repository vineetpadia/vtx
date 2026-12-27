use super::*;
use std::time::Instant;

const SEAT: Seat = Seat {
    top: 1.615,
    bottom: -0.085,
};

type Case = (
    bool,
    [f64; 2],
    f64,
    [f64; 3],
    [f64; 3],
    [f64; 3],
    [[f64; 3]; 2],
);

/// Bounds of the box 1..5 x 2..4 x 0..1.53 mm in `kicad-cli pcb export glb`:
/// bottom side, position, footprint angle, model offset, scale, rotation.
const KICAD: [Case; 16] = [
    (
        false,
        [160.75, 50.3],
        30.,
        [1., 2., 3.],
        [1.; 3],
        [0.; 3],
        [[159.4821, -45.8359, 4.6150], [163.9462, -42.1038, 6.1450]],
    ),
    (
        false,
        [201.25, 50.5],
        77.5,
        [1., 2., 3.],
        [1.; 3],
        [30., 0., 0.],
        [[195.6014, -47.7396, 2.6150], [198.9051, -43.2940, 4.9400]],
    ),
    (
        false,
        [241.75, 50.7],
        77.5,
        [1., 2., 3.],
        [1.; 3],
        [0., 30., 0.],
        [[236.1305, -48.7593, 5.1150], [238.9985, -44.1976, 8.4400]],
    ),
    (
        false,
        [282.25, 50.9],
        77.5,
        [1., 2., 3.],
        [1.; 3],
        [0., 0., 30.],
        [[278.2403, -47.4024, 4.6150], [282.4172, -43.1021, 6.1450]],
    ),
    (
        false,
        [244.25, 71.7],
        77.5,
        [1., 2., 3.],
        [1.; 3],
        [30., 40., 50.],
        [[241.6254, -68.1040, 3.7257], [245.6817, -64.5706, 8.0779]],
    ),
    (
        false,
        [165.75, 92.3],
        15.,
        [0.; 3],
        [2.; 3],
        [30., 40., 50.],
        [[169.5272, -94.5936, -0.1636], [178.1051, -86.7479, 8.5408]],
    ),
    (
        true,
        [186., 92.4],
        0.,
        [0.; 3],
        [1.; 3],
        [0.; 3],
        [[187., -96.4, -1.6150], [191., -94.4, -0.0850]],
    ),
    (
        true,
        [246.75, 92.7],
        30.,
        [1., 2., 3.],
        [1.; 3],
        [0.; 3],
        [[250.4821, -96.8962, -4.6150], [254.9462, -93.1641, -3.0850]],
    ),
    (
        true,
        [127.75, 113.1],
        77.5,
        [1., 2., 3.],
        [1.; 3],
        [0., 30., 0.],
        [
            [131.8935, -113.3237, -6.9100],
            [134.7614, -108.7620, -3.5850],
        ],
    ),
    (
        true,
        [289.75, 113.9],
        77.5,
        [1., 2., 3.],
        [1.; 3],
        [30., 0., 50.],
        [
            [290.2494, -111.5088, -3.4100],
            [294.6654, -106.8153, -1.0850],
        ],
    ),
    (
        true,
        [170.75, 134.3],
        77.5,
        [1., 2., 3.],
        [1.; 3],
        [-20., 110., 200.],
        [
            [168.8014, -133.0255, -7.5495],
            [171.2697, -129.8694, -3.0650],
        ],
    ),
    (
        true,
        [191., 134.4],
        0.,
        [0.; 3],
        [1.5, 2., 0.5],
        [0.; 3],
        [[192.5, -142.4, -0.8500], [198.5, -138.4, -0.0850]],
    ),
    (
        false,
        [272., 134.8],
        140.03,
        [-3.696, 4.159, -0.259],
        [1.2; 3],
        [58.21, 76.03, 294.35],
        [[268.3830, -145.9837, 1.5356], [272.1857, -142.4845, 6.9196]],
    ),
    (
        true,
        [112.5, 155.],
        220.28,
        [1.714, -4.36, 2.582],
        [1.8; 3],
        [65.59, -143.09, -337.67],
        [
            [111.3017, -155.7240, -6.8284],
            [116.9066, -147.6331, 1.0269],
        ],
    ),
    (
        true,
        [213.75, 155.5],
        -26.12,
        [-4.365, 3.539, 4.898],
        [0.73; 3],
        [-296.27, 216.43, -64.47],
        [
            [205.9979, -155.6677, -6.6562],
            [207.6648, -152.2512, -3.4711],
        ],
    ),
    (
        false,
        [115., 176.],
        325.68,
        [-0.626, -2.418, -1.97],
        [0.97; 3],
        [-115.99, 207.65, 350.97],
        [
            [108.7610, -180.5830, -5.6951],
            [113.0798, -176.9231, -1.7737],
        ],
    ),
];

#[test]
fn placement_matches_kicad_export() {
    for (bottom, at, angle, offset, scale, rotate, expected) in KICAD {
        let c = Component {
            uuid: None,
            reference: String::new(),
            value: String::new(),
            footprint: String::new(),
            angle,
            at: at.map(|v| (v * MM).round() as i64),
            layer: 0,
            models: Vec::new(),
        };
        let m = Model {
            path: String::new(),
            offset,
            scale,
            rotate,
            hidden: false,
        };
        let rows = placement(&c, &m, bottom, SEAT);
        let shape = Shape3d {
            name: String::new(),
            positions: (0..8)
                .map(|i| [[1., 5.][i & 1], [2., 4.][i >> 1 & 1], [0., 1.53][i >> 2]])
                .collect(),
            colors: Vec::new(),
            triangles: Vec::new(),
            analytic: None,
        };
        let found = bounds(&shape, &rows.map(|r| r.map(|v| v as f32)));
        for (a, b) in found.iter().flatten().zip(expected.iter().flatten()) {
            assert!((a - b).abs() < 2e-4, "{:?} {:?}", found, expected);
        }
    }
}

const TRIANGLE: &str = "#VRML V2.0 utf8
Shape { geometry IndexedFaceSet { coord Coordinate { point [ 0 0 0, 1 0 0, 0 1 0 ] } coordIndex [ 0 1 2 -1 ] } }
";
/// The same text as `zstd -19 | base64`, indented like a board file.
const PACKED: &str = "
			KLUv/SSBPQMA4kUUF2B3xlDM3FhBDKv0p7vqK3edEsQJ4FKsQHd3dDFsQHdHr1h4Q1NpTez6Uigt
			5JjNKV2n66wEk7jbRqnMZXSvudT1xWDlAMdEtR9hPC9M8wQBBwA6ggy+waoZlntVZszFygQFCtET
			g+Y=
		";

#[test]
fn embedded_payloads_and_compressed_files() {
    assert_eq!(
        import::unpack(PACKED.as_bytes()).unwrap(),
        TRIANGLE.as_bytes()
    );
    let long = "0 1 2 3 4 5 6 7 8 9\n".repeat(20_000);
    let level = ruzstd::encoding::CompressionLevel::Fastest;
    let packed = ruzstd::encoding::compress_to_vec(long.as_bytes(), level);
    let text = base64_simd::STANDARD.encode_to_string(&packed);
    assert_eq!(import::unpack(text.as_bytes()).unwrap(), long.as_bytes());
    for bad in ["", "AAAA", "not base64!", &text[..text.len() / 2]] {
        assert!(import::unpack(bad.as_bytes()).is_err());
    }
}

/// Everything at once: shared and distinct files, both sides, hidden, flat and
/// missing models, and a broken file next to good ones.
#[test]
fn a_small_board_loads_each_file_once() {
    let dir = std::env::temp_dir().join(format!("vtx-models-{}-board", std::process::id()));
    fs::create_dir_all(dir.join("lib")).unwrap();
    fs::write(dir.join("lib/t.wrl"), TRIANGLE).unwrap();
    fs::write(dir.join("lib/broken.step"), "ISO-10303-21; nonsense").unwrap();
    fs::write(dir.join("lib/text.step"), "hello").unwrap();
    fs::write(
        dir.join("lib/s.step"),
        include_bytes!("../../../../../../sample.step"),
    )
    .unwrap();
    let mut gz = vec![0; 1024];
    let n = libdeflater::Compressor::default()
        .gzip_compress(TRIANGLE.as_bytes(), &mut gz)
        .unwrap();
    fs::write(dir.join("lib/z.wrz"), &gz[..n]).unwrap();
    let model = |path: &str, more: &str| {
        format!("(model \"{path}\" {more} (offset (xyz 1 2 3)) (scale (xyz 1 1 1)) (rotate (xyz 0 0 0)))")
    };
    let part = |reference: &str, layer: &str, models: &[String]| {
        format!("(footprint \"f\" (layer \"{layer}\") (at 10 20 90) (property \"Reference\" \"{reference}\" (at 0 0) (layer \"F.SilkS\")) {})", models.join(" "))
    };
    let text = format!(
        "(kicad_pcb (version 20241229) (layers (0 \"F.Cu\" signal) (2 \"B.Cu\" signal) (5 \"F.SilkS\" user))
        (embedded_files (file (name \"e.wrl\") (type model) (data |{PACKED}|)))
        {} {} {} {})",
        part("U1", "F.Cu", &[model("${KIPRJMOD}/lib/t.wrl", ""), model("lib/s.step", ""), model("kicad-embed://e.wrl", "")]),
        part("U2", "B.Cu", &[model("${KIPRJMOD}\\\\lib\\\\T.wrl", ""), model("gone.step", ""), model("lib/z.wrz", "")]),
        part("U3", "F.Cu", &[model("lib/broken.step", ""), model("lib/text.step", ""), model("gone.step", ""), model("gone.step", "")]),
        part("U4", "F.Cu", &[model("lib/t.wrl", "(hide yes)"), model("lib/t.wrl", "").replace("1 1 1", "0 0 0"), model("lib/t.wrl", "").replace("1 1 1", "-1 1 1"), model("kicad-embed://none.step", "")]),
    );
    let cancel = AtomicBool::new(false);
    let board = super::super::parse(text.as_bytes(), &cancel).unwrap();
    let steps = Mutex::new(Vec::new());
    let progress = |a, b| steps.lock().unwrap().push((a, b));
    let run = |cancel: &AtomicBool| {
        let mut resolver = Resolver::new(Roots {
            project: dir.clone(),
            ..Default::default()
        });
        load_with(
            &board,
            &mut resolver,
            text.as_bytes(),
            SEAT,
            cancel,
            &progress,
        )
    };
    let m = run(&cancel).unwrap();
    let names: Vec<_> = m.shapes.iter().map(|s| &*s.name).collect();
    assert_eq!(names, ["t.wrl", "s.step", "e.wrl", "z.wrz"]);
    let placed: Vec<_> = m
        .placed
        .iter()
        .map(|p| (p.component, p.shape, p.mirrored))
        .collect();
    assert_eq!(
        placed,
        [
            (0, 0, false),
            (0, 1, false),
            (0, 2, false),
            (1, 0, false),
            (1, 3, false),
            (3, 0, true)
        ]
    );
    // Offset 1 2 3 turned by 90 degrees; below, y and z change sign first.
    let origin = |i: usize| m.placed[i].transform.map(|r| r[3]);
    assert_eq!(origin(0), [8., -19., 4.615]);
    assert_eq!(origin(3), [12., -19., -3.085]);
    let missing: Vec<_> = m
        .missing
        .iter()
        .map(|m| (&*m.path, &m.components[..]))
        .collect();
    assert_eq!(
        missing,
        [
            ("gone.step", &[1, 2][..]),
            ("lib/broken.step", &[2][..]),
            ("lib/text.step", &[2][..]),
            ("kicad-embed://none.step", &[3][..])
        ]
    );
    let s = &m.shapes[1];
    assert!(s
        .triangles
        .iter()
        .flatten()
        .all(|&i| (i as usize) < s.positions.len()));
    assert_eq!(s.positions.len(), s.colors.len());
    let steps = std::mem::take(&mut *steps.lock().unwrap());
    assert_eq!((steps[0], steps.iter().max()), ((0, 6), Some(&(6, 6))));
    assert!(run(&AtomicBool::new(true)).is_err());
    fs::remove_dir_all(&dir).unwrap();
}

/// VTX_MODELS_BOARD=file.kicad_pcb [VTX_MODELS_BOXES=out.tsv] cargo test ... real_board -- --ignored --nocapture
#[test]
#[ignore]
fn real_board() {
    let path = PathBuf::from(std::env::var_os("VTX_MODELS_BOARD").expect("VTX_MODELS_BOARD"));
    let source = fs::read(&path).unwrap();
    let cancel = AtomicBool::new(false);
    let board = super::super::parse(&source, &cancel).unwrap();
    let start = Instant::now();
    let roots = Roots::detect(&path);
    let detect = start.elapsed();
    let mut resolver = Resolver::new(roots);
    let m = load_with(&board, &mut resolver, &source, SEAT, &cancel, &|_, _| ()).unwrap();
    let elapsed = start.elapsed();
    super::super::super::step_cache::finish_writes();
    let references: usize = board.components.iter().map(|c| c.models.len()).sum();
    let unplaced: usize = m.missing.iter().map(|m| m.components.len()).sum();
    println!(
        "{}: {:.1} ms (detect {:.1} ms, with cache writes {:.1} ms), {references} references, {} placed, {unplaced} missing in {} files, {} shapes, {} vertices, {} triangles, {} instanced triangles, {} analytic",
        path.file_name().unwrap().to_string_lossy(),
        elapsed.as_secs_f64() * 1e3,
        detect.as_secs_f64() * 1e3,
        start.elapsed().as_secs_f64() * 1e3,
        m.placed.len(),
        m.missing.len(),
        m.shapes.len(),
        m.shapes.iter().map(|s| s.positions.len()).sum::<usize>(),
        m.shapes.iter().map(|s| s.triangles.len()).sum::<usize>(),
        m.placed.iter().map(|p| m.shapes[p.shape].triangles.len()).sum::<usize>(),
        m.shapes.iter().filter(|s| s.analytic.is_some()).count(),
    );
    for w in &m.warnings {
        println!("  warning: {w}");
    }
    for x in &m.missing {
        println!(
            "  missing x{}: {} ({})",
            x.components.len(),
            x.path,
            x.reason
        );
    }
    if let Some(out) = std::env::var_os("VTX_MODELS_BOXES") {
        let mut text = String::new();
        for p in &m.placed {
            let [lo, hi] = bounds(&m.shapes[p.shape], &p.transform);
            let c = &board.components[p.component];
            text += &format!(
                "{}\t{}\t{lo:?}\t{hi:?}\n",
                c.reference, m.shapes[p.shape].name
            );
        }
        fs::write(out, text).unwrap();
    }
}

fn bounds(s: &Shape3d, t: &[[f32; 4]; 3]) -> [[f64; 3]; 2] {
    let mut b = [[f64::MAX; 3], [f64::MIN; 3]];
    for p in &s.positions {
        for (i, r) in t.iter().enumerate() {
            let v = (0..3)
                .map(|j| f64::from(r[j]) * f64::from(p[j]))
                .sum::<f64>()
                + f64::from(r[3]);
            b[0][i] = b[0][i].min(v);
            b[1][i] = b[1][i].max(v);
        }
    }
    b
}

/// Import every model below VTX_MODELS_TREE, one at a time per core.
#[test]
#[ignore]
fn library_sweep() {
    let mut dirs = vec![PathBuf::from(std::env::var_os("VTX_MODELS_TREE").unwrap())];
    let mut files = Vec::new();
    while let Some(dir) = dirs.pop() {
        for e in fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()) {
            if e.is_dir() {
                dirs.push(e);
            } else if resolve::supported(&e.to_string_lossy()) {
                files.push(e);
            }
        }
    }
    let next = AtomicUsize::new(0);
    let log = Mutex::new(Vec::new());
    let start = Instant::now();
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| {
                let cancel = AtomicBool::new(false);
                let mut guard = guard::Guard::new(&cancel);
                while let Some(path) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let t = Instant::now();
                    if std::env::var_os("VTX_MODELS_TRACE").is_some() {
                        eprintln!("start {}", path.display());
                    }
                    let (r, notes, _) = import::run(
                        &Source::File(path.clone()),
                        &Board::default(),
                        b"",
                        &mut guard,
                    );
                    if std::env::var_os("VTX_MODELS_TRACE").is_some() {
                        eprintln!("done {}", path.display());
                    }
                    let ms = t.elapsed().as_secs_f64() * 1e3;
                    let n = r.as_ref().map_or(0, |s| s.triangles.len());
                    log.lock().unwrap().push((path, ms, notes.lost, n, r.err()));
                }
            });
        }
    });
    let mut log = log.into_inner().unwrap();
    println!(
        "{} files in {:.1} s",
        files.len(),
        start.elapsed().as_secs_f64()
    );
    println!(
        "{} with lost faces, {} failed",
        log.iter().filter(|l| l.2 > 0).count(),
        log.iter().filter(|l| l.4.is_some()).count()
    );
    for l in log.iter().filter(|l| l.4.is_some()).take(40) {
        println!("failed {} {:?}", l.0.display(), l.4);
    }
    log.sort_by(|a, b| b.1.total_cmp(&a.1));
    for l in log.iter().take(8) {
        println!("slow {:.0} ms {} triangles {}", l.1, l.3, l.0.display());
    }
    log.sort_by_key(|l| std::cmp::Reverse(l.2));
    for l in log.iter().take(12) {
        println!("lost {} {}", l.2, l.0.display());
    }
}

/// Print the bounds of each VTX_MODELS_FILES (colon separated), in mm.
#[test]
#[ignore]
fn file_bounds() {
    let cancel = AtomicBool::new(false);
    for f in std::env::var("VTX_MODELS_FILES").unwrap().split(':') {
        let start = Instant::now();
        let mut guard = guard::Guard::new(&cancel);
        let (r, notes, _) =
            import::run(&Source::File(f.into()), &Board::default(), b"", &mut guard);
        match r {
            Ok(s) => {
                let one = [[1., 0., 0., 0.], [0., 1., 0., 0.], [0., 0., 1., 0.]];
                let colors: std::collections::BTreeSet<_> = s.colors.iter().collect();
                println!(
                    "{f}\t{:?}\t{}\t{}\t{:?}\t{:.1} ms",
                    bounds(&s, &one),
                    s.triangles.len(),
                    notes.lost,
                    colors,
                    start.elapsed().as_secs_f64() * 1e3
                );
            }
            Err(e) => println!("{f}\t{e}"),
        }
    }
}
