use super::*;

fn bounds(m: &Mesh) -> [[f32; 3]; 2] {
    let mut b = [[f32::MAX; 3], [f32::MIN; 3]];
    for p in &m.positions {
        for i in 0..3 {
            b[0][i] = b[0][i].min(p[i]);
            b[1][i] = b[1][i].max(p[i]);
        }
    }
    b
}
/// Bounds in VRML units of a tenth of an inch.
fn close(m: &Mesh, lo: [f32; 3], hi: [f32; 3]) {
    let b = bounds(m);
    let error = |a: [f32; 3], b: [f32; 3]| (0..3).any(|i| (a[i] - b[i] * 2.54).abs() > 1e-4);
    assert!(!error(b[0], lo) && !error(b[1], hi), "{:?}", b);
}
fn normal(m: &Mesh, t: usize) -> [f64; 3] {
    let [a, b, c] = m.triangles[t].map(|i| m.positions[i as usize].map(f64::from));
    super::super::cross(super::super::sub(b, a), super::super::sub(c, a))
}
fn new(body: &str) -> Mesh {
    read(format!("#VRML V2.0 utf8\n{body}").as_bytes()).unwrap()
}
fn old(body: &str) -> Mesh {
    read(format!("#VRML V1.0 ascii\n{body}").as_bytes()).unwrap()
}

const QUAD: &str =
    "coord Coordinate { point [ 1 2 0, 5 2 0, 5 4 0, 1 4 0 ] } coordIndex [ 0 1 2 3 -1 ]";
fn shape(extra: &str) -> String {
    format!("Shape {{ appearance Appearance {{ material Material {{ diffuseColor 1 0 0 transparency .5 }} }} geometry IndexedFaceSet {{ {extra} {QUAD} }} }}")
}

#[test]
fn faces_colours_orientation_and_fields_in_any_order() {
    let m = new(&format!(
        "# comment {{\nWorldInfo {{ title \"a }} \\\" b\" info [\"x\", \"y\"] }} {}",
        shape("creaseAngle 0.5 solid FALSE normal Normal { vector [0 0 1,,0 0 1] } normalIndex [0 1 0 1 -1] ccw TRUE texCoordIndex []")
    ));
    assert_eq!((m.positions.len(), m.triangles.len()), (4, 2));
    assert_eq!(m.colors[0], [255, 0, 0, 128]);
    close(&m, [1., 2., 0.], [5., 4., 0.]);
    assert!(normal(&m, 0)[2] > 0. && normal(&m, 1)[2] > 0.);
    let m = new(&shape("ccw FALSE"));
    assert!(normal(&m, 0)[2] < 0. && normal(&m, 1)[2] < 0.);
    // A mirroring transform keeps outsides outside.
    let m = new(&format!(
        "Group {{ children Transform {{ scale -1 1 1 children {} }} }}",
        shape("")
    ));
    assert!(normal(&m, 0)[2] > 0.);
    close(&m, [-5., 2., 0.], [-1., 4., 0.]);
}

#[test]
fn nested_transforms_def_use_and_prototypes() {
    let m = new(&format!(
        "PROTO P [ field SFNode n NULL ] {{ {0} }} EXTERNPROTO Q [] \"file.wrl\" P {{ }}
         Transform {{ translation 10 0 0 rotation 0 0 1 1.5707963 children [ DEF A Group {{ children [ {0} ] }} ] }}
         USE A USE missing ROUTE A.x TO B.y",
        shape("")
    ));
    assert_eq!(m.triangles.len(), 4);
    close(&m, [1., 1., 0.], [8., 5., 0.].map(|v: f32| v)); // x: 10-4..10-2 and 1..5
    assert!(m.skipped.contains("PROTO"));
}

/// Coordinates taken from KiCad's VRML export of the same files.
#[test]
fn a_scaled_top_level_transform_states_its_own_unit() {
    let s = shape("");
    // Content 1..5 mm scaled by 3, behind a translation still in 2.54 mm.
    let m = new(&format!(
        "Transform {{ translation 10 20 0 scale 3 3 3 children [ {s} ] }}"
    ));
    let k = 3. / 2.54;
    close(
        &m,
        [10. + k, 20. + 2. * k, 0.],
        [10. + 5. * k, 20. + 4. * k, 0.],
    );
    // It also applies to everything after it, not to what came before.
    let m = new(&format!(
        "{s} Transform {{ scale .5 1 1 }} Transform {{ translation 10 20 0 children {s} }}"
    ));
    close(&m, [1., 2., 0.], [15. / 2.54, 24. / 2.54, 0.]);
    // Nested scales and tiny deviations do not count.
    let m = new(&format!(
        "Transform {{ scale 1.0005 1 1 children Transform {{ scale 3 3 3 children {s} }} }}"
    ));
    close(&m, [3. * 1.0005, 6., 0.], [15. * 1.0005, 12., 0.]);
}

#[test]
fn concave_faces_vertex_and_face_colours() {
    let m = new("Shape { geometry IndexedFaceSet { convex FALSE
        coord Coordinate { point [ 0 0 0, 4 0 0, 4 4 0, 3 4 0, 3 1 0, 0 1 0, 0 0 1 ] }
        color Color { color [ 1 0 0, 0 1 0 ] } colorPerVertex FALSE colorIndex [ 1 0 ]
        coordIndex [ 0 1 2 3 4 5 -1 0 1 6 ] } }");
    let area: f64 = (0..m.triangles.len() - 1)
        .map(|t| normal(&m, t)[2] / 2.)
        .sum();
    assert!((area / 2.54f64.powi(2) - 7.).abs() < 1e-4, "{}", area);
    assert_eq!(m.colors[0], [0, 255, 0, 255]);
    assert_eq!(m.colors.last(), Some(&[255, 0, 0, 255]));
    let m = new(
        "Shape { geometry IndexedFaceSet { coord Coordinate { point [ 0 0 0, 1 0 0, 0 1 0 ] }
        color Color { color [ 1 0 0, 0 1 0, 0 0 1 ] } coordIndex [ 0 1 2 ] } }",
    );
    assert_eq!(
        m.colors,
        [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]]
    );
}

/// The transform was compared with KiCad: 13 26 0 is 10 20 0 + 3 * (1 2 0).
#[test]
fn version_one_state_and_separators() {
    let faces = "Coordinate3 { point [ 1 2 0, 5 2 0, 5 4 0, 1 4 0 ] } IndexedFaceSet { coordIndex [ 0, 1, 2, 3, -1 ] }";
    let m = old(&format!(
        "Separator {{ ShapeHints {{ vertexOrdering COUNTERCLOCKWISE shapeType SOLID }}
            Material {{ ambientColor [ .1 .1 .1 ] diffuseColor [ 0 0 1 ] transparency [ 0 ] }}
            Transform {{ translation 10 20 0 scaleFactor 3 3 3 }} {faces} }}"
    ));
    close(&m, [13., 26., 0.], [25., 32., 0.]);
    assert_eq!(m.colors[0], [0, 0, 255, 255]);
    let m = old(&format!(
        "Separator {{ Separator {{ Translation {{ translation 100 0 0 }} }}
            Material {{ diffuseColor [ 1 0 0, 0 1 0 ] }} MaterialBinding {{ value PER_FACE_INDEXED }}
            ShapeHints {{ vertexOrdering CLOCKWISE }}
            Coordinate3 {{ point [ 0 0 0, 1 0 0, 0 1 0 ] }}
            IndexedFaceSet {{ coordIndex [ 0, 1, 2, -1, 0, 2, 1, -1 ] materialIndex [ 1, 0 ] }}
            Cube {{ width 2 }} Cylinder {{ parts (SIDES | TOP) radius 3 height 1 }} }}"
    ));
    assert_eq!(m.colors[0], [0, 255, 0, 255]);
    assert_eq!(m.colors[3], [255, 0, 0, 255]);
    assert!(normal(&m, 0)[2] < 0.);
    close(&m, [-3., -1., -3.], [3., 1., 3.]);
}

#[test]
fn primitives_are_closed_and_face_outwards() {
    for (body, size) in [
        ("Box { size 2 4 6 }", [1., 2., 3.]),
        ("Cylinder { radius 2 height 6 }", [2., 3., 2.]),
        ("Cone { bottomRadius 2 height 6 }", [2., 3., 2.]),
        ("Sphere { radius 2 }", [2., 2., 2.]),
    ] {
        let m = new(&format!("Shape {{ geometry {body} }}"));
        close(&m, size.map(|v: f32| -v), size);
        // Outward faces of a convex body around the origin.
        for (t, ids) in m.triangles.iter().enumerate() {
            let p = m.positions[ids[0] as usize].map(f64::from);
            let n = normal(&m, t);
            let flat = super::super::dot(n, n) < 1e-9;
            assert!(flat || super::super::dot(n, p) > 0., "{} {}", body, t);
        }
    }
}

#[test]
fn malformed_files_neither_panic_nor_run_away() {
    let whole = format!("#VRML V2.0 utf8\n{}", shape("ccw TRUE"));
    for n in 0..whole.len() {
        let _ = read(whole[..n].as_bytes()); // truncated anywhere
    }
    assert!(read(b"solid stl").is_err());
    let deep = format!("#VRML V2.0 utf8\n{}", "Group { children [ ".repeat(100_000));
    assert!(read(deep.as_bytes()).is_err());
    // Each group repeats the previous one twice: 2^60 shapes.
    let mut bomb = format!("#VRML V2.0 utf8\nDEF G0 Group {{ children {} }}", shape(""));
    for i in 1..60 {
        bomb += &format!("DEF G{i} Group {{ children [ USE G{0} USE G{0} ] }}", i - 1);
    }
    assert!(read(bomb.as_bytes()).is_err());
    // Self reference, wrong indices, not-a-number.
    let m = new("DEF A Group { children USE A } Shape { geometry IndexedFaceSet {
        coord Coordinate { point [ 0 0 0, 1 0 0, x1 1 0, 1.5.2 0 0, nan 0 1 ] } coordIndex [ 0 1 9 -1 0 1 2147483647 -1 0 1 -7 0 1 3 ] } ] ) }");
    assert_eq!(m.bad_faces, 2);
    let m = new(
        "Shape { geometry Extrusion { crossSection [ 1 1 ] } } Shape { geometry Mystery { a 1 } }",
    );
    assert!(m.triangles.is_empty() && m.skipped.contains("Extrusion"));
}
