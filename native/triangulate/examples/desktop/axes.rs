//! Which way a model stands: a rotation from its own axes to the viewer's, where
//! Front faces +Z and Top faces +Y. Geometry and coordinates never change.
use nalgebra_glm as glm;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Change {
    YUp,
    ZUp,
    /// The outward direction of a face, in model axes.
    Top([f32; 3]),
    Front([f32; 3]),
    /// Keep looking from here and call it Front.
    ThisView,
    Reset,
}

/// Directions this close to a model axis mean that axis.
const SNAP: f32 = 0.004;

fn tidy(v: glm::Vec3) -> glm::Vec3 {
    let v = v.normalize();
    (0..3)
        .find(|&i| 1. - v[i].abs() < SNAP * SNAP * 0.5)
        .map_or(v, |i| {
            let mut axis = glm::Vec3::zeros();
            axis[i] = v[i].signum();
            axis
        })
}

/// The rotation that brings model directions `up` and `front` to +Y and +Z.
fn standing(up: glm::Vec3, front: glm::Vec3) -> glm::Quat {
    let right = up.cross(&front);
    let rows = glm::mat3(right.x, right.y, right.z, up.x, up.y, up.z, front.x, front.y, front.z);
    glm::quat_normalize(&glm::mat3_to_quat(&rows))
}

fn directions(base: &glm::Quat) -> [glm::Vec3; 2] {
    let back = glm::quat_conjugate(base);
    [glm::Vec3::y(), glm::Vec3::z()].map(|v| tidy(glm::quat_rotate_vec3(&back, &v)))
}

/// `v` without its part along `n`, unless they are nearly parallel.
fn beside(v: glm::Vec3, n: glm::Vec3) -> Option<glm::Vec3> {
    let rest = v - n * v.dot(&n);
    (rest.norm() > 0.02).then(|| tidy(rest))
}

pub fn with_top(base: &glm::Quat, top: [f32; 3]) -> glm::Quat {
    let [up, front] = directions(base);
    let top = tidy(top.into());
    // Tipping the front up to the top brings the old bottom to the front.
    let front = beside(front, top).unwrap_or_else(|| if front.dot(&top) > 0. { -up } else { up });
    standing(top, front)
}

pub fn with_front(base: &glm::Quat, face: [f32; 3]) -> glm::Quat {
    let [up, front] = directions(base);
    let face = tidy(face.into());
    let up = beside(up, face).unwrap_or_else(|| if up.dot(&face) > 0. { -front } else { front });
    standing(up, face)
}

pub fn y_up() -> glm::Quat {
    glm::quat_identity()
}

pub fn z_up() -> glm::Quat {
    with_top(&y_up(), [0., 0., 1.])
}

pub fn same(a: &glm::Quat, b: &glm::Quat) -> bool {
    a.coords.dot(&b.coords).abs() > 1. - 1e-6
}

pub fn apply(change: Change, base: &glm::Quat, view: &glm::Quat, default: glm::Quat) -> glm::Quat {
    match change {
        Change::YUp => y_up(),
        Change::ZUp => z_up(),
        Change::Top(n) => with_top(base, n),
        Change::Front(n) => with_front(base, n),
        Change::ThisView => {
            let [up, front] = directions(view);
            // Snapping each direction alone can leave them slightly askew.
            beside(up, front).map_or(*base, |up| standing(up, front))
        }
        Change::Reset => default,
    }
}

/// A model axis such as `z` or `-y`, for the command line.
pub fn axis(name: &str) -> Option<[f32; 3]> {
    let (sign, name) = name.strip_prefix('-').map_or((1., name.strip_prefix('+').unwrap_or(name)), |n| (-1., n));
    let i = ["x", "y", "z"].iter().position(|a| a.eq_ignore_ascii_case(name))?;
    let mut axis = [0.; 3];
    axis[i] = sign;
    Some(axis)
}

/// Model directions of Top and Front, as `+Z` or a vector when tilted.
pub fn describe(base: &glm::Quat) -> [String; 2] {
    directions(base).map(|v| {
        match (0..3).find(|&i| v[i].abs() == 1.) {
            Some(i) => format!("{}{}", if v[i] < 0. { '-' } else { '+' }, ["X", "Y", "Z"][i]),
            None => format!("{:.4},{:.4},{:.4}", v.x, v.y, v.z),
        }
    })
}

/// Whether the "new models are Z up" setting applies. Other formats define
/// their own up direction, or are already converted by the reader.
pub fn default_for(path: &Path, z: bool) -> glm::Quat {
    const PLAIN: [&str; 9] = ["step", "stp", "p21", "stl", "3mf", "obj", "ply", "iges", "igs"];
    let plain = path.extension().and_then(|e| e.to_str())
        .is_some_and(|e| PLAIN.iter().any(|p| e.eq_ignore_ascii_case(p)));
    if z && plain { z_up() } else { y_up() }
}

const LIMIT: usize = 500;

/// Newest first. Files are identified by a hash: this list reveals no names.
#[derive(Serialize, Deserialize)]
struct Entry {
    file: String,
    rotation: [f32; 4],
}

fn identify(path: &Path) -> String {
    let path = path.canonicalize().unwrap_or_else(|_| path.to_owned());
    format!("{:x}", Sha256::digest(super::recent::key(&path).to_string_lossy().as_bytes()))
}

fn list() -> Option<PathBuf> {
    super::recent::state_file("orientations.json")
}

fn read(list: &Path) -> Vec<Entry> {
    fs::read(list).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

fn find(list: &Path, path: &Path) -> Option<glm::Quat> {
    let id = identify(path);
    let [x, y, z, w] = read(list).into_iter().find(|e| e.file == id)?.rotation;
    let q = glm::quat(x, y, z, w);
    (q.norm() - 1.).abs().lt(&0.01).then(|| glm::quat_normalize(&q))
}

pub fn load(path: &Path, default: glm::Quat) -> glm::Quat {
    list().and_then(|list| find(&list, path)).unwrap_or(default)
}

pub fn save(path: &Path, base: &glm::Quat, default: glm::Quat) -> io::Result<()> {
    let list = list().ok_or(io::ErrorKind::NotFound)?;
    store(&list, path, (!same(base, &default)).then_some(base))
}

fn store(list: &Path, path: &Path, base: Option<&glm::Quat>) -> io::Result<()> {
    let id = identify(path);
    let mut entries = read(list);
    entries.retain(|e| e.file != id);
    if let Some(base) = base {
        entries.insert(0, Entry { file: id, rotation: base.coords.into() });
    }
    entries.truncate(LIMIT);
    if let Some(folder) = list.parent() {
        fs::create_dir_all(folder)?;
    }
    let temp = list.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&temp, serde_json::to_vec(&entries)?)?;
    fs::rename(&temp, list).inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(base: &glm::Quat, v: [f32; 3]) -> [f32; 3] {
        glm::quat_rotate_vec3(base, &v.into()).into()
    }
    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        (0..3).all(|i| (a[i] - b[i]).abs() < 1e-5)
    }

    #[test]
    fn z_up_puts_minus_y_in_front_and_keeps_x_to_the_right() {
        let q = z_up();
        assert!(close(seen(&q, [0., 0., 1.]), [0., 1., 0.]));
        assert!(close(seen(&q, [0., -1., 0.]), [0., 0., 1.]));
        assert!(close(seen(&q, [1., 0., 0.]), [1., 0., 0.]));
        assert_eq!(describe(&q), ["+Z", "-Y"]);
        assert_eq!(describe(&y_up()), ["+Y", "+Z"]);
    }

    #[test]
    fn any_face_can_become_top_or_front() {
        let tilted = [0.6f32, 0.64, 0.48];
        for base in [y_up(), z_up(), with_top(&y_up(), tilted)] {
            for x in -1..=1 {
                for y in -1..=1 {
                    for z in -1..=1 {
                        if (x, y, z) == (0, 0, 0) { continue; }
                        let n: [f32; 3] = glm::vec3(x as f32, y as f32, z as f32).normalize().into();
                        for n in [n, tilted] {
                            let top = with_top(&base, n);
                            let front = with_front(&base, n);
                            assert!(close(seen(&top, n), [0., 1., 0.]), "{n:?}");
                            assert!(close(seen(&front, n), [0., 0., 1.]), "{n:?}");
                            // A rotation, never a mirror image.
                            for q in [top, front] {
                                let [a, b, c] = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]].map(|v| glm::Vec3::from(seen(&q, v)));
                                assert!((a.cross(&b) - c).norm() < 1e-4);
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn choosing_a_front_keeps_the_chosen_top_upright() {
        let q = with_front(&z_up(), [1., 0., 0.]);
        assert_eq!(describe(&q), ["+Z", "+X"]);
        // Mesh normals carry rounding: nearly an axis is that axis.
        assert_eq!(describe(&with_top(&y_up(), [1e-4, -2e-4, 0.99999])), ["+Z", "-Y"]);
        let view = with_front(&z_up(), [1., 0., 0.]);
        assert!(same(&apply(Change::ThisView, &y_up(), &view, y_up()), &view));
    }

    #[test]
    fn orientations_are_kept_per_file_without_its_name() {
        let folder = std::env::temp_dir().join(format!("vtx-axes-{}", std::process::id()));
        let list = folder.join("orientations.json");
        let [a, b] = ["/models/secret-a.step", "/models/b.step"].map(Path::new);
        store(&list, a, Some(&z_up())).unwrap();
        store(&list, b, Some(&with_front(&y_up(), [1., 0., 0.]))).unwrap();
        assert!(same(&find(&list, a).unwrap(), &z_up()));
        assert!(!fs::read_to_string(&list).unwrap().contains("secret"));
        store(&list, a, None).unwrap();
        assert!(find(&list, a).is_none() && find(&list, b).is_some());
        fs::write(&list, "not json").unwrap();
        assert!(find(&list, b).is_none());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn the_default_leaves_formats_with_a_known_up_alone() {
        assert!(same(&default_for(Path::new("a.STEP"), true), &z_up()));
        assert!(same(&default_for(Path::new("a.glb"), true), &y_up()));
        assert!(same(&default_for(Path::new("a.step"), false), &y_up()));
        assert_eq!(axis("-y"), Some([0., -1., 0.]));
        assert_eq!(axis("w"), None);
    }
}
