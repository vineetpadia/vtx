use std::{env, fs, io::{self, Write}, path::Path, time::Instant};
use triangulate::triangulate::{triangulate_step, Triangulated};

mod obj;
mod gltf_mesh;
mod fbx_mesh;
#[path = "fbx_mesh/geometry.rs"]
mod fbx_geometry;
mod indexed_stream;
mod ply;
mod step_stream;

fn write_frame(out: &mut impl Write, header: &str, payload: &[u8]) -> io::Result<()> {
    out.write_all(&(header.len() as u32).to_le_bytes())?;
    out.write_all(header.as_bytes())?;
    out.write_all(payload)
}

type Point = [f32; 3];
type Part<'a, P> = (P, &'a [[u32; 3]], bool);

// Hold transformed points only for the current part. Identity transforms can
// borrow the original buffer, and count-only runs never expand any parts.
fn triangles<'a, P: AsRef<[Point]> + 'a>(
    parts: impl Iterator<Item = Part<'a, P>> + 'a,
) -> impl Iterator<Item = [Point; 3]> + 'a {
    parts.flat_map(|(points, indices, mirrored)| {
        indices.iter().map(move |&[a, b, c]| {
            let face = if mirrored { [a, c, b] } else { [a, b, c] };
            face.map(|i| points.as_ref()[i as usize])
        })
    })
}

fn output_mesh<'a, P: AsRef<[Point]> + 'a>(
    count: usize, parts: impl Iterator<Item = Part<'a, P>> + 'a,
    total: std::time::Duration, output: Option<&str>,
) -> io::Result<()> {
    let ms = total.as_secs_f64() * 1000.0;
    println!("total_ms={ms:.3} triangles={count}");
    if let Some(path) = output {
        let mut file = io::BufWriter::new(fs::File::create(path)?);
        for triangle in triangles(parts) {
            for coordinate in triangle.iter().flatten() {
                file.write_all(&coordinate.to_le_bytes())?;
            }
        }
        file.flush()?;
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args().skip(1);
    let path = args.next().ok_or("Expected a STEP, OBJ, PLY, glTF, GLB, or FBX path")?;
    let output = args.next();
    let start = Instant::now();
    let extension = Path::new(&path).extension().and_then(|ext| ext.to_str())
        .unwrap_or_default().to_ascii_lowercase();
    if extension == "obj" {
        let mesh = obj::load(Path::new(&path))?;
        let total = start.elapsed();
        if output.as_deref() == Some("--stream") {
            let mut writer = indexed_stream::IndexedStream::new(total.as_secs_f64() * 1000.0)?;
            writer.mesh(&mesh.positions, mesh.count, mesh.triangles.iter().map(Vec::as_slice), false, None, None)?;
            writer.finish()?;
            return Ok(());
        }
        let parts = mesh.triangles.iter().map(|batch| (mesh.positions.as_slice(), batch.as_slice(), false));
        output_mesh(mesh.count, parts, total, output.as_deref())?;
        return Ok(());
    }
    if extension == "ply" {
        let model = ply::load(Path::new(&path))?;
        let total = start.elapsed();
        if output.as_deref() == Some("--stream") {
            let mut writer = indexed_stream::IndexedStream::new(total.as_secs_f64() * 1000.0)?;
            if model.triangles.is_empty() {
                writer.point_cloud(&model.positions, model.colors.as_deref())?;
            } else {
                writer.mesh(&model.positions, model.triangles.len(), [model.triangles.as_slice()],
                            false, None, model.colors.as_deref())?;
            }
            writer.finish_with_warning(if model.gaussian {
                "Gaussian splat attributes are displayed as points."
            } else { "" })?;
        } else if model.triangles.is_empty() {
            println!("total_ms={:.3} triangles=0 points={}",
                     total.as_secs_f64() * 1000.0, model.positions.len());
            if let Some(path) = output.as_deref() {
                let mut file = io::BufWriter::new(fs::File::create(path)?);
                for coordinate in model.positions.iter().flatten() {
                    file.write_all(&coordinate.to_le_bytes())?;
                }
                file.flush()?;
            }
        } else {
            let part = (model.positions.as_slice(), model.triangles.as_slice(), false);
            output_mesh(model.triangles.len(), std::iter::once(part), total, output.as_deref())?;
        }
        return Ok(());
    }
    if matches!(extension.as_str(), "glb" | "gltf" | "gltfpack") {
        let with_appearance = output.as_deref() == Some("--stream");
        return gltf_mesh::with_scene_file(Path::new(&path), with_appearance, None, |mesh| {
            let total = start.elapsed();
            if with_appearance {
                let mut writer = indexed_stream::IndexedStream::new(total.as_secs_f64() * 1000.0)?;
                let mut used = std::collections::BTreeSet::new();
                for part in mesh.parts() {
                    writer.mesh(&part.points, part.triangles.len(), [part.triangles], part.mirrored, part.appearance, None)?;
                    if let Some(id) = part.appearance.and_then(|material| material.texture) {
                        used.insert(id);
                    }
                }
                for id in used {
                    writer.texture(id, mesh.textures[&id].as_ref().unwrap())?;
                }
                writer.finish_with_warning(if mesh.incomplete_appearance {
                    "Some glTF textures or transparency settings could not be displayed."
                } else { "" })?;
            } else {
                let parts = mesh.parts().map(|p| (p.points, p.triangles, p.mirrored));
                output_mesh(mesh.count, parts, total, output.as_deref())?;
            }
            Ok(())
        });
    }
    if extension == "fbx" {
        let mesh = fbx_geometry::load(Path::new(&path))?;
        let total = start.elapsed();
        if output.as_deref() == Some("--stream") {
            let mut writer = indexed_stream::IndexedStream::new(total.as_secs_f64() * 1000.0)?;
            for part in mesh.parts() {
                writer.mesh(&part.points, part.triangles.len(), [part.triangles], part.mirrored, None, None)?;
            }
            writer.finish()?;
        } else {
            let parts = mesh.parts().map(|p| (p.points, p.triangles, p.mirrored));
            output_mesh(mesh.count, parts, total, output.as_deref())?;
        }
        return Ok(());
    }
    let input = fs::read(&path)?;
    let read = start.elapsed();
    let Triangulated { mesh, stats, phases: [scan, parse, triangulate], .. } = triangulate_step(input);
    let (scan, parse, elapsed) = (read + scan, read + scan + parse, read + scan + parse + triangulate);
    if output.as_deref() == Some("--stream") {
        if mesh.triangles.is_empty() {
            return Err("native engine returned no triangles".into());
        }
        step_stream::stream(&mesh, parse.as_secs_f64()*1000.0, elapsed.as_secs_f64()*1000.0,
            stats.num_errors + stats.num_panics)?;
        return Ok(());
    }
    println!("read_ms={:.3} scan_ms={:.3} parse_ms={:.3} mesh_ms={:.3} total_ms={:.3} vertices={} triangles={} faces={} errors={} panics={}",
        read.as_secs_f64()*1000.0, (scan-read).as_secs_f64()*1000.0, (parse-scan).as_secs_f64()*1000.0,
        (elapsed-parse).as_secs_f64()*1000.0, elapsed.as_secs_f64()*1000.0,
        mesh.verts.len(), mesh.triangles.len(), stats.num_faces, stats.num_errors, stats.num_panics);
    if let Some(output) = output { mesh.save_stl(&output)?; }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::triangles;
    use std::borrow::Cow;

    #[test]
    fn raw_triangles_keep_part_order_and_reverse_only_mirrored_faces() {
        let [a, b, c] = [[1.0, 0.0, 0.0], [0.0, 2.0, 0.0], [0.0, 0.0, 3.0]];
        let points = [a, b, c];
        let faces = &[[2, 0, 1], [1, 2, 0]][..];
        let parts = vec![
            (Cow::Borrowed(&points[..]), faces, false),
            (Cow::Owned(vec![b, c, a]), faces, true),
        ];
        assert_eq!(triangles(parts.into_iter()).collect::<Vec<_>>(),
                   vec![[c, a, b], [b, c, a], [a, c, b], [c, b, a]]);
    }
}
