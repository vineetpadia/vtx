use super::Mesh;
use std::convert::TryFrom;
use std::io::{self, Write};

// FBX 7.5 uses 64-bit absolute node offsets but still has 32-bit array lengths.
// Only the small scene tree is allocated here; both mesh arrays stream directly.
const VERSION: u32 = 7500;
const END: [u8; 25] = [0; 25];

enum Prop {
    Text(&'static str),
    Int(i32),
    Id(i64),
    Double(f64),
    Positions(u32),
    Indices(u32),
}

impl Prop {
    fn len(&self) -> u64 {
        match *self {
            Self::Text(s) => 5 + s.len() as u64,
            Self::Int(_) => 5,
            Self::Id(_) | Self::Double(_) => 9,
            Self::Positions(n) | Self::Indices(n) => 13 + u64::from(n),
        }
    }

    fn write(&self, w: &mut dyn Write, mesh: &Mesh) -> io::Result<()> {
        match *self {
            Self::Text(s) => {
                w.write_all(b"S")?;
                w.write_all(&(s.len() as u32).to_le_bytes())?;
                w.write_all(s.as_bytes())
            }
            Self::Int(i) => {
                w.write_all(b"I")?;
                w.write_all(&i.to_le_bytes())
            }
            Self::Id(i) => {
                w.write_all(b"L")?;
                w.write_all(&i.to_le_bytes())
            }
            Self::Double(d) => {
                w.write_all(b"D")?;
                w.write_all(&d.to_le_bytes())
            }
            Self::Positions(n) => {
                array_header(w, b'd', n / 8, n)?;
                for v in mesh.vertices.iter().flatten() {
                    w.write_all(&v.to_le_bytes())?;
                }
                Ok(())
            }
            Self::Indices(n) => {
                array_header(w, b'i', n / 4, n)?;
                for &[a, b, c] in &mesh.faces {
                    // The last control point of a polygon is bitwise complemented.
                    for i in [a, b, !c] {
                        w.write_all(&i.to_le_bytes())?;
                    }
                }
                Ok(())
            }
        }
    }
}

fn array_header(w: &mut dyn Write, tag: u8, count: u32, bytes: u32) -> io::Result<()> {
    w.write_all(&[tag])?;
    w.write_all(&count.to_le_bytes())?;
    w.write_all(&0u32.to_le_bytes())?; // uncompressed
    w.write_all(&bytes.to_le_bytes())
}

struct Node(&'static str, Vec<Prop>, Vec<Node>);

impl Node {
    fn properties_len(&self) -> u64 {
        self.1.iter().map(Prop::len).sum()
    }

    fn len(&self) -> u64 {
        END.len() as u64
            + self.0.len() as u64
            + self.properties_len()
            + self.2.iter().map(Node::len).sum::<u64>()
            + if self.2.is_empty() {
                0
            } else {
                END.len() as u64
            }
    }

    fn write(&self, w: &mut dyn Write, mesh: &Mesh, start: u64) -> io::Result<u64> {
        let end = start + self.len();
        w.write_all(&end.to_le_bytes())?;
        w.write_all(&(self.1.len() as u64).to_le_bytes())?;
        w.write_all(&self.properties_len().to_le_bytes())?;
        w.write_all(&[self.0.len() as u8])?;
        w.write_all(self.0.as_bytes())?;
        for prop in &self.1 {
            prop.write(w, mesh)?;
        }
        if !self.2.is_empty() {
            let mut pos = start + END.len() as u64 + self.0.len() as u64 + self.properties_len();
            for child in &self.2 {
                pos = child.write(w, mesh, pos)?;
            }
            w.write_all(&END)?;
        }
        Ok(end)
    }
}

pub(super) fn fbx(w: &mut dyn Write, mesh: &Mesh) -> io::Result<()> {
    use Prop::*;
    let bytes = |count: usize, stride: u32| {
        u32::try_from(count)
            .ok()
            .and_then(|n| n.checked_mul(stride))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "FBX array exceeds 4 GiB"))
    };
    let leaf = |name, prop| Node(name, vec![prop], vec![]);
    let setting = |name, kind, value| {
        Node(
            "P",
            vec![Text(name), Text(kind), Text(""), Text(""), value],
            vec![],
        )
    };
    let link = |from, to| Node("C", vec![Text("OO"), Id(from), Id(to)], vec![]);
    let nodes = [
        Node(
            "FBXHeaderExtension",
            vec![],
            vec![
                leaf("FBXHeaderVersion", Int(1003)),
                leaf("FBXVersion", Int(VERSION as i32)),
                leaf("Creator", Text("VTX")),
            ],
        ),
        Node(
            "GlobalSettings",
            vec![],
            vec![
                leaf("Version", Int(1000)),
                Node(
                    "Properties70",
                    vec![],
                    vec![
                        setting("UpAxis", "int", Int(1)),
                        setting("UpAxisSign", "int", Int(1)),
                        setting("FrontAxis", "int", Int(2)),
                        setting("FrontAxisSign", "int", Int(1)),
                        setting("CoordAxis", "int", Int(0)),
                        setting("CoordAxisSign", "int", Int(1)),
                        // FBX expresses the size of one coordinate unit in centimeters.
                        setting("UnitScaleFactor", "double", Double(0.1)),
                        setting("OriginalUnitScaleFactor", "double", Double(0.1)),
                    ],
                ),
            ],
        ),
        Node(
            "Objects",
            vec![],
            vec![
                Node(
                    "Geometry",
                    vec![Id(1), Text("Mesh\0\x01Geometry"), Text("Mesh")],
                    vec![
                        leaf("GeometryVersion", Int(124)),
                        leaf("Vertices", Positions(bytes(mesh.vertices.len(), 24)?)),
                        leaf("PolygonVertexIndex", Indices(bytes(mesh.faces.len(), 12)?)),
                    ],
                ),
                Node(
                    "Model",
                    vec![Id(2), Text("Mesh\0\x01Model"), Text("Mesh")],
                    vec![leaf("Version", Int(232))],
                ),
            ],
        ),
        Node("Connections", vec![], vec![link(1, 2), link(2, 0)]),
    ];
    let magic = b"Kaydara FBX Binary  \0\x1a\0";
    w.write_all(magic)?;
    w.write_all(&VERSION.to_le_bytes())?;
    let mut pos = magic.len() as u64 + 4;
    for node in nodes {
        pos = node.write(w, mesh, pos)?;
    }
    w.write_all(&END)?;
    w.write_all(b"\xfa\xbc\xab\x09\xd0\xc8\xd4\x66\xb1\x76\xfb\x83\x1c\xf7\x26\x7e")?;
    let pad = 16 - ((pos as usize + END.len()) % 16);
    w.write_all(&[0; 20][..pad + 4])?;
    w.write_all(&VERSION.to_le_bytes())?;
    w.write_all(&[0; 120])?;
    w.write_all(b"\xf8\x5a\x8c\x6a\xde\xf5\xd9\x7e\xec\xe9\x0c\xe3\x75\x8f\x29\x0b")
}

// Each IfcRoot requires a distinct 128-bit ID in IFC's base-64 alphabet.
fn guid() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::BuildHasher;
    const DIGITS: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz_$";
    let state = RandomState::new();
    let id = (u128::from(state.hash_one(0u8)) << 64) | u128::from(state.hash_one(1u8));
    (0..22)
        .rev()
        .map(|i| DIGITS[((id >> (6 * i)) & 63) as usize] as char)
        .collect()
}

pub(super) fn ifc(w: &mut dyn Write, mesh: &Mesh) -> io::Result<()> {
    write!(
        w,
        "ISO-10303-21;
HEADER;
FILE_DESCRIPTION(('ViewDefinition [ReferenceView_V1.2]','VTX triangles: {}'),'2;1');
FILE_NAME('mesh.ifc','1970-01-01T00:00:00',('VTX'),('VTX'),'VTX','VTX','');
FILE_SCHEMA(('IFC4'));
ENDSEC;
DATA;
#1=IFCSIUNIT(*,.LENGTHUNIT.,.MILLI.,.METRE.);
#2=IFCUNITASSIGNMENT((#1));
#3=IFCCARTESIANPOINT((0.,0.,0.));
#4=IFCAXIS2PLACEMENT3D(#3,$,$);
#5=IFCGEOMETRICREPRESENTATIONCONTEXT($,'Model',3,1.E-6,#4,$);
#6=IFCPROJECT('{}',$,'VTX',$,$,$,$,(#5),#2);
#7=IFCLOCALPLACEMENT($,#4);
#8=IFCSITE('{}',$,'Site',$,$,#7,$,$,.ELEMENT.,$,$,$,$,$);
#9=IFCRELAGGREGATES('{}',$,$,$,#6,(#8));
#10=IFCCARTESIANPOINTLIST3D((",
        mesh.faces.len(),
        guid(),
        guid(),
        guid()
    )?;
    for (i, &[x, y, z]) in mesh.vertices.iter().enumerate() {
        if i != 0 {
            w.write_all(b",\n")?;
        }
        // Invert the desktop IFC reader's Z-up -> Y-up conversion.
        // STEP requires a decimal point even for integral REAL values.
        w.write_all(b"(")?;
        for (j, value) in [x, -z, y].iter().enumerate() {
            if j != 0 {
                w.write_all(b",")?;
            }
            if value.fract() == 0.0 {
                write!(w, "{}.", value)?;
            } else {
                write!(w, "{}", value)?;
            }
        }
        w.write_all(b")")?;
    }
    w.write_all(b"));\n#11=IFCTRIANGULATEDFACESET(#10,$,$,(")?;
    for (i, &[a, b, c]) in mesh.faces.iter().enumerate() {
        if i != 0 {
            w.write_all(b",\n")?;
        }
        write!(
            w,
            "({},{},{})",
            u64::from(a) + 1,
            u64::from(b) + 1,
            u64::from(c) + 1
        )?;
    }
    write!(
        w,
        "),$);
#12=IFCSHAPEREPRESENTATION(#5,'Body','Tessellation',(#11));
#13=IFCPRODUCTDEFINITIONSHAPE($,$,(#12));
#14=IFCLOCALPLACEMENT(#7,#4);
#15=IFCBUILDINGELEMENTPROXY('{}',$,'Mesh',$,$,#14,#13,$,.NOTDEFINED.);
#16=IFCRELCONTAINEDINSPATIALSTRUCTURE('{}',$,$,$,(#15),#8);
ENDSEC;
END-ISO-10303-21;
",
        guid(),
        guid()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Mesh {
        Mesh {
            vertices: vec![[0.; 3], [1000.5, 0., 0.], [0., 2000., 0.], [0., 0., 3000.]],
            faces: vec![[0, 1, 2], [0, 2, 3]],
            lines: vec![],
        }
    }

    #[test]
    fn fbx_binary_round_trip() {
        let mut bytes = Vec::new();
        fbx(&mut bytes, &sample()).unwrap();
        let scene = ufbx::load_memory(&bytes, ufbx::LoadOpts::default()).unwrap();
        assert_eq!(scene.meshes.len(), 1);
        let mesh = &scene.meshes[0];
        assert_eq!(mesh.element.instances.len(), 1);
        assert_eq!(mesh.num_triangles, 2);
        assert_eq!(mesh.vertices.len(), 4);
        assert_eq!(mesh.vertices[1].x, 1000.5);
        assert!((scene.settings.unit_meters - 0.001).abs() < 1e-10);
        assert_eq!(mesh.vertex_indices.as_ref(), &[0, 1, 2, 0, 2, 3]);
    }

    #[test]
    fn ifc_round_trip() {
        use ifc_lite_processing::{process, run_on_geometry_pool, Features, ProcessingRequest};
        let mut bytes = Vec::new();
        ifc(&mut bytes, &sample()).unwrap();
        let request = ProcessingRequest::full_pass()
            .features(
                Features::default()
                    .properties(false)
                    .presentation_layers(false),
            )
            .instancing(true);
        let model = run_on_geometry_pool(|| process(&bytes, &request, &mut ())).unwrap();
        assert_eq!(model.meshes.len(), 1);
        let mesh = &model.meshes[0];
        assert_eq!(mesh.indices.len(), 6);
        let mut lo = [f32::INFINITY; 3];
        let mut hi = [f32::NEG_INFINITY; 3];
        for p in mesh.positions.chunks_exact(3) {
            let xyz = [p[0], p[2], -p[1]];
            for i in 0..3 {
                lo[i] = lo[i].min(xyz[i]);
                hi[i] = hi[i].max(xyz[i]);
            }
        }
        let size: [f32; 3] = std::array::from_fn(|i| hi[i] - lo[i]);
        // ifc-lite normalizes to meters and stores positions as f32.
        for (actual, expected) in size.iter().zip([1.0005, 2., 3.]) {
            assert!((actual - expected).abs() < 1e-6, "size: {:?}", size);
        }
    }
}
