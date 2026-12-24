//! Double-precision 3-vector arithmetic for recognized CAD features.
pub type P = [f64; 3];
pub fn add(a: P, b: P) -> P {
    [0, 1, 2].map(|i| a[i] + b[i])
}
pub fn sub(a: P, b: P) -> P {
    [0, 1, 2].map(|i| a[i] - b[i])
}
pub fn mul(a: P, s: f64) -> P {
    a.map(|v| v * s)
}
pub fn dot(a: P, b: P) -> f64 {
    (0..3).map(|i| a[i] * b[i]).sum()
}
pub fn cross(a: P, b: P) -> P {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
pub fn length(a: P) -> f64 {
    dot(a, a).sqrt()
}
pub fn unit(a: P) -> Option<P> {
    let n = length(a);
    (n > 1e-20 && n.is_finite()).then(|| mul(a, 1. / n))
}
/// Distance from `p` to the 2D segment `a`-`b`, and the parameter of the
/// closest point along it.
pub fn segment_distance_2d(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> (f64, f64) {
    let d = [b[0] - a[0], b[1] - a[1]];
    let t = (((p[0] - a[0]) * d[0] + (p[1] - a[1]) * d[1]) / (d[0] * d[0] + d[1] * d[1]).max(1e-20))
        .clamp(0., 1.);
    ((p[0] - a[0] - t * d[0]).hypot(p[1] - a[1] - t * d[1]), t)
}
