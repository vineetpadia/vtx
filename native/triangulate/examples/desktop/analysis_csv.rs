//! World coordinates and lengths in display units; part, body and face numbers start at 1.
use super::vec3::{mul, P};
use std::{fmt::Write, fs::OpenOptions, io::Write as _};

pub fn save(name: &str, mut text: String) -> Result<String, String> {
    let Some(mut path) = rfd::FileDialog::new()
        .add_filter("CSV", &["csv"])
        .set_file_name(name)
        .save_file()
    else {
        return Ok("Export cancelled.".into());
    };
    let mut file = OpenOptions::new();
    match path.extension() {
        Some(ext) if ext.eq_ignore_ascii_case("csv") => file.create(true).truncate(true),
        None => {
            path.set_extension("csv");
            // The dialog didn't confirm replacement at this new path.
            file.create_new(true)
        }
        _ => return Err("Choose a filename ending in .csv.".into()),
    };
    text.insert(0, '\u{feff}');
    file.write(true)
        .open(&path)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(format!("Saved {}", path.display()))
}

// Only application-defined labels and units, never part names or paths.
fn label(s: &str) -> String {
    if s.contains([',', '"', '\r', '\n']) {
        format!("\"{}\"", s.replace('"', "\""))
    } else {
        s.to_owned()
    }
}

fn xyz(p: P, scale: f64) -> String {
    let [x, y, z] = mul(p, scale);
    format!("{x},{y},{z}")
}

pub fn health(r: &super::health::Report, scale: f64, unit: &str) -> String {
    let mut out = String::from("Record,Metric,Value,Unit,X1,Y1,Z1,X2,Y2,Z2\r\n");
    let c = r.counts;
    for (name, count) in [
        ("Bodies", c.bodies),
        ("Triangles", c.triangles),
        ("Shells", c.shells),
        ("Open edges", c.open_edges),
        ("Inconsistent orientation edges", c.inconsistent_edges),
        ("Duplicate faces", c.duplicate_faces),
        ("Degenerate faces", c.degenerate_faces),
        ("Non-manifold edges", c.nonmanifold_edges),
        ("Non-manifold vertices", c.nonmanifold_vertices),
        (
            "Disconnected shells beyond first per body",
            c.disconnected_shells,
        ),
        ("Isolated bodies (disjoint bounds)", c.isolated_bodies),
        (
            "Bodies with unreliable enclosed volume",
            c.unreliable_volumes,
        ),
        (
            "Bodies passing single-shell checks",
            r.closed.iter().filter(|&&ok| ok).count(),
        ),
    ] {
        write!(out, "Count,{name},{count},,,,,,,\r\n").unwrap();
    }
    write!(
        out,
        "Status,Isolation complete,{},,,,,,,\r\n",
        r.isolation_complete
    )
    .unwrap();
    let status = match r.crossings_complete {
        Some(true) => "Finished subset search",
        Some(false) => "Incomplete (work limit; lower bound only)",
        None => "Not run",
    };
    write!(
        out,
        "Status,Within-body self-crossings (excludes shared vertices and coplanar overlaps),{status},,,,,,,\r\n"
    )
    .unwrap();
    if r.crossings_complete.is_some() {
        write!(
            out,
            "Count,{},{},,,,,,,\r\n",
            super::health::CROSSINGS,
            c.crossings
        )
        .unwrap();
    }
    let unit = label(unit);
    for issue in &r.issues {
        for &[a, b] in &issue.lines {
            write!(
                out,
                "Example,{},,{unit},{},{}\r\n",
                label(issue.name),
                xyz(a, scale),
                xyz(b, scale)
            )
            .unwrap();
        }
    }
    out
}

pub fn samples(r: &super::sampling::Report, scale: f64, unit: &str) -> String {
    let mut out = String::from(concat!(
        "Record,Direction,Unit,Count,Skipped,Omitted bodies,Rejected bodies,Min,Max,Mean,RMS,P95,",
        "Distance,Body,Part,Face,X,Y,Z,Other body,Other part,Other face,Other X,Other Y,Other Z\r\n"
    ));
    let unit = label(unit);
    for s in &r.stats {
        write!(
            out,
            "Stats,{},{unit},{},{},{},{},{},{},{},{},{}{}\r\n",
            s.direction.label(),
            s.count,
            s.skipped,
            s.omitted_bodies,
            r.rejected_bodies,
            s.min * scale,
            s.max * scale,
            s.mean * scale,
            s.rms * scale,
            s.p95 * scale,
            ",".repeat(13)
        )
        .unwrap();
    }
    let part = |id: Option<usize>| id.map(|i| (i + 1).to_string()).unwrap_or_default();
    let blanks = ",".repeat(9);
    for s in &r.samples {
        write!(
            out,
            "Sample,{},{unit}{blanks},{},{},{},{},{},{},{},{},{}\r\n",
            s.direction.label(),
            s.value * scale,
            s.body + 1,
            part(s.component),
            s.triangle + 1,
            xyz(s.point, scale),
            s.other_body + 1,
            part(s.other_component),
            s.other_triangle + 1,
            xyz(s.other, scale)
        )
        .unwrap();
    }
    out
}

pub fn clearance(r: &super::clearance::Report, scale: f64, unit: &str) -> String {
    let mut out = String::from(concat!(
        "Nearest,Part A,Part B,Status,Unit,Surface distance,Threshold,Ax,Ay,Az,Bx,By,Bz,",
        "Tested,Flagged,Within threshold,Contacts,Crossings,Possible enclosures,Truncated\r\n"
    ));
    let unit = label(unit);
    // Include the nearest even when clear, but never double-count a flagged nearest.
    for p in std::iter::once(&r.nearest).chain(r.pairs.iter().filter(|p| **p != r.nearest)) {
        write!(
            out,
            "{},{},{},{},{unit},{},{},{},{},{},{},{},{},{},{},{}\r\n",
            *p == r.nearest,
            p.a + 1,
            p.b + 1,
            p.status.label(),
            p.distance * scale,
            r.threshold * scale,
            xyz(p.p, scale),
            xyz(p.q, scale),
            r.tested,
            r.flagged,
            r.within,
            r.contacts,
            r.crossings,
            r.possible_enclosures,
            r.truncated
        )
        .unwrap();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::sampling::{Direction, Report, Sample, Stats};

    #[test]
    fn health_exports_crossing_scope_partial_counts_and_segments() {
        use super::super::{geometry::Body, health, spatial::Bvh};
        use std::sync::atomic::AtomicBool;
        let stop = AtomicBool::new(false);
        let bodies = [Body {
            component: None,
            triangles: vec![
                [[0., 0., 0.], [4., 0., 0.], [0., 4., 0.]],
                [[1., 1., -2.], [1., 1., 2.], [2., 1., 2.]],
            ],
        }];
        let trees = [Bvh::build(&bodies[0].triangles, &stop).unwrap()];
        let mut r = health::inspect(&bodies, &stop).unwrap();
        assert!(super::health(&r, 10., "mm").contains("Not run"));
        health::check_crossings(&mut r, &bodies, &trees, &stop).unwrap();
        r.crossings_complete = Some(false);
        let csv = super::health(&r, 10., "mm");
        assert!(csv.lines().all(|line| line.split(',').count() == 10));
        assert!(csv.contains("coplanar overlaps"));
        assert!(csv.contains("Incomplete"));
        assert!(csv.contains(&format!("Count,{},1,", health::CROSSINGS)));
        assert!(csv.contains(&format!(
            "Example,{},,mm,10,10,0,15,10,0",
            health::CROSSINGS
        )));
    }

    #[test]
    fn stats_and_witnesses_share_units_and_columns() {
        let direction = Direction::FromReference;
        let r = Report {
            stats: vec![Stats {
                direction,
                count: 1,
                skipped: 2,
                omitted_bodies: 0,
                min: 0.5,
                max: 0.5,
                mean: 0.5,
                rms: 0.5,
                p95: 0.5,
            }],
            samples: vec![Sample {
                direction,
                point: [1., 0., 0.],
                other: [1., 0., 0.5],
                value: 0.5,
                body: 0,
                component: None,
                triangle: 3,
                other_body: 0,
                other_component: Some(9),
                other_triangle: 0,
            }],
            rejected_bodies: 0,
        };
        let csv = super::samples(&r, 10., "mm");
        let rows: Vec<Vec<_>> = csv.lines().map(|line| line.split(',').collect()).collect();
        assert!(rows.iter().all(|row| row.len() == 25));
        assert_eq!(
            &rows[1][2..12],
            &["mm", "1", "2", "0", "0", "5", "5", "5", "5", "5"]
        );
        assert_eq!(
            &rows[2][12..],
            &["5", "1", "", "4", "10", "0", "0", "1", "10", "1", "10", "0", "5"]
        );
    }
}
