use super::*;

// A lone VERTEX_LOOP marks a pole, not a trimming curve. There is no
// planar boundary for constrained triangulation on this closed surface.
pub(super) fn is_pole(s: &StepFile, bound: FaceBound) -> bool {
    let id = match &s[bound] {
        Entity::FaceBound(b) => b.bound,
        Entity::FaceOuterBound(b) => b.bound,
        _ => return false,
    };
    matches!(&s[id], Entity::VertexLoop(_))
}

pub(super) fn append(mesh: &mut Mesh, center: DVec3, radius: f64, outward: bool) {
    const SLICES: u32 = 48;
    const STACKS: u32 = SLICES / 2;
    let north = mesh.verts.len() as u32;
    let mut vertex = |unit: DVec3| {
        mesh.verts.push(mesh::Vertex {
            pos: center + unit * radius,
            norm: if outward { unit } else { -unit },
            color: DVec3::zeros(),
        });
    };
    vertex(DVec3::z());
    for i in 1..STACKS {
        let (r, z) = (std::f64::consts::PI * i as f64 / STACKS as f64).sin_cos();
        for j in 0..SLICES {
            let (y, x) = (std::f64::consts::TAU * j as f64 / SLICES as f64).sin_cos();
            vertex(DVec3::new(r * x, r * y, z));
        }
    }
    vertex(-DVec3::z());
    let south = mesh.verts.len() as u32 - 1;

    // Share both poles and wrap each ring without duplicating the seam.
    let mut triangle = |a, b, c| {
        mesh.triangles.push(Triangle {
            verts: if outward {
                U32Vec3::new(a, b, c)
            } else {
                U32Vec3::new(a, c, b)
            },
        });
    };
    for j in 0..SLICES {
        let next = (j + 1) % SLICES;
        let mut a = north + 1 + j;
        let mut b = north + 1 + next;
        triangle(north, a, b);
        for _ in 1..STACKS - 1 {
            triangle(a, a + SLICES, b);
            triangle(b, a + SLICES, b + SLICES);
            a += SLICES;
            b += SLICES;
        }
        triangle(a, south, b);
    }
}
