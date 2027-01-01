use super::Mesh;
use serde_json::json;
use std::io::{self, Seek, Write};

pub(super) fn stl(w: &mut dyn Write, m: &Mesh) -> io::Result<()> {
    let mut header = [0; 80];
    header[..8].copy_from_slice(b"VTX (mm)");
    w.write_all(&header)?;
    w.write_all(&(m.faces.len() as u32).to_le_bytes())?;
    for face in &m.faces {
        let [a, b, c] = face.map(|i| m.vertices[i as usize]);
        use super::super::vec3::{cross, length, sub};
        let n = cross(sub(b, a), sub(c, a));
        let len = length(n);
        let normal = if len > 0. {
            n.map(|x| x / len)
        } else {
            [0.; 3]
        };
        for v in [normal, a, b, c].iter().flatten() {
            w.write_all(&(*v as f32).to_le_bytes())?;
        }
        w.write_all(&[0; 2])?;
    }
    Ok(())
}

pub(super) fn obj(w: &mut dyn Write, m: &Mesh) -> io::Result<()> {
    writeln!(w, "# VTX (mm)")?;
    for [x, y, z] in &m.vertices {
        writeln!(w, "v {x} {y} {z}")?;
    }
    for [a, b, c] in &m.faces {
        writeln!(w, "f {} {} {}", a + 1, b + 1, c + 1)?;
    }
    Ok(())
}

pub(super) fn ply(w: &mut dyn Write, m: &Mesh) -> io::Result<()> {
    writeln!(w,"ply\nformat binary_little_endian 1.0\ncomment VTX (mm)\nelement vertex {}\nproperty float x\nproperty float y\nproperty float z\nelement face {}\nproperty list uchar int vertex_indices\nend_header",m.vertices.len(),m.faces.len())?;
    for v in m.vertices.iter().flatten() {
        w.write_all(&(*v as f32).to_le_bytes())?;
    }
    for face in &m.faces {
        w.write_all(&[3])?;
        for i in face {
            w.write_all(&i.to_le_bytes())?;
        }
    }
    Ok(())
}

pub(super) fn gltf(w: &mut dyn Write, m: &Mesh, binary: bool) -> io::Result<()> {
    let size = (m.vertices.len() + m.faces.len()) * 12;
    let mut data = Vec::with_capacity(size);
    let mut lo = [f32::INFINITY; 3];
    let mut hi = [f32::NEG_INFINITY; 3];
    for p in &m.vertices {
        for i in 0..3 {
            let v = (p[i] * 0.001) as f32;
            lo[i] = lo[i].min(v);
            hi[i] = hi[i].max(v);
            data.extend_from_slice(&v.to_le_bytes());
        }
    }
    let offset = data.len();
    for i in m.faces.iter().flatten() {
        data.extend_from_slice(&i.to_le_bytes());
    }
    let mut doc = json!({"asset":{"version":"2.0","generator":"VTX"},"scene":0,"scenes":[{"nodes":[0]}],"nodes":[{"mesh":0}],
        "meshes":[{"primitives":[{"attributes":{"POSITION":0},"indices":1}]}],
        "buffers":[{"byteLength":size}],
        "bufferViews":[{"buffer":0,"byteLength":offset,"target":34962},{"buffer":0,"byteOffset":offset,"byteLength":size-offset,"target":34963}],
        "accessors":[{"bufferView":0,"componentType":5126,"count":m.vertices.len(),"type":"VEC3","min":lo,"max":hi},
        {"bufferView":1,"componentType":5125,"count":m.faces.len()*3,"type":"SCALAR"}]});
    if !binary {
        doc["buffers"][0]["uri"] = format!(
            "data:application/octet-stream;base64,{}",
            base64_simd::STANDARD.encode_to_string(&data)
        )
        .into();
        return serde_json::to_writer(w, &doc).map_err(io::Error::other);
    }
    let mut text = serde_json::to_vec(&doc)?;
    text.resize(text.len().next_multiple_of(4), b' ');
    w.write_all(b"glTF")?;
    for n in [2, 28 + text.len() + size, text.len()] {
        w.write_all(&(n as u32).to_le_bytes())?;
    }
    w.write_all(b"JSON")?;
    w.write_all(&text)?;
    w.write_all(&(size as u32).to_le_bytes())?;
    w.write_all(b"BIN\0")?;
    w.write_all(&data)
}

pub(super) fn archive(w: impl Write + Seek, m: &Mesh, ifc: bool) -> io::Result<()> {
    let mut zip = zip::ZipWriter::new(w);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    if ifc {
        zip.start_file("model.ifc", options)?;
        super::exchange::ifc(&mut zip, m)?;
    } else {
        zip.start_file("[Content_Types].xml", options)?;
        zip.write_all(br#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="model" ContentType="application/vnd.ms-package.3dmanufacturing-3dmodel+xml"/></Types>"#)?;
        zip.start_file("_rels/.rels", options)?;
        zip.write_all(br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="r1" Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel" Target="/3D/3dmodel.model"/></Relationships>"#)?;
        zip.start_file("3D/3dmodel.model", options)?;
        let mut xml = io::BufWriter::new(&mut zip);
        xml.write_all(br#"<model unit="millimeter" xml:lang="en-US" xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02"><resources><object id="1" type="model"><mesh><vertices>"#)?;
        for [x, y, z] in &m.vertices {
            writeln!(xml, r#"<vertex x="{x}" y="{y}" z="{z}"/>"#)?;
        }
        xml.write_all(b"</vertices><triangles>")?;
        for [a, b, c] in &m.faces {
            writeln!(xml, r#"<triangle v1="{a}" v2="{b}" v3="{c}"/>"#)?;
        }
        xml.write_all(br#"</triangles></mesh></object></resources><build><item objectid="1"/></build></model>"#)?;
        xml.flush()?;
    }
    zip.finish()?;
    Ok(())
}
