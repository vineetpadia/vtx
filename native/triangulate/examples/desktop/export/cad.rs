//! Independent planar facets, not sewn shells or inferred solids.
use super::Mesh;
use std::io::{self, Write};

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

// Both interchange headers use UTC, but with different separators.
fn timestamps() -> (String, String) {
    let seconds = std::time::UNIX_EPOCH
        .elapsed()
        .unwrap_or_default()
        .as_secs();
    let mut days = seconds / 86400;
    let mut year = 1970;
    let february = loop {
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let length = if leap { 366 } else { 365 };
        if days < length {
            break if leap { 29 } else { 28 };
        }
        days -= length;
        year += 1;
    };
    let mut month = 1;
    for length in [31, february, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31] {
        if days < length {
            break;
        }
        days -= length;
        month += 1;
    }
    let day = days + 1;
    let (h, m, s) = (seconds / 3600 % 24, seconds / 60 % 60, seconds % 60);
    (
        format!("{year:04}-{month:02}-{day:02}T{h:02}:{m:02}:{s:02}Z"),
        format!("{year:04}{month:02}{day:02}.{h:02}{m:02}{s:02}"),
    )
}

type Point = [f64; 3];

fn difference(a: Point, b: Point) -> Point {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn triangle(mesh: &Mesh, face: [u32; 3]) -> io::Result<([Point; 3], Point)> {
    let mut points = [[0.; 3]; 3];
    for (p, i) in points.iter_mut().zip(face) {
        *p = *mesh
            .vertices
            .get(i as usize)
            .ok_or_else(|| invalid("Invalid CAD triangle index"))?;
    }
    let [a, b, c] = points;
    let [x, y, z] = difference(b, a);
    let [u, v, w] = difference(c, a);
    let normal = [y * w - z * v, z * u - x * w, x * v - y * u];
    if normal == [0.; 3] || !normal.iter().all(|n| n.is_finite()) {
        return Err(invalid("Degenerate or non-finite CAD triangle"));
    }
    let length = normal[0].hypot(normal[1]).hypot(normal[2]);
    if !length.is_finite() {
        return Err(invalid("CAD normal overflow"));
    }
    Ok((points, normal.map(|x| x / length)))
}

// STEP REAL requires a decimal point, even on integer mantissas.
fn step_xyz([x, y, z]: Point) -> String {
    format!("({x:.16E},{y:.16E},{z:.16E})")
}

pub(super) fn step(w: &mut dyn Write, mesh: &Mesh) -> io::Result<()> {
    if mesh.faces.is_empty() {
        return Err(invalid("No STEP faces"));
    }
    writeln!(w,"ISO-10303-21;
HEADER;
FILE_DESCRIPTION(('Faceted surfaces'),'2;1');
FILE_NAME('mesh.step','{}',(''),(''),'VTX','VTX','');
FILE_SCHEMA(('AUTOMOTIVE_DESIGN'));
ENDSEC;
DATA;
#1=APPLICATION_CONTEXT('automotive design');
#2=APPLICATION_PROTOCOL_DEFINITION('international standard','automotive_design',2000,#1);
#3=PRODUCT_CONTEXT('',#1,'mechanical');
#4=PRODUCT('Mesh','Mesh','',(#3));
#5=PRODUCT_DEFINITION_FORMATION('','',#4);
#6=PRODUCT_DEFINITION_CONTEXT('part definition',#1,'design');
#7=PRODUCT_DEFINITION('design','',#5,#6);
#8=PRODUCT_DEFINITION_SHAPE('','',#7);
#9=SHAPE_DEFINITION_REPRESENTATION(#8,#10);
#10=MANIFOLD_SURFACE_SHAPE_REPRESENTATION('',(#16),#11);
#11=(GEOMETRIC_REPRESENTATION_CONTEXT(3) GLOBAL_UNCERTAINTY_ASSIGNED_CONTEXT((#15)) GLOBAL_UNIT_ASSIGNED_CONTEXT((#12,#13,#14)) REPRESENTATION_CONTEXT('','3D'));
#12=(LENGTH_UNIT() NAMED_UNIT(*) SI_UNIT(.MILLI.,.METRE.));
#13=(NAMED_UNIT(*) PLANE_ANGLE_UNIT() SI_UNIT($,.RADIAN.));
#14=(NAMED_UNIT(*) SI_UNIT($,.STERADIAN.) SOLID_ANGLE_UNIT());
#15=UNCERTAINTY_MEASURE_WITH_UNIT(LENGTH_MEASURE(1.E-7),#12,'distance_accuracy_value','');", timestamps().0)?;

    // VTX reads ADVANCED_FACE with EDGE_LOOP trims, not POLY_LOOP. Separate
    // single-face shells also work for disconnected or non-manifold inputs.
    const FIRST: usize = 17;
    const STRIDE: usize = 28;
    for (i, &face) in mesh.faces.iter().enumerate() {
        let (points, normal) = triangle(mesh, face)?;
        let base = FIRST + STRIDE * i;
        let id = |offset: usize| base + offset;
        for (j, &p) in points.iter().enumerate() {
            writeln!(w, "#{}=CARTESIAN_POINT('',{});", id(j), step_xyz(p))?;
            writeln!(w, "#{}=VERTEX_POINT('',#{});", id(3 + j), id(j))?;
        }
        for j in 0..3 {
            let k = (j + 1) % 3;
            let e = id(6 + 5 * j);
            let d = difference(points[k], points[j]);
            writeln!(w, "#{e}=DIRECTION('',{});", step_xyz(d))?;
            writeln!(w, "#{}=VECTOR('',#{e},1.);", e + 1)?;
            writeln!(w, "#{}=LINE('',#{},#{});", e + 2, id(j), e + 1)?;
            writeln!(
                w,
                "#{}=EDGE_CURVE('',#{},#{},#{},.T.);",
                e + 3,
                id(3 + j),
                id(3 + k),
                e + 2
            )?;
            writeln!(w, "#{}=ORIENTED_EDGE('',*,*,#{},.T.);", e + 4, e + 3)?;
        }
        writeln!(w, "#{}=DIRECTION('',{});", id(21), step_xyz(normal))?;
        writeln!(
            w,
            "#{}=AXIS2_PLACEMENT_3D('',#{base},#{},#{});",
            id(22),
            id(21),
            id(6)
        )?;
        writeln!(w, "#{}=PLANE('',#{});", id(23), id(22))?;
        writeln!(
            w,
            "#{}=EDGE_LOOP('',(#{},#{},#{}));",
            id(24),
            id(10),
            id(15),
            id(20)
        )?;
        writeln!(w, "#{}=FACE_OUTER_BOUND('',#{},.T.);", id(25), id(24))?;
        writeln!(
            w,
            "#{}=ADVANCED_FACE('',(#{}),#{},.T.);",
            id(26),
            id(25),
            id(23)
        )?;
        writeln!(w, "#{}=OPEN_SHELL('',(#{}));", id(27), id(26))?;
    }
    write!(w, "#16=SHELL_BASED_SURFACE_MODEL('',(")?;
    for i in 0..mesh.faces.len() {
        if i != 0 {
            write!(w, ",")?;
        }
        if i % 6 == 0 {
            writeln!(w)?;
        }
        write!(w, "#{}", FIRST + STRIDE * i + 27)?;
    }
    writeln!(w, "));\nENDSEC;\nEND-ISO-10303-21;")
}

// IGES 108 form 1: plane Ax + By + Cz = D, bounded by a dependent
// 106 form 12 closed 3D polyline. Unlike a collapsed spline patch this
// tessellates back to one triangle in Open CASCADE.
fn iges_entities(mesh: &Mesh, i: usize) -> io::Result<[String; 2]> {
    let ([a, b, c], [x, y, z]) = triangle(mesh, mesh.faces[i])?;
    let d = x * a[0] + y * a[1] + z * a[2];
    if !d.is_finite() {
        return Err(invalid("IGES plane overflow"));
    }
    let boundary = 4 * i + 3;
    let plane = format!("108,{x:?},{y:?},{z:?},{d:?},{boundary},0.,0.,0.,0.;");
    let mut poly = String::from("106,2,4");
    for [x, y, z] in [a, b, c, a] {
        use std::fmt::Write;
        write!(poly, ",{x:?},{y:?},{z:?}").unwrap();
    }
    poly.push(';');
    Ok([plane, poly].map(|s| s.replace('e', "D")))
}

// Break parameter records only between numbers, not inside a mantissa.
fn records(mut data: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        if data.is_empty() {
            return None;
        }
        let n = if data.len() <= 64 {
            data.len()
        } else {
            data[..64].rfind(',').unwrap() + 1
        };
        let (line, rest) = data.split_at(n);
        data = rest;
        Some(line)
    })
}

pub(super) fn iges(w: &mut dyn Write, mesh: &Mesh) -> io::Result<()> {
    if mesh.faces.is_empty() {
        return Err(invalid("No IGES faces"));
    }
    let max = mesh
        .vertices
        .iter()
        .flatten()
        .fold(0.0_f64, |m, x| m.max(x.abs()));
    let date = timestamps().1;
    writeln!(w, "{:<72}S      1", "VTX faceted surfaces")?;
    let globals = [
        ",,3HVTX,9Hmesh.iges,3HVTX,3HVTX,32,38,6,308,15,".to_owned(),
        format!(",1.,2,2HMM,1,0.01,15H{date},1.E-7,{max:.16E},"),
        format!(",,11,0,15H{date},;"),
    ];
    for (i, g) in globals.iter().enumerate() {
        writeln!(w, "{g:<72}G{:7}", i + 1)?;
    }
    // Directory precedes parameters. Count and then regenerate records so
    // even a non-seekable writer needs only one patch of scratch space.
    let mut count = 0;
    let mut directory = 0;
    for i in 0..mesh.faces.len() {
        let [plane, poly] = iges_entities(mesh, i)?;
        for (kind, form, status, data) in [(108, 1, "00000000", plane), (106, 12, "00010000", poly)]
        {
            let first = count + 1;
            let n = records(&data).count();
            count += n;
            if count > 9_999_999 || directory + 2 > 9_999_999 {
                return Err(invalid("IGES exceeds seven-digit record limit"));
            }
            writeln!(
                w,
                "{kind:8}{first:8}       0       0       0       0       0       0{status}D{:7}",
                directory + 1
            )?;
            writeln!(
                w,
                "{kind:8}       0       0{n:8}{form:8}                               0D{:7}",
                directory + 2
            )?;
            directory += 2;
        }
    }
    let mut seq = 0;
    let mut de = 1;
    for i in 0..mesh.faces.len() {
        for data in iges_entities(mesh, i)? {
            for line in records(&data) {
                seq += 1;
                writeln!(w, "{line:<64} {de:7}P{seq:7}")?;
            }
            de += 2;
        }
    }
    writeln!(w, "S      1G      3D{directory:7}P{seq:7}{:40}T      1", "")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Mesh {
        Mesh {
            vertices: vec![
                [0., 0., 0.],
                [25.4, 0., 0.],
                [0., 17., 0.],
                [-0.123456789012345, 0., 5.],
            ],
            faces: vec![[0, 1, 2], [1, 3, 2]],
            lines: vec![],
        }
    }

    #[test]
    fn step_reopens_in_vtx_as_mm_facets() {
        let mesh = sample();
        let mut data = Vec::new();
        step(&mut data, &mesh).unwrap();
        let model = triangulate::triangulate::triangulate_step_with_geometry(data);
        assert_eq!(model.meters_per_unit, Some(0.001));
        assert_eq!(model.stats.num_errors + model.stats.num_panics, 0);
        assert_eq!(model.mesh.triangles.len(), mesh.faces.len());
        for p in mesh.vertices {
            assert!(model
                .mesh
                .verts
                .iter()
                .any(|v| (0..3).all(|i| (v.pos[i] - p[i]).abs() < 1e-10)));
        }
    }

    #[test]
    fn iges_parameter_pointers_match_directory() {
        let mut data = Vec::new();
        iges(&mut data, &sample()).unwrap();
        let text = String::from_utf8(data).unwrap();
        assert!(text.lines().all(|l| l.len() == 80));
        let section = |s| {
            text.lines()
                .filter(move |l| l.as_bytes()[72] == s)
                .collect::<Vec<_>>()
        };
        let dir = section(b'D');
        let params = section(b'P');
        assert_eq!(dir.len(), 8);
        let number = |s: &str| s.trim().parse::<usize>().unwrap();
        let mut first = 0;
        for (i, pair) in dir.chunks_exact(2).enumerate() {
            assert_eq!(number(&pair[0][8..16]), first + 1);
            let end = first + number(&pair[1][24..32]);
            for row in &params[first..end] {
                assert_eq!(number(&row[64..72]), 2 * i + 1);
            }
            assert!(params[end - 1][..64].trim_end().ends_with(';'));
            first = end;
        }
        assert_eq!(first, params.len());
        assert_eq!(number(&section(b'T')[0][25..32]), first);
    }

    #[test]
    fn rejects_degenerate_faces() {
        let mut mesh = sample();
        mesh.faces[0][1] = 0;
        assert!(step(&mut io::sink(), &mesh).is_err());
        assert!(iges(&mut io::sink(), &mesh).is_err());
    }
}
