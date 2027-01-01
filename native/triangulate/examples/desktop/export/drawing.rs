use super::Mesh;
use crate::desktop::{model::Scene, readback::read_buffer};
use std::convert::{TryFrom, TryInto};
use std::io::{self, Write};

/// ASCII DXF, R2000 (the first revision with $INSUNITS).
pub(super) fn dxf(w: &mut dyn Write, mesh: &Mesh) -> io::Result<()> {
    fn corner(w: &mut dyn Write, mesh: &Mesh, i: usize, index: u32) -> io::Result<()> {
        let [x, y, z] = *mesh
            .vertices
            .get(index as usize)
            .filter(|p| p.iter().all(|v| v.is_finite()))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Invalid DXF vertex"))?;
        write!(
            w,
            "{}\r\n{x}\r\n{}\r\n{y}\r\n{}\r\n{z}\r\n",
            10 + i,
            20 + i,
            30 + i
        )
    }
    w.write_all(b"0\r\nSECTION\r\n2\r\nHEADER\r\n9\r\n$ACADVER\r\n1\r\nAC1015\r\n9\r\n$INSUNITS\r\n70\r\n4\r\n0\r\nENDSEC\r\n0\r\nSECTION\r\n2\r\nENTITIES\r\n")?;
    let mut handle = 0x100_u64;
    for &[a, b, c] in &mesh.faces {
        write!(
            w,
            "0\r\n3DFACE\r\n5\r\n{handle:X}\r\n100\r\nAcDbEntity\r\n8\r\n0\r\n100\r\nAcDbFace\r\n"
        )?;
        handle += 1;
        // A triangular 3DFACE repeats its third corner in slot four.
        for (i, &index) in [a, b, c, c].iter().enumerate() {
            corner(w, mesh, i, index)?;
        }
    }
    for line in &mesh.lines {
        write!(
            w,
            "0\r\nLINE\r\n5\r\n{handle:X}\r\n100\r\nAcDbEntity\r\n8\r\n0\r\n100\r\nAcDbLine\r\n"
        )?;
        handle += 1;
        for (i, &index) in line.iter().enumerate() {
            corner(w, mesh, i, index)?;
        }
    }
    w.write_all(b"0\r\nENDSEC\r\n0\r\nEOF\r\n")
}

pub(super) fn wires(
    scene: &Scene,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    scale: f64,
) -> Result<Mesh, String> {
    let mut mesh = Mesh {
        vertices: vec![],
        faces: vec![],
        lines: vec![],
    };
    for part in scene
        .parts
        .iter()
        .filter(|part| part.lines && part.count != 0)
    {
        // Builder::add_dxf packs two xyz f32 endpoints and a four-byte color.
        let bytes = read_buffer(&part.positions, device, queue)?;
        if bytes.len() / 28 < part.count as usize {
            return Err("Truncated line buffer".into());
        }
        for segment in bytes.chunks_exact(28).take(part.count as usize) {
            let a = u32::try_from(mesh.vertices.len()).map_err(|_| "Too many line vertices")?;
            for endpoint in segment[..24].chunks_exact(12) {
                let point = [0, 4, 8].map(|i| {
                    f64::from(f32::from_le_bytes(endpoint[i..i + 4].try_into().unwrap())) * scale
                });
                if !point.iter().all(|v| v.is_finite()) {
                    return Err("Invalid line coordinates".into());
                }
                mesh.vertices.push(point);
            }
            mesh.lines.push([a, a + 1]);
        }
    }
    Ok(mesh)
}

#[test]
fn dxf_round_trip_preserves_triangle_line_and_units() {
    let mesh = Mesh {
        vertices: vec![[1., 2., 3.], [4., 2., 3.], [1., 2., 8.]],
        faces: vec![[0, 1, 2]],
        lines: vec![[2, 0]],
    };
    let mut bytes = Vec::new();
    dxf(&mut bytes, &mesh).unwrap();
    let mut drawing = dxf::Drawing::load(&mut bytes.as_slice()).unwrap();
    let scene = crate::dxf_drawing::from_drawing(&drawing).unwrap();
    assert_eq!(scene.meters_per_unit, Some(0.001));
    assert!(!scene.plan_view);
    assert_eq!(
        scene.triangles,
        [[[1., 2., 3.], [4., 2., 3.], [1., 2., 8.]]]
    );
    assert_eq!(scene.segments.len(), 1);
    assert_eq!(scene.segments[0].a, [1., 2., 8.]);
    assert_eq!(scene.segments[0].b, [1., 2., 3.]);
    drawing.header.default_drawing_units = dxf::enums::Units::Inches;
    let scene = crate::dxf_drawing::from_drawing(&drawing).unwrap();
    assert_eq!(scene.meters_per_unit, Some(0.0254));
}
