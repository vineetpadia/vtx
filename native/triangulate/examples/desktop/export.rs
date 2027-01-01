//! On-demand export of the loaded geometry, independent of camera and display style.
mod cad;
mod drawing;
mod exchange;
mod mesh;
use super::{
    geometry::Snapshot,
    model::{Scene, Uploader},
};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{BufWriter, Write},
    path::Path,
    sync::atomic::AtomicBool,
};

const FORMATS: &[(&str, &str)] = &[
    ("stl", "STL · binary"),
    ("3mf", "3MF"),
    ("obj", "OBJ"),
    ("ply", "PLY"),
    ("glb", "GLB"),
    ("gltf", "glTF · embedded"),
    ("fbx", "FBX"),
    ("step", "STEP · faceted"),
    ("iges", "IGES · faceted"),
    ("dxf", "DXF · 3D faces / lines"),
    ("ifc", "IFC4"),
    ("ifczip", "IFCZIP"),
];

#[derive(Default)]
struct Mesh {
    vertices: Vec<[f64; 3]>,
    faces: Vec<[u32; 3]>,
    lines: Vec<[u32; 2]>,
}

fn format(path: &Path) -> Result<&'static str, String> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let ext = match ext.as_str() {
        "stp" | "p21" => "step",
        "igs" => "iges",
        other => other,
    };
    FORMATS.iter().find(|f|f.0==ext).map(|f|f.0).ok_or_else(||"Choose a supported output: STL, 3MF, OBJ, PLY, GLB, glTF, FBX, STEP, IGES, DXF, IFC or IFCZIP".into())
}

pub type Request = (&'static str, Option<&'static str>);

pub fn menu(ui: &mut egui::Ui, scene: &Scene, request: &mut Option<Request>) {
    ui.set_width(280.);
    ui.strong("Export geometry");
    if scene.points != 0 || scene.triangles + scene.lines == 0 {
        ui.label("Export needs a mesh or line drawing without point clouds.");
        return;
    }
    ui.label(
        "Whole model, including hidden parts. No materials, feature history, cuts or annotations.",
    );
    if scene.lines != 0 {
        ui.label("Linework requires DXF. Curves become segments.");
    }
    let unit = if scene.meters_per_unit.is_none() {
        let id = ui.id().with("export-input-unit");
        let mut unit = ui.data(|d| d.get_temp::<&'static str>(id)).unwrap_or("mm");
        ui.horizontal(|ui| {
            ui.label("Input units:");
            for u in ["mm", "cm", "m", "in"] {
                ui.selectable_value(&mut unit, u, u);
            }
        });
        ui.data_mut(|d| d.insert_temp(id, unit));
        Some(unit)
    } else {
        None
    };
    if scene.issues > 0 {
        ui.label(format!(
            "{} import warnings. Only loaded geometry will be exported.",
            scene.issues
        ));
    }
    ui.separator();
    egui::ScrollArea::vertical()
        .max_height(290.)
        .show(ui, |ui| {
            for &(ext, name) in FORMATS {
                if scene.lines != 0 && ext != "dxf" {
                    continue;
                }
                if ui.button(name).clicked() {
                    *request = Some((ext, unit));
                    ui.close();
                }
            }
        });
}

pub fn choose(name: &str, ext: &str) -> Option<std::path::PathBuf> {
    let stem = Path::new(name).file_stem()?.to_string_lossy();
    let mut path = rfd::FileDialog::new()
        .set_title("Export model to a new file")
        .add_filter(ext.to_ascii_uppercase(), &[ext])
        .set_file_name(format!("{stem}-export.{ext}"))
        .save_file()?;
    if path.extension().is_none() {
        path.set_extension(ext);
    }
    Some(path)
}

pub struct Job {
    mesh: Mesh,
    snapshot: Option<Snapshot>,
    scale: f64,
    target: &'static str,
    expected: usize,
}
impl Job {
    pub fn capture(
        scene: &Scene,
        gpu: &Uploader,
        path: &Path,
        chosen: Option<&str>,
        unit: Option<&str>,
    ) -> Result<Self, String> {
        let target = format(path)?;
        if chosen.is_some_and(|ext| ext != target) {
            return Err("File extension does not match the chosen format".into());
        }
        if path.exists() {
            return Err("File already exists. Choose a new name.".into());
        }
        if scene.raster_size.is_some() || scene.points != 0 || scene.triangles + scene.lines == 0 {
            return Err("Export requires mesh or line geometry without point clouds".into());
        }
        if scene.lines != 0 && target != "dxf" {
            return Err("Use DXF to preserve line geometry".into());
        }
        let scale = match unit {
            None => scene.meters_per_unit.unwrap_or(0.001) * 1000.,
            Some("mm") => 1.,
            Some("cm") => 10.,
            Some("m") => 1000.,
            Some("in") => 25.4,
            _ => return Err("Use --input-unit mm, cm, m or in".into()),
        };
        if !scale.is_finite() || scale <= 0. {
            return Err("Invalid model units".into());
        }
        let mesh = if scene.lines != 0 {
            drawing::wires(scene, &gpu.device, &gpu.queue, scale)?
        } else {
            Mesh::default()
        };
        if mesh.lines.len() != scene.lines {
            return Err("Incomplete line buffers".into());
        }
        let snapshot = if scene.triangles != 0 {
            Some(Snapshot::for_export(scene, gpu)?)
        } else {
            None
        };
        Ok(Self {
            mesh,
            snapshot,
            scale,
            target,
            expected: scene.triangles,
        })
    }
    pub fn save(mut self, gpu: &Uploader, path: &Path) -> Result<serde_json::Value, String> {
        if let Some(snapshot) = self.snapshot.take() {
            let bodies = snapshot.read(&gpu.device, &gpu.queue, &AtomicBool::new(false))?;
            let mut ids = HashMap::new();
            for body in bodies {
                ids.clear();
                for triangle in body.triangles {
                    let mut face = [0; 3];
                    for (i, point) in triangle.iter().enumerate() {
                        let p = point.map(|x| x * self.scale);
                        if p.iter().any(|x| !(*x as f32).is_finite()) {
                            return Err("Coordinate out of range".into());
                        }
                        let key = p.map(|x| if x == 0. { 0 } else { x.to_bits() });
                        let next = self.mesh.vertices.len() as u32;
                        face[i] = *ids.entry(key).or_insert_with(|| {
                            self.mesh.vertices.push(p);
                            next
                        });
                    }
                    self.mesh.faces.push(face);
                }
            }
        }
        let m = &self.mesh;
        if m.faces.len() != self.expected {
            return Err("Incomplete mesh buffers".into());
        }
        let target = self.target;
        write_new(path, |w| match target {
            "stl" => mesh::stl(w, m),
            "obj" => mesh::obj(w, m),
            "ply" => mesh::ply(w, m),
            "glb" | "gltf" => mesh::gltf(w, m, target == "glb"),
            "3mf" | "ifczip" => mesh::archive(w, m, target == "ifczip"),
            "step" => cad::step(w, m),
            "iges" => cad::iges(w, m),
            "dxf" => drawing::dxf(w, m),
            "fbx" => exchange::fbx(w, m),
            "ifc" => exchange::ifc(w, m),
            _ => unreachable!(),
        })
        .map_err(|e| e.to_string())?;
        Ok(
            serde_json::json!({"output":path.to_string_lossy(),"format":target,"triangles":m.faces.len(),"lines":m.lines.len(),"mm_per_input_unit":self.scale,"geometry_only":true}),
        )
    }
}

// Reserve a fresh name exclusively. Never truncate an existing file, even via a link.
fn write_new(
    path: &Path,
    write: impl FnOnce(&mut BufWriter<File>) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let mut w = BufWriter::with_capacity(256 * 1024, File::create_new(path)?);
    let result = write(&mut w)
        .and_then(|_| w.flush())
        .and_then(|_| w.get_ref().sync_all());
    drop(w);
    if result.is_err() {
        let _ = fs::remove_file(path);
    }
    result
}

#[test]
fn failed_writes_clean_up_and_never_overwrite() {
    let p = std::env::temp_dir().join(format!("vtx-export-{}.obj", std::process::id()));
    assert!(write_new(&p, |w| {
        w.write_all(b"partial")?;
        Err(std::io::Error::other("failed"))
    })
    .is_err());
    assert!(!p.exists());
    write_new(&p, |w| w.write_all(b"original")).unwrap();
    assert!(write_new(&p, |_| Ok(())).is_err());
    assert_eq!(fs::read(&p).unwrap(), b"original");
    fs::remove_file(p).unwrap();
}
