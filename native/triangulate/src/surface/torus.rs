use super::*;
use std::f64::consts::TAU;

// Chord budget in model units, split between the two circular directions.
// This controls interior samples, not the independently sampled trim curves.
const CHORD_ERROR: f64 = 0.02;

fn segments(radius: f64, sweep: f64) -> usize {
    // Invert sagitta = 2*r*sin(step/4)^2 without subtracting nearly equal floats.
    let step = 4.0 * (CHORD_ERROR / (4.0 * radius)).sqrt().min(1.0).asin();
    (sweep / step.min(PI / 2.0)).ceil() as usize
}

pub(super) fn sample(
    surface: &Surface,
    major: f64,
    minor: f64,
    pts: &mut Vec<(f64, f64)>,
    verts: &mut Vec<Vertex>,
) -> Result<(), Error> {
    if !major.is_finite() || !minor.is_finite() || major == 0.0 || minor == 0.0 {
        return Err(Error::InvalidFacePosition);
    }
    // In lower(), projected radius encodes major angle and polar angle
    // encodes minor angle. Sample the trimmed radial interval and a periodic
    // minor ring, so a trim crossing the atan2 seam needs no special case.
    let (xmin, xmax, ymin, ymax) = Surface::bbox(pts);
    let (mut lo, mut hi) = (f64::INFINITY, 0.0_f64);
    for &(x, y) in pts.iter() {
        let r = x.hypot(y);
        lo = lo.min(r);
        hi = hi.max(r);
    }
    if hi <= lo {
        return Ok(());
    }
    let sweep = (hi - lo) * TAU * (minor / major).abs();
    let rows = segments(major.abs() + minor.abs(), sweep);
    let cols = segments(minor.abs(), TAU);
    // Reject pathological inputs rather than silently relaxing the tolerance.
    if rows == 0 || rows.saturating_mul(cols) > 1_000_000 {
        return Err(Error::SamplingLimit);
    }
    // Stagger rings by an irrational fraction of one pitch. Aligned spokes
    // otherwise put many collinear points on radial trim constraints in CDT.
    for i in 0..rows {
        let r = lo + (hi - lo) * ((i as f64 + 0.5) / rows as f64);
        let phase = ((i + 1) as f64 * 0.3819660112501051).fract();
        for j in 0..cols {
            let angle = TAU * (j as f64 + phase) / cols as f64;
            let (sin, cos) = angle.sin_cos();
            let (x, y) = (r * cos, r * sin);
            if x <= xmin || x >= xmax || y <= ymin || y >= ymax {
                continue;
            }
            if let Some(pos) = surface.raise(DVec2::new(x, y)) {
                pts.push((x, y));
                verts.push(Vertex {
                    pos,
                    color: DVec3::zeros(),
                });
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chord_budget_scales_with_radius_and_sweep() {
        assert!(segments(1., TAU) < segments(10., TAU));
        assert!(segments(10., PI) < segments(10., TAU));
        for radius in [0.001, 0.1, 1., 12., 1000.] {
            for sweep in [0.01, PI, TAU] {
                let half = sweep / (2.0 * segments(radius, sweep) as f64);
                assert!(radius * (1.0 - half.cos()) <= CHORD_ERROR / 2.0);
            }
        }
    }

    #[test]
    fn excessive_grid_is_rejected_before_allocation() {
        let surface = Surface::new_torus(DVec3::zeros(), DVec3::x(), 3e9, 1e9);
        let mut pts = vec![(1., 0.), (0., 2.)];
        let mut verts = Vec::new();
        assert!(matches!(
            sample(&surface, 3e9, 1e9, &mut pts, &mut verts),
            Err(Error::SamplingLimit)
        ));
        assert!(verts.is_empty());
    }

    #[test]
    fn samples_lie_on_torus_and_preserve_contour() {
        let surface = Surface::new_torus(DVec3::zeros(), DVec3::x(), 3., 1.);
        let contour = [(-1., 0.), (0., 2.), (2., 0.), (0., -2.)];
        let mut pts = contour.to_vec();
        let mut verts = Vec::new();
        sample(&surface, 3., 1., &mut pts, &mut verts).unwrap();
        assert_eq!(&pts[..4], &contour);
        assert!(!verts.is_empty() && verts.len() < 1024);
        assert_eq!(pts.len(), 4 + verts.len());
        // A fixed half-pitch offset on this odd-sized ring puts a whole
        // spoke on the negative X axis, a common radial trim constraint.
        assert!(pts[4..]
            .iter()
            .all(|&(x, y)| x.abs() > 1e-12 && y.abs() > 1e-12));
        for v in verts {
            let p = v.pos;
            assert!(((p.y.hypot(p.z) - 3.).hypot(p.x) - 1.).abs() < 1e-10);
        }
    }
}
