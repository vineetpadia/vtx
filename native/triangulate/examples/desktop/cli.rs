//! Headless inspection for scripts and agents. Every command prints one JSON
//! object per line; `session` keeps the model loaded between commands.
mod board;
use super::{
    pcb,
    analysis::Study,
    axes,
    camera::{aspect, view_rotation, Camera, DisplayStyle},
    clearance,
    geometry::{Body, Snapshot},
    model::{self, Scene, UploadTarget},
    parts, picking, properties, quad, render,
    render::Renderer,
    ui_gpu::Painter,
    vec3::{add, cross, dot, length, mul, sub, unit, P},
    Result,
};
use egui::{pos2, vec2, Align2, Color32, FontId, Stroke};
use nalgebra_glm as glm;
use serde_json::{json, Map, Value};
use std::{
    cell::{OnceCell, RefCell},
    collections::{BTreeMap, HashMap},
    ffi::OsString,
    io::{BufRead, Write},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::Instant,
};
use triangulate::analytic::Edge;

pub const HELP: &str = "\
VTX command line. Inspect 3D models and KiCad PCBs without a window.

USAGE
  vtx MODEL                        open the viewer
  vtx <command> MODEL [options]    run one command, print one JSON line
  vtx session MODEL                load once, then read commands from stdin

COMMANDS
  info      size, units, part counts, largest and repeated parts, import warnings
  parts     list parts, repeats grouped    --match TEXT  --all  --limit N
  holes     full cylinders in STEP files   --part P  --min D  --max D  --all  --limit N
  props     area, volume, centroid, mass   --part P  --density G_CM3 (default 7.85)
  distance  gap between two parts          --a P  --b P
  export    geometry to a NEW file         -o FILE [--input-unit mm|cm|m|in]
            STL, OBJ, PLY, 3MF, GLB, glTF, FBX, DXF, IFC, IFCZIP, faceted STEP/IGES
  render    write a PNG                    -o FILE  [view options]
  pick      what is at a pixel             --at X,Y (repeatable)  [view options]

VIEW OPTIONS (use the same ones for render and pick)
  --view V         quad (render default), iso, front, back, left, right, top, bottom
  --size WxH       default 1400x1000
  --select P       highlight and label parts, even behind others
  --isolate P      show only these parts
  --hide P         hide parts
  --zoom P         frame these parts
  --section A=V    cut across x, y or z, at a coordinate or percentage: x=12.5, z=50%
  --flip           keep the other side of the section
  --explode N      0 to 1; assemblies separate first, then their parts
  --style S        original, mono, components, xray
  --up AXIS        which model axis points up: y, z, -x ...
  --ortho          no perspective (always on for named flat views)

P is a part number, a part or assembly name, or part of a name; separate
several with commas. Names are paths: Gantry/B Drive/M5 1mm Shim.
Lengths are in the unit each result reports. info reports which model axes are
top and front: as last set in the viewer for this file, else +Y and +Z.

SESSION
  vtx session model.step <<'EOF'
  info
  parts --match bearing
  render -o bearing.png --select 12 --section x=50%
  pick --view front --at 700,500
  open other.step
  EOF

Failures print {\"ok\":false,\"error\":...}; a single command then exits with status 1.
";

fn help() -> String {
    format!("{HELP}\n{}{}", pcb::query::HELP, board::HELP)
}

const COMMANDS: [&str; 18] = ["export", "info", "parts", "holes", "props", "distance", "render", "pick",
    "components", "nets", "layers", "component", "net", "bench-pcb", "near", "locate", "islands", "compare"];
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;

pub fn handles(first: &str) -> bool {
    COMMANDS.contains(&first) || matches!(first, "session" | "help" | "--help" | "-h")
}

fn emit(value: &Value) {
    // A closed pipe is not an error worth a panic.
    let _ = writeln!(std::io::stdout(), "{value}").and_then(|()| std::io::stdout().flush());
}

fn failure(command: &str, error: &str) -> Value {
    json!({"ok": false, "command": command, "error": error})
}

/// Run and return the process exit status.
pub fn run(first: &str, args: impl Iterator<Item = OsString>) -> i32 {
    if matches!(first, "help" | "--help" | "-h") {
        let _ = write!(std::io::stdout(), "{}", help());
        return 0;
    }
    let args: Vec<_> = args.collect();
    let status = match start(first, &args) {
        Ok(ok) => i32::from(!ok),
        Err(error) => {
            emit(&failure(first, &error.to_string()));
            1
        }
    };
    super::step_cache::finish_writes();
    super::cad_import::shutdown();
    status
}

fn start(first: &str, args: &[OsString]) -> Result<bool> {
    if args.first().is_some_and(|a| a == "--help" || a == "-h") {
        let _ = write!(std::io::stdout(), "{}", help());
        return Ok(true);
    }
    let path = args.first().filter(|a| !a.to_string_lossy().starts_with('-'))
        .ok_or("Name a model first, for example: vtx info part.step")?;
    let rest = args[1..].iter()
        .map(|a| a.to_str().map(str::to_owned).ok_or("Options must be valid UTF-8"))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if first != "session" {
        if pcb::matches(Path::new(path)) {
            emit(&board::Pcb::open(Path::new(path))?.run(first, &rest)?);
            return Ok(true);
        }
        // Reject bad options before spending time on a large model.
        let options = Options::parse(first, &rest)?;
        let session = Session::open(Path::new(path))?;
        emit(&session.run(first, &options)?);
        return Ok(true);
    }
    if let Some(extra) = rest.first() {
        return Err(format!("session takes no options, found {extra}. Send commands on stdin.").into());
    }
    let mut session = Inspection::open(Path::new(path), None)?;
    emit(&session.summary("session"));
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let mut words = match split(&line) {
            Ok(words) if words.is_empty() || words[0].starts_with('#') => continue,
            Ok(words) => words,
            Err(error) => {
                emit(&failure("", &error));
                continue;
            }
        };
        let command = words.remove(0);
        let result = match command.as_str() {
            "quit" | "exit" => break,
            "help" => Ok(json!({"ok": true, "command": "help", "help": help()})),
            "open" => match words.as_slice() {
                // Keep the current model if the new one cannot be read.
                [path] => Inspection::open(Path::new(path), Some(&session)).map(|next| {
                    session = next;
                    session.summary("open")
                }),
                _ => Err("Usage: open MODEL".into()),
            },
            _ => match &mut session {
                Inspection::Cad(cad) => Options::parse(&command, &words).and_then(|options| cad.run(&command, &options)),
                Inspection::Pcb(pcb) => pcb.run(&command, &words),
            },
        };
        emit(&result.unwrap_or_else(|error| failure(&command, &error.to_string())));
    }
    Ok(true)
}

enum Inspection {
    Cad(Box<Session>),
    Pcb(Box<board::Pcb>),
}
impl Inspection {
    fn open(path: &Path, previous: Option<&Self>) -> Result<Self> {
        if pcb::matches(path) {
            Ok(Self::Pcb(Box::new(board::Pcb::open(path)?)))
        } else {
            let model = match previous {
                Some(Self::Cad(cad)) => cad.reopen(path)?,
                _ => Session::open(path)?,
            };
            Ok(Self::Cad(Box::new(model)))
        }
    }
    fn summary(&self, command: &str) -> Value {
        match self {
            Self::Pcb(pcb) => pcb.summary(command),
            Self::Cad(cad) => cad.summary(command),
        }
    }
}

/// Shell-like words: whitespace separates, quotes group. A backslash stays
/// literal, so Windows paths need no escaping.
fn split(line: &str) -> std::result::Result<Vec<String>, String> {
    let (mut words, mut word, mut quote) = (Vec::new(), None::<String>, None);
    for c in line.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (None, '"' | '\'') => {
                quote = Some(c);
                word.get_or_insert_with(String::new);
            }
            (None, c) if c.is_whitespace() => words.extend(word.take()),
            (_, c) => word.get_or_insert_with(String::new).push(c),
        }
    }
    if quote.is_some() {
        return Err("Unclosed quote".into());
    }
    words.extend(word);
    Ok(words)
}

const VIEWING: [&str; 12] = [
    "--view", "--size", "--select", "--isolate", "--hide", "--zoom", "--section", "--flip", "--explode", "--style", "--ortho", "--up",
];

#[derive(Default, Debug)]
struct Options(BTreeMap<String, Vec<String>>);

impl Options {
    fn parse(command: &str, args: &[String]) -> Result<Self> {
        let own: &[&str] = match command {
            "info" => &[],
            "parts" => &["--match", "--all", "--limit"],
            "holes" => &["--part", "--min", "--max", "--all", "--limit"],
            "props" => &["--part", "--density"],
            "distance" => &["--a", "--b"],
            "export" => &["--output", "--input-unit"],
            "render" => &["--output"],
            "pick" => &["--at"],
            _ => return Err(format!("Unknown command {command}. Try: {}", COMMANDS.join(", ")).into()),
        };
        Self::parse_with(command, args, own, matches!(command, "render" | "pick"))
    }

    fn parse_with(command: &str, args: &[String], own: &[&str], views: bool) -> Result<Self> {
        let mut options = Self::default();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let (name, inline) = match arg.split_once('=') {
                Some((name, value)) if name.starts_with("--") => (name, Some(value.to_owned())),
                _ => (arg.as_str(), None),
            };
            let name = if name == "-o" { "--output" } else { name };
            if !own.contains(&name) && !(views && VIEWING.contains(&name)) {
                let known: Vec<_> = own.iter().chain(if views { &VIEWING[..] } else { &[] }).copied().collect();
                return Err(format!("{command} does not take {arg}. Options: {}", known.join(" ")).into());
            }
            let values = options.0.entry(name.to_owned()).or_default();
            if !values.is_empty() && name != "--at" {
                return Err(format!("{name} is given twice").into());
            }
            values.push(if matches!(name, "--all" | "--flip" | "--ortho") {
                String::new()
            } else {
                inline.or_else(|| args.next().cloned()).ok_or_else(|| format!("{name} needs a value"))?
            });
        }
        Ok(options)
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.0.get(name).map(|v| v[0].as_str())
    }

    fn has(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }

    fn number(&self, name: &str) -> Result<Option<f64>> {
        self.get(name).map(|text| {
            text.parse::<f64>().ok().filter(|v| v.is_finite())
                .ok_or_else(|| format!("{name} needs a number, found {text}").into())
        }).transpose()
    }

    fn limit(&self, default: usize) -> Result<usize> {
        self.get("--limit").map_or(Ok(default), |text| {
            text.parse().map_err(|_| format!("--limit needs a whole number, found {text}").into())
        })
    }

    fn size(&self) -> Result<[u32; 2]> {
        let Some(text) = self.get("--size") else { return Ok([1400, 1000]) };
        text.split_once(['x', 'X'])
            .and_then(|(w, h)| Some([w.parse().ok()?, h.parse().ok()?]))
            .filter(|size| size.iter().all(|v| (64..=8192).contains(v)))
            .ok_or_else(|| "--size needs WIDTHxHEIGHT between 64 and 8192, for example 1400x1000".into())
    }
}

struct PartInfo {
    /// None when the file holds a single body.
    component: Option<usize>,
    name: String,
    bounds: [[f32; 3]; 2],
}

/// A complete cylinder: opposing faces of one bore or shaft are merged.
#[derive(Clone)]
struct Cylinder {
    part: usize,
    kind: &'static str,
    radius: f64,
    axis: P,
    center: P,
    depth: f64,
}

struct Session {
    path: PathBuf,
    renderer: std::rc::Rc<Renderer>,
    scene: Scene,
    parts: Vec<PartInfo>,
    cylinders: OnceCell<Vec<Cylinder>>,
    painter: RefCell<Option<(egui::Context, Painter)>>,
    load_ms: f64,
    base: glm::Quat,
}

fn round(v: f64) -> f64 {
    let scale = if v.abs() < 1. { 1e6 } else { 1e4 };
    let v = (v * scale).round() / scale;
    if v == 0. { 0. } else { v }
}

impl Session {
    fn open(path: &Path) -> Result<Self> {
        if !path.is_file() {
            return Err(format!("No such file: {}", path.display()).into());
        }
        let renderer = render::initialize(|instance| Renderer::new(&render::adapter(instance, None)?, FORMAT))?;
        Self::load(path, std::rc::Rc::new(renderer))
    }

    fn reopen(&self, path: &Path) -> Result<Self> {
        Self::load(path, self.renderer.clone())
    }

    fn load(path: &Path, renderer: std::rc::Rc<Renderer>) -> Result<Self> {
        let start = Instant::now();
        let scene = model::load(path, &UploadTarget::ready(renderer.uploader.clone()))?;
        let mut parts: BTreeMap<usize, [[f32; 3]; 2]> = BTreeMap::new();
        for batch in scene.parts.iter().filter_map(|p| p.instances.as_ref()) {
            for (&id, [lo, hi]) in batch.components.iter().zip(&batch.bounds) {
                let bounds = parts.entry(id).or_insert([*lo, *hi]);
                for i in 0..3 {
                    bounds[0][i] = bounds[0][i].min(lo[i]);
                    bounds[1][i] = bounds[1][i].max(hi[i]);
                }
            }
        }
        let mut parts: Vec<_> = parts.into_iter()
            .filter(|(id, _)| scene.explosion.as_ref().is_some_and(|e| e.contains(*id)))
            .map(|(id, bounds)| PartInfo {
                component: Some(id),
                name: scene.parts_review.labels.get(&id).cloned().unwrap_or_else(|| format!("Part {}", id + 1)),
                bounds,
            })
            .collect();
        if parts.is_empty() {
            let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            parts.push(PartInfo { component: None, name, bounds: scene.bounds });
        }
        Ok(Self {
            path: path.to_owned(),
            base: axes::load(path, axes::default_for(path, super::settings::Store::load().prefs().z_up)),
            renderer,
            scene,
            parts,
            cylinders: OnceCell::new(),
            painter: RefCell::new(None),
            load_ms: start.elapsed().as_secs_f64() * 1000.,
        })
    }

    /// Model units to reported units.
    fn scale(&self) -> (f64, &'static str) {
        self.scene.meters_per_unit.map_or((1., "model units"), |m| (m * 1000., "mm"))
    }

    fn point(&self, p: P) -> Value {
        let (scale, _) = self.scale();
        json!(p.map(|v| round(v * scale)))
    }

    fn extent(&self, [lo, hi]: [[f32; 3]; 2]) -> P {
        [0, 1, 2].map(|i| f64::from(hi[i]) - f64::from(lo[i]))
    }

    /// The number shown in the viewer, counted from one.
    fn number(&self, index: usize) -> usize {
        self.parts[index].component.map_or(1, |id| id + 1)
    }

    fn describe(&self, index: usize) -> Value {
        let part = &self.parts[index];
        json!({"part": self.number(index), "name": part.name, "size": self.point(self.extent(part.bounds))})
    }

    /// Indices into `parts`: a number, else exact names, else names containing the text.
    fn find(&self, text: &str) -> Result<Vec<usize>> {
        let mut found = Vec::new();
        for item in text.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let lower = item.to_lowercase();
            let mut matches: Vec<usize> = match item.parse::<usize>() {
                Ok(n) => (0..self.parts.len()).filter(|&i| self.number(i) == n).collect(),
                Err(_) => Vec::new(),
            };
            // Whole names win: "Shim" is not also "Shim Holder". An assembly
            // name selects everything inside it.
            let tests: [&dyn Fn(&str) -> bool; 3] = [
                &|name| name == lower,
                &|name| name.split('/').any(|level| level == lower || parts::base_name(level) == lower),
                &|name| name.contains(&lower),
            ];
            for test in tests {
                if matches.is_empty() {
                    matches = (0..self.parts.len()).filter(|&i| test(&self.parts[i].name.to_lowercase())).collect();
                }
            }
            if matches.is_empty() {
                return Err(format!("No part matches {item}. List names with: parts --match TEXT").into());
            }
            found.extend(matches);
        }
        if found.is_empty() {
            return Err("Name at least one part".into());
        }
        found.sort_unstable();
        found.dedup();
        Ok(found)
    }

    fn one(&self, text: &str) -> Result<usize> {
        match self.find(text)?.as_slice() {
            [index] => Ok(*index),
            many => {
                let numbers: Vec<_> = many.iter().take(12).map(|&i| self.number(i).to_string()).collect();
                Err(format!("{text} matches {} parts. Use one part number: {}{}", many.len(), numbers.join(", "),
                    if many.len() > 12 { ", ..." } else { "" }).into())
            }
        }
    }

    fn components(&self, text: &str) -> Result<Vec<usize>> {
        Ok(self.find(text)?.into_iter().filter_map(|i| self.parts[i].component).collect())
    }

    fn run(&self, command: &str, options: &Options) -> Result<Value> {
        let start = Instant::now();
        let mut result = match command {
            "info" => self.info(),
            "parts" => self.list(options)?,
            "holes" => self.holes(options)?,
            "props" => self.props(options)?,
            "distance" => self.distance(options)?,
            "export" => {
                let output = Path::new(options.get("--output").ok_or("Use -o FILE to choose a new output file")?);
                let gpu = &self.renderer.uploader;
                let unit = options.get("--input-unit");
                let job = super::export::Job::capture(&self.scene, gpu, output, None, unit)?;
                let mut report = job.save(gpu, output)?;
                report["assumed_mm"] = (unit.is_none() && self.scene.meters_per_unit.is_none()).into();
                report["import_warnings"] = self.scene.issues.into();
                report
            }
            "render" => self.render(options)?,
            _ => self.pick(options)?,
        };
        let (_, unit) = self.scale();
        let fields = result.as_object_mut().ok_or("Missing result")?;
        fields.insert("ok".into(), true.into());
        fields.insert("command".into(), command.into());
        fields.entry("unit").or_insert(unit.into());
        fields.insert("ms".into(), round(start.elapsed().as_secs_f64() * 1000.).into());
        Ok(result)
    }

    fn summary(&self, command: &str) -> Value {
        let mut value = self.info();
        value["ok"] = true.into();
        value["command"] = command.into();
        value["unit"] = self.scale().1.into();
        value
    }

    /// Parts with one name and size, largest group first.
    fn groups(&self, indices: impl Iterator<Item = usize>) -> Vec<Vec<usize>> {
        let mut groups: HashMap<(String, [i64; 3]), Vec<usize>> = HashMap::new();
        for i in indices {
            let part = &self.parts[i];
            // Rotated copies have the same sorted extents, up to float noise.
            let mut size = self.extent(part.bounds).map(|v| (v / f64::from(self.scene.diameter) * 1e4).round() as i64);
            size.sort_unstable();
            groups.entry((parts::base_name(parts::leaf(&part.name)), size)).or_default().push(i);
        }
        let mut groups: Vec<_> = groups.into_values().collect();
        groups.sort_by(|a, b| b.len().cmp(&a.len()).then(a[0].cmp(&b[0])));
        groups
    }

    fn group(&self, group: &[usize], limit: usize) -> Value {
        let mut value = self.describe(group[0]);
        if group.len() > 1 {
            value["name"] = parts::base_name(parts::leaf(&self.parts[group[0]].name)).into();
            value["count"] = group.len().into();
            value["parts"] = json!(group.iter().take(limit).map(|&i| self.number(i)).collect::<Vec<_>>());
        }
        value
    }

    fn info(&self) -> Value {
        let scene = &self.scene;
        let volume = |i: usize| self.extent(self.parts[i].bounds).iter().product::<f64>();
        let mut largest: Vec<_> = (0..self.parts.len()).collect();
        largest.sort_by(|&a, &b| volume(b).total_cmp(&volume(a)));
        let groups = self.groups(0..self.parts.len());
        let mut value = json!({
            "file": self.path.display().to_string(),
            "size": self.point(self.extent(scene.bounds)),
            "bounds": scene.bounds.map(|p| self.point(p.map(f64::from))),
            "parts": self.parts.len(),
            "distinct_parts": groups.len(),
            "triangles": scene.triangles,
            "import_warnings": scene.issues,
            "load_ms": round(self.load_ms),
            "top": axes::describe(&self.base)[0],
            "front": axes::describe(&self.base)[1],
        });
        if self.parts.len() > 1 {
            value["largest"] = largest.iter().take(8).map(|&i| self.describe(i)).collect();
            value["most_repeated"] = groups.iter().take(8).filter(|g| g.len() > 1).map(|g| self.group(g, 3)).collect();
        }
        if !scene.diagnostics.is_empty() {
            value["notes"] = json!(scene.diagnostics.iter().take(8).collect::<Vec<_>>());
        }
        value
    }

    fn list(&self, options: &Options) -> Result<Value> {
        let limit = options.limit(60)?;
        let indices = match options.get("--match") {
            Some(text) => self.find(text)?,
            None => (0..self.parts.len()).collect(),
        };
        let total = indices.len();
        let rows: Vec<Value> = if options.has("--all") {
            indices.iter().map(|&i| {
                let mut row = self.describe(i);
                let [lo, hi] = self.parts[i].bounds.map(|p| p.map(f64::from));
                row["center"] = self.point(mul(add(lo, hi), 0.5));
                row
            }).collect()
        } else {
            self.groups(indices.into_iter()).iter().map(|g| self.group(g, 20)).collect()
        };
        Ok(json!({"matched": total, "rows": rows.len(), "truncated": rows.len() > limit,
            "list": rows.into_iter().take(limit).collect::<Vec<_>>()}))
    }

    fn bodies(&self, index: usize) -> Result<Vec<Body>> {
        let uploader = &self.renderer.uploader;
        Ok(Snapshot::capture(&self.scene, self.parts[index].component)?
            .read(&uploader.device, &uploader.queue, &AtomicBool::new(false))?)
    }

    fn props(&self, options: &Options) -> Result<Value> {
        let index = match options.get("--part") {
            Some(text) => self.one(text)?,
            None if self.parts.len() == 1 => 0,
            None => return Err("Choose a part with --part".into()),
        };
        let density = options.number("--density")?.unwrap_or(properties::MATERIALS[0].1);
        let report = properties::measure(self.bodies(index)?, &AtomicBool::new(false), &mut Default::default())?;
        let (scale, _) = self.scale();
        let mut value = self.describe(index);
        value["area"] = round(report.area * scale * scale).into();
        match report.solid {
            Ok(solid) => {
                value["volume"] = round(solid.volume * scale.powi(3)).into();
                value["centroid"] = self.point(solid.centroid);
                if let Some(meters) = self.scene.meters_per_unit {
                    value["density_g_cm3"] = density.into();
                    value["mass_g"] = round(properties::grams(solid.volume, meters, density)).into();
                }
            }
            Err(reason) => value["no_volume"] = reason.into(),
        }
        value["source"] = "triangle mesh".into();
        Ok(value)
    }

    fn distance(&self, options: &Options) -> Result<Value> {
        let [a, b] = [options.get("--a"), options.get("--b")]
            .map(|text| self.one(text.ok_or("distance needs --a PART and --b PART")?));
        let (a, b) = (a?, b?);
        let (Some(first), Some(second), true) = (self.parts[a].component, self.parts[b].component, a != b) else {
            return Err("distance needs two different parts".into());
        };
        let stop = AtomicBool::new(false);
        let mut bodies = self.bodies(a)?;
        bodies.extend(self.bodies(b)?);
        let study = Study::build(bodies, &stop)?;
        let pair = clearance::inspect_selected(&study, first, Some(second), 0., &stop)?.nearest;
        let (scale, _) = self.scale();
        Ok(json!({"a": self.describe(a), "b": self.describe(b), "distance": round(pair.distance * scale),
            "status": match pair.status {
                clearance::Status::Contact => "touching",
                clearance::Status::Crossing => "surfaces cross",
                clearance::Status::PossibleEnclosure => "one may be inside the other",
                _ => "apart",
            },
            "point_a": self.point(pair.p), "point_b": self.point(pair.q), "source": "triangle mesh"}))
    }

    fn find_cylinders(&self) -> Vec<Cylinder> {
        let mut result = Vec::new();
        for part in &self.scene.parts {
            let Some(placement) = &part.step else { continue };
            let component = part.instances.as_ref().and_then(|i| i.components.first()).copied();
            let Some(index) = self.parts.iter().position(|p| p.component == component) else { continue };
            let geometry = &placement.geometry;
            // Each group: axis direction, point on the axis, radius, and per rim
            // the total sweep of its arcs at one position along the axis.
            let mut groups: Vec<(P, P, f64, bool, Vec<(f64, f64)>)> = Vec::new();
            let near = f64::from(self.scene.diameter) * 1e-6;
            for cylinder in &geometry.cylinders {
                let Some(axis) = unit(placement.vector(cylinder.face.axis)) else { continue };
                let origin = placement.point(cylinder.face.origin);
                let same = |g: &(P, P, f64, bool, Vec<(f64, f64)>)| {
                    let offset = sub(origin, g.1);
                    g.3 == cylinder.outward && (g.2 - cylinder.radius).abs() <= near.max(g.2 * 1e-6) && length(cross(g.0, axis)) < 1e-6
                        && length(sub(offset, mul(g.0, dot(offset, g.0)))) <= near.max(g.2 * 1e-4)
                };
                let at = groups.iter().position(same).unwrap_or_else(|| {
                    groups.push((axis, origin, cylinder.radius, cylinder.outward, Vec::new()));
                    groups.len() - 1
                });
                let (axis, origin, radius, _, rims) = &mut groups[at];
                for edge in geometry.boundaries.get(cylinder.face.edges.clone()).unwrap_or(&[]) {
                    let Edge::Arc(arc) = edge else { continue };
                    let Some(arc) = geometry.arcs.get(*arc as usize) else { continue };
                    // Seams and cross holes also bound a cylinder; only its own rims count.
                    if (arc.radius - *radius).abs() > near.max(*radius * 1e-4)
                        || length(cross(placement.vector(arc.axis), *axis)) > 1e-4 { continue; }
                    let along = dot(sub(placement.point(arc.center), *origin), *axis);
                    match rims.iter_mut().find(|rim| (rim.0 - along).abs() <= near.max(*radius * 1e-4)) {
                        Some(rim) => rim.1 += arc.sweep.abs(),
                        None => rims.push((along, arc.sweep.abs())),
                    }
                }
            }
            let full = |rims: &[(f64, f64)]| rims.iter().any(|r| r.1 > std::f64::consts::TAU * 0.98);
            groups.retain(|g| full(&g.4));
            for (axis, origin, radius, outward, rims) in groups {
                let (lo, hi) = rims.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), r| (lo.min(r.0), hi.max(r.0)));
                result.push(Cylinder {
                    part: index,
                    kind: if outward { "shaft" } else { "hole" },
                    radius,
                    axis,
                    center: add(origin, mul(axis, (lo + hi) * 0.5)),
                    depth: hi - lo,
                });
            }
        }
        result
    }

    fn holes(&self, options: &Options) -> Result<Value> {
        if self.scene.parts.iter().all(|p| p.step.is_none()) {
            return Err("holes needs a STEP file; other formats have no exact cylinders".into());
        }
        let (scale, _) = self.scale();
        let limit = options.limit(40)?;
        let only = options.get("--part").map(|text| self.find(text)).transpose()?;
        let min = options.number("--min")?.unwrap_or(0.);
        let max = options.number("--max")?.unwrap_or(f64::INFINITY);
        let row = |c: &Cylinder| json!({"part": self.number(c.part), "name": self.parts[c.part].name,
            "center": self.point(c.center), "axis": c.axis.map(round)});
        let mut groups: BTreeMap<(&str, i64, i64), Vec<&Cylinder>> = BTreeMap::new();
        for c in self.cylinders.get_or_init(|| self.find_cylinders()) {
            let diameter = c.radius * 2. * scale;
            if diameter < min - 1e-6 || diameter > max + 1e-6 || only.as_ref().is_some_and(|o| !o.contains(&c.part)) {
                continue;
            }
            let key = |v: f64| (v * 1e4).round() as i64;
            groups.entry((c.kind, key(diameter), key(c.depth * scale))).or_default().push(c);
        }
        let mut groups: Vec<_> = groups.into_values().collect();
        groups.sort_by_key(|g| std::cmp::Reverse(g.len()));
        let shown = if options.has("--all") { usize::MAX } else { 3 };
        let list: Vec<_> = groups.iter().take(limit).map(|g| json!({
            "kind": g[0].kind, "diameter": round(g[0].radius * 2. * scale), "depth": round(g[0].depth * scale),
            "count": g.len(), "at": g.iter().take(shown).map(|c| row(c)).collect::<Vec<_>>(),
        })).collect();
        Ok(json!({"cylinders": groups.iter().map(Vec::len).sum::<usize>(), "rows": groups.len(),
            "truncated": groups.len() > limit, "list": list, "source": "STEP geometry",
            "note": "Complete cylinders only. Fillets, partial arcs and conical countersinks are left out."}))
    }

    /// Apply the view options, run `then`, and always restore the assembly.
    fn viewing<T>(&self, options: &Options, then: impl FnOnce(&Setup) -> Result<T>) -> Result<T> {
        let review = &self.scene.parts_review;
        let result = self.setup(options).and_then(|setup| then(&setup));
        review.restore_hidden(&self.scene, &[]);
        review.mark(&self.scene, &[]);
        result
    }

    fn setup(&self, options: &Options) -> Result<Setup> {
        let scene = &self.scene;
        let size = options.size()?;
        let mut camera = Camera { light_background: true, orthographic: options.has("--ortho"), ..Camera::default() };
        camera.base = match options.get("--up") {
            Some(name) => axes::with_top(&axes::y_up(), axes::axis(name)
                .ok_or_else(|| format!("--up needs x, y, z, -x, -y or -z, found {name}"))?),
            None => self.base,
        };
        camera.style = match options.get("--style") {
            None | Some("original") => DisplayStyle::Original,
            Some("mono") => DisplayStyle::Monochrome,
            Some("components") => DisplayStyle::Components,
            Some("xray") => DisplayStyle::XRay,
            Some(other) => return Err(format!("Unknown style {other}. Use original, mono, components or xray").into()),
        };
        let view = options.get("--view").map(str::to_lowercase);
        let rotation = match view.as_deref() {
            None | Some("quad" | "iso") => None,
            Some(name) => Some(view_rotation(name).map(|rotation| rotation * camera.base)
                .ok_or_else(|| format!("Unknown view {name}. Use quad, iso, front, back, left, right, top or bottom"))?),
        };
        if let Some(amount) = options.number("--explode")? {
            if !(0. ..=1.).contains(&amount) {
                return Err("--explode needs a number from 0 to 1".into());
            }
            if scene.explosion.is_none() {
                return Err("--explode needs a model with several parts".into());
            }
            camera.explode = amount as f32;
        }
        camera.fit(scene, aspect(size));
        if let Some(rotation) = rotation {
            camera.rotation = rotation;
            camera.orthographic = true;
            camera.frame(scene, aspect(size));
        }
        if let Some(text) = options.get("--section") {
            self.cut(&mut camera, text, options.has("--flip"))?;
        } else if options.has("--flip") {
            return Err("--flip needs --section".into());
        }
        let mut hidden = Vec::new();
        if let Some(text) = options.get("--isolate") {
            let keep = self.find(text)?;
            hidden.extend((0..self.parts.len()).filter(|i| !keep.contains(i)).filter_map(|i| self.parts[i].component));
        }
        if let Some(text) = options.get("--hide") {
            hidden.extend(self.components(text)?);
        }
        let selected = options.get("--select").map(|text| self.find(text)).transpose()?.unwrap_or_default();
        // Isolated parts fill the frame unless something else is asked for.
        let target = match options.get("--zoom").or_else(|| options.get("--isolate")) {
            Some(text) => Some(self.bounds(&self.find(text)?, &camera)),
            None => None,
        };
        if let Some(bounds) = target {
            camera.fit_bounds(scene, bounds, aspect(size));
        }
        scene.parts_review.restore_hidden(scene, &hidden);
        scene.parts_review.mark(scene, &selected.iter().filter_map(|&i| self.parts[i].component).collect::<Vec<_>>());
        Ok(Setup { view: view.unwrap_or_default(), size, camera, target, selected })
    }

    fn bounds(&self, indices: &[usize], camera: &Camera) -> [[f32; 3]; 2] {
        let mut all = [[f32::INFINITY; 3], [f32::NEG_INFINITY; 3]];
        for &index in indices {
            let part = &self.parts[index];
            let [lo, hi] = part.component
                .and_then(|id| parts::component_bounds(&self.scene, id, camera)).unwrap_or(part.bounds);
            for i in 0..3 {
                all[0][i] = all[0][i].min(lo[i]);
                all[1][i] = all[1][i].max(hi[i]);
            }
        }
        all
    }

    fn cut(&self, camera: &mut Camera, text: &str, flip: bool) -> Result<()> {
        let usage = || format!("--section needs an axis and position such as x=12.5 or z=50%, found {text}");
        let (axis, at) = text.split_once(['=', ':']).ok_or_else(usage)?;
        let axis = ["x", "y", "z"].iter().position(|a| a.eq_ignore_ascii_case(axis.trim())).ok_or_else(usage)?;
        let [lo, hi] = self.scene.exploded_bounds(camera.explode, false).map(|p| f64::from(p[axis]));
        let (scale, unit) = self.scale();
        let number = |s: &str| s.trim().parse::<f64>().ok().filter(|v| v.is_finite());
        let offset = match at.trim().strip_suffix('%') {
            Some(percent) => lo + (hi - lo) * number(percent).ok_or_else(usage)? / 100.,
            None => number(at).ok_or_else(usage)? / scale,
        };
        if offset <= lo || offset >= hi {
            return Err(format!("The section misses the model. {} runs from {} to {} {unit}",
                ["x", "y", "z"][axis], round(lo * scale), round(hi * scale)).into());
        }
        // Remove the side nearer the viewer, so the cut face is in sight.
        let toward = camera.to_world(glm::vec3(0., 0., 1.))[axis];
        let sign = if (toward < -1e-4) != flip { -1. } else { 1. };
        camera.clip = [0.; 4];
        camera.clip[axis] = sign;
        camera.clip[3] = sign * offset as f32;
        Ok(())
    }

    fn render(&self, options: &Options) -> Result<Value> {
        let output = PathBuf::from(options.get("--output").ok_or("render needs an output file: -o image.png")?);
        self.viewing(options, |setup| {
            let [width, height] = setup.size;
            let (scale, _) = self.scale();
            let mut value = Map::new();
            let image = if matches!(setup.view.as_str(), "" | "quad") {
                let panes = quad::panes([0, 0, width, height]);
                let size = [panes[0][2], panes[0][3]];
                let mut main = setup.camera.clone();
                let bounds = setup.target
                    .unwrap_or_else(|| self.scene.exploded_bounds(main.explode, main.legacy_explode));
                main.fit_bounds(&self.scene, bounds, aspect(size));
                let (pan, zoom) = quad::fit(&self.scene, &main, bounds, aspect(size));
                let mut sheet = image::RgbaImage::from_pixel(width, height, image::Rgba([200, 204, 210, 255]));
                for (i, [x, y, ..]) in IntoIterator::into_iter(panes).enumerate() {
                    let camera = quad::pane_camera(i, &main, pan, zoom);
                    let pane = self.frame(&camera, size, quad::PANES[i], &setup.selected)?;
                    image::imageops::replace(&mut sheet, &pane, x.into(), y.into());
                }
                value.insert("view".into(), "quad".into());
                sheet
            } else {
                value.insert("view".into(), setup.view.as_str().into());
                if setup.camera.orthographic {
                    let per_pixel = f64::from(setup.camera.per_pixel(self.scene.diameter, setup.size)) * scale;
                    value.insert("units_per_pixel".into(), round(per_pixel).into());
                }
                let title = if setup.view == "iso" { "3D".into() } else {
                    setup.view[..1].to_uppercase() + &setup.view[1..]
                };
                self.frame(&setup.camera, setup.size, &title, &setup.selected)?
            };
            image.save_with_format(&output, image::ImageFormat::Png)
                .map_err(|e| format!("Could not write {}: {e}", output.display()))?;
            value.insert("image".into(), output.display().to_string().into());
            value.insert("size_px".into(), json!(setup.size));
            if !setup.selected.is_empty() {
                value.insert("selected".into(), self.group_all(&setup.selected));
            }
            Ok(Value::Object(value))
        })
    }

    fn group_all(&self, indices: &[usize]) -> Value {
        self.groups(indices.iter().copied()).iter().take(20).map(|g| self.group(g, 20)).collect()
    }

    fn texture(&self, [width, height]: [u32; 2]) -> wgpu::Texture {
        self.renderer.uploader.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("VTX command line image"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        })
    }

    fn draw(&self, camera: &Camera, size: [u32; 2]) -> wgpu::Texture {
        let texture = self.texture(size);
        let uploader = &self.renderer.uploader;
        let mut encoder = uploader.device.create_command_encoder(&Default::default());
        self.renderer.draw(&mut encoder, &texture.create_view(&Default::default()),
            &self.renderer.depth(size[0], size[1]), Some(&self.scene), camera, aspect(size), size);
        uploader.queue.submit([encoder.finish()]);
        texture
    }

    fn frame(&self, camera: &Camera, size: [u32; 2], title: &str, selected: &[usize]) -> Result<image::RgbaImage> {
        let texture = self.draw(camera, size);
        let uploader = &self.renderer.uploader;
        let mut slot = self.painter.borrow_mut();
        let (ctx, painter) = slot.get_or_insert_with(|| (egui::Context::default(), Painter::new(&uploader.device, FORMAT)));
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(size[0] as f32, size[1] as f32))),
            ..Default::default()
        };
        let output = ctx.run(raw, |ctx| self.annotate(ctx, camera, size, title, selected));
        let meshes = ctx.tessellate(output.shapes.clone(), 1.);
        let mut encoder = uploader.device.create_command_encoder(&Default::default());
        painter.paint(&uploader.device, &uploader.queue, &mut encoder, &texture.create_view(&Default::default()), size, 1., &output, &meshes);
        let mut pixels = super::readback::Readback::texture(&uploader.device, &uploader.queue, encoder, &texture).wait(&uploader.device)?;
        for pixel in pixels.chunks_exact_mut(4) {
            pixel[3] = 255;
        }
        image::RgbaImage::from_raw(size[0], size[1], pixels).ok_or_else(|| "Unexpected image size".into())
    }

    /// Name, size, scale bar, axes and part labels, so an image stands on its own.
    fn annotate(&self, ctx: &egui::Context, camera: &Camera, size: [u32; 2], title: &str, selected: &[usize]) {
        let painter = ctx.layer_painter(egui::LayerId::background());
        let ink = Color32::from_rgb(28, 39, 53);
        let accent = Color32::from_rgb(0, 96, 170);
        let [w, h] = size.map(|v| v as f32);
        let (scale, unit) = self.scale();
        let font = FontId::proportional(15.);
        painter.text(pos2(12., 10.), Align2::LEFT_TOP, title, FontId::proportional(18.), ink);
        let [x, y, z] = self.extent(self.scene.bounds).map(|v| round((v * scale * 100.).round() / 100.));
        painter.text(pos2(12., 33.), Align2::LEFT_TOP, format!("{x} × {y} × {z} {unit}"), font.clone(), ink);
        if camera.orthographic {
            let per_pixel = f64::from(camera.per_pixel(self.scene.diameter, size)) * scale;
            let target = per_pixel * f64::from(w) * 0.2;
            let power = 10f64.powf(target.log10().floor());
            let bar = IntoIterator::into_iter([5., 2., 1.]).map(|v| v * power).find(|v| *v <= target).unwrap_or(power);
            let (y, end) = (h - 16., 14. + (bar / per_pixel) as f32);
            let pen = Stroke::new(2., ink);
            painter.line_segment([pos2(14., y), pos2(end, y)], pen);
            for x in [14., end] {
                painter.line_segment([pos2(x, y - 5.), pos2(x, y + 5.)], pen);
            }
            painter.text(pos2(14., y - 8.), Align2::LEFT_BOTTOM, format!("{} {unit}", round(bar)), font.clone(), ink);
        }
        let origin = pos2(w - 48., h - 44.);
        for (axis, name, color) in [
            (glm::Vec3::x(), "x", Color32::from_rgb(197, 63, 61)),
            (glm::Vec3::y(), "y", Color32::from_rgb(36, 130, 68)),
            (glm::Vec3::z(), "z", Color32::from_rgb(72, 82, 195)),
        ] {
            let p = glm::quat_rotate_vec3(&camera.rotation, &axis);
            let d = vec2(p.x, -p.y);
            if d.length() > 0.1 {
                painter.arrow(origin, d * 26., Stroke::new(2., color));
                painter.text(origin + d * 26. + d.normalized() * 9., Align2::CENTER_CENTER, name, font.clone(), color);
            }
        }
        let mut placed: Vec<egui::Rect> = Vec::new();
        for &index in selected.iter().take(40) {
            let [lo, hi] = self.bounds(&[index], camera);
            let Some([x, y]) = camera.project([0, 1, 2].map(|i| lo[i] * 0.5 + hi[i] * 0.5), &self.scene, size) else { continue };
            if x < 0. || y < 0. || x > w || y > h { continue; }
            let name = parts::base_name(parts::leaf(&self.parts[index].name));
            let text = painter.layout_no_wrap(format!("{} {name}", self.number(index)), FontId::proportional(13.), Color32::WHITE);
            let anchor = pos2(x, y);
            let mut rect = egui::Rect::from_min_size(anchor + vec2(14., -26.), text.size() + vec2(10., 4.));
            rect = rect.translate(vec2((w - 4. - rect.right()).min(0.), (4. - rect.top()).max(0.)));
            while placed.iter().any(|r| r.intersects(rect)) {
                rect = rect.translate(vec2(0., rect.height() + 2.));
            }
            // Out of room: the highlight and the JSON still identify the part.
            if rect.bottom() > h { continue; }
            painter.line_segment([anchor, rect.left_center()], Stroke::new(1.5, accent));
            painter.circle_filled(anchor, 3., accent);
            painter.rect_filled(rect, 3., accent);
            painter.galley(rect.min + vec2(5., 2.), text, Color32::WHITE);
            placed.push(rect);
        }
    }

    fn pick(&self, options: &Options) -> Result<Value> {
        let points = options.0.get("--at").ok_or("pick needs a pixel: --at X,Y")?;
        self.viewing(options, |setup| {
            if setup.view == "quad" {
                return Err("pick needs a single view, such as --view front".into());
            }
            let [w, h] = setup.size;
            let points = points.iter().map(|text| {
                text.split_once(',')
                    .and_then(|(x, y)| Some([x.trim().parse().ok()?, y.trim().parse().ok()?]))
                    .filter(|&[x, y]: &[u32; 2]| x < w && y < h)
                    .ok_or_else(|| format!("--at needs a pixel inside {w}x{h}, found {text}"))
            }).collect::<std::result::Result<Vec<_>, _>>()?;
            // Drawing first puts this camera on the GPU for the picks.
            self.draw(&setup.camera, setup.size);
            let device = &self.renderer.uploader.device;
            let picker = picking::Picker::new(&self.renderer);
            let hits = points.iter().map(|&at| {
                let pending = picker.begin(&self.renderer, &self.scene, setup.size, at);
                device.poll(wgpu::PollType::Wait)?;
                let mut value = json!({"at": at, "hit": false});
                if let Some(hit) = pending.poll_hit(device, &self.scene)?.ok_or("The pick did not finish")? {
                    value["hit"] = true.into();
                    value["point"] = self.point(hit.point.map(f64::from));
                    value["normal"] = json!(hit.normal.map(|n| n.map(|v| round(f64::from(v)))));
                    if let Some(index) = self.parts.iter().position(|p| p.component == hit.component) {
                        value["part"] = self.number(index).into();
                        value["name"] = self.parts[index].name.as_str().into();
                    }
                }
                Ok(value)
            }).collect::<Result<Vec<_>>>()?;
            let view = if setup.view.is_empty() { "iso" } else { &setup.view };
            Ok(json!({"view": view, "size_px": setup.size, "hits": hits}))
        })
    }
}

struct Setup {
    view: String,
    size: [u32; 2],
    camera: Camera,
    target: Option<[[f32; 3]; 2]>,
    selected: Vec<usize>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<String> {
        split(text).unwrap()
    }

    #[test]
    fn session_lines_split_like_a_shell_and_keep_windows_paths() {
        assert_eq!(words(r#"render -o "C:\my parts\a.png" --select 'M3 bolt'"#),
            ["render", "-o", r"C:\my parts\a.png", "--select", "M3 bolt"]);
        assert_eq!(words("  parts   --match \"\" "), ["parts", "--match", ""]);
        assert!(split("render -o \"oops").is_err());
    }

    #[test]
    fn options_are_checked_per_command() {
        let parse = |command: &str, text: &str| Options::parse(command, &words(text));
        let o = parse("render", "-o a.png --section=x=50% --flip --size 640x480").unwrap();
        assert_eq!(o.get("--output"), Some("a.png"));
        assert_eq!(o.get("--section"), Some("x=50%"));
        assert!(o.has("--flip"));
        assert_eq!(o.size().unwrap(), [640, 480]);
        assert_eq!(parse("pick", "--at 1,2 --at 3,4").unwrap().0["--at"].len(), 2);
        for (command, text) in [("info", "--view top"), ("render", "-o"), ("render", "-o a -o b"), ("spin", "")] {
            assert!(parse(command, text).is_err(), "{command} {text}");
        }
        assert!(parse("render", "--size 9x9").unwrap().size().is_err());
    }
}
