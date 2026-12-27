//! Headless inspection of the imported board, independent of the scene, index
//! and display. Report the file's net assignments, never inferred connectivity.
use super::{Board, Kind, Object, Pt, Shape, MM};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

pub const HELP: &str = "\
PCB INSPECTION (KiCad .kicad_pcb)
  info         version, layer stack, object counts and import warnings
  components   placements and pad counts  --match TEXT  --layer L  --net NAME
  nets         net and route counts       --match TEXT  --layer L  --ref REF
  layers       objects per layer          --match TEXT  --copper   --net NAME
  component    pads and assigned nets     --ref U4   [--pad N] [--net NAME] [--layer L]
  net          pad endpoints              --name GND [--ref REF] [--pad N] [--layer L]
  net          route details              --name GND --routes [--kind track|via|zone] [--layer L]

Lists take --limit N (default 40, 0 for counts only) and --offset N. --match
searches names or component references and values by substring. Other names
must match in full. Use --id N instead of --ref for duplicate references
(1-based id from components). --layer on components is the placement layer;
elsewhere it selects objects. Detail counts cover the whole component or net.
Coordinates are absolute [x,y] in mm, Y down. Oval and slot start/end are cap
centres. A null net means no assignment, not an electrical check. Padstacks,
zones and pads with solder mask or paste clearances can have separate objects
per layer. without_ring lists layers a hole passes without annular ring.
";

pub fn query(board: &Board, command: &str, args: &[String]) -> Result<Value, String> {
    let (filter, page) = Filter::parse(board, command, args)?;
    let mut result = match command {
        "info" => info(board),
        "components" => components(board, &filter, page),
        "nets" => nets(board, &filter, page),
        "layers" => layers(board, &filter, page),
        "component" => {
            let id = filter.part.ok_or("component needs --ref REF or --id N")?;
            component(board, id, &filter, page)
        }
        "net" => {
            let id = filter.net.ok_or("net needs --name NAME")?;
            net(board, id, &filter, page)
        }
        _ => return Err(format!("Unknown PCB command {command}")),
    };
    result["ok"] = true.into();
    result["command"] = command.into();
    result["unit"] = "mm".into();
    result["import_warnings"] = board.warnings.len().into();
    result["warnings"] = json!(board.warnings);
    Ok(result)
}

// Prefer exact spelling, including for numeric names. A case-insensitive
// fallback is useful for hand-typed queries, but must still be unique.
pub fn resolve<'a>(
    what: &str,
    text: &str,
    names: impl Iterator<Item = (usize, &'a str)> + Clone,
) -> Result<usize, String> {
    let exact = names.clone().any(|(_, name)| name == text);
    let mut hits = names.filter(|&(_, name)| {
        if exact {
            name == text
        } else {
            name.eq_ignore_ascii_case(text)
        }
    });
    match (hits.next(), hits.next()) {
        (Some((id, _)), None) => Ok(id),
        (None, _) => Err(format!("No {what} named {text:?}")),
        _ if what == "component" => Err(format!(
            "Ambiguous component {text:?}. List components --match TEXT and use --id N"
        )),
        _ => Err(format!("Ambiguous {what} {text:?}. Use the exact spelling")),
    }
}

struct Filter<'a> {
    part: Option<usize>,
    net: Option<usize>,
    layer: Option<usize>,
    text: Option<String>,
    pad: Option<&'a str>,
    copper: bool,
    routes: bool,
    kind: Option<Kind>,
}

impl<'a> Filter<'a> {
    fn parse(board: &Board, command: &str, args: &'a [String]) -> Result<(Self, Page), String> {
        let allowed: &[&str] = match command {
            "info" => &[],
            "components" => &["--match", "--layer", "--net"],
            "nets" => &["--match", "--layer", "--ref", "--id"],
            "layers" => &["--match", "--copper", "--net"],
            "component" => &["--ref", "--id", "--net", "--pad", "--layer"],
            "net" => &[
                "--name", "--ref", "--id", "--pad", "--layer", "--routes", "--kind",
            ],
            _ => return Err(format!("Unknown PCB command {command}")),
        };
        let mut values = HashMap::new();
        let mut args = args.iter().map(String::as_str);
        while let Some(arg) = args.next() {
            let (name, inline) = arg
                .split_once('=')
                .map_or((arg, None), |(k, v)| (k, Some(v)));
            let paging = command != "info" && matches!(name, "--limit" | "--offset");
            if !paging && !allowed.contains(&name) {
                return Err(format!("{command} does not take {arg}"));
            }
            let value = if matches!(name, "--routes" | "--copper") {
                if inline.is_some() {
                    return Err(format!("{name} takes no value"));
                }
                ""
            } else {
                inline
                    .or_else(|| args.next().filter(|v| !v.starts_with("--")))
                    .filter(|v| !v.trim().is_empty())
                    .ok_or_else(|| format!("{name} needs a value"))?
            };
            if values.insert(name, value).is_some() {
                return Err(format!("{name} is given twice"));
            }
        }
        let get = |key: &str| values.get(key).copied();
        let integer = |key: &str| {
            get(key)
                .map(|v| {
                    v.parse::<usize>()
                        .map_err(|_| format!("{key} needs a non-negative whole number, found {v}"))
                })
                .transpose()
        };
        let part = match (get("--ref"), integer("--id")?) {
            (Some(_), Some(_)) => return Err("Choose either --ref or --id, not both".into()),
            (Some(text), None) => Some(resolve(
                "component",
                text,
                board
                    .components
                    .iter()
                    .enumerate()
                    .map(|(i, c)| (i, c.reference.as_str())),
            )?),
            (None, Some(id)) if (1..=board.components.len()).contains(&id) => Some(id - 1),
            (None, Some(id)) => return Err(format!("No component with --id {id}")),
            (None, None) => None,
        };
        let net = get("--name")
            .or_else(|| get("--net"))
            .map(|text| {
                resolve(
                    "net",
                    text,
                    board.nets.iter().map(String::as_str).enumerate().skip(1),
                )
            })
            .transpose()?;
        let layer = get("--layer")
            .map(|text| {
                resolve(
                    "layer",
                    text,
                    board.layers.iter().map(String::as_str).enumerate(),
                )
            })
            .transpose()?;
        let routes = get("--routes").is_some();
        let pad = get("--pad");
        if routes && (part.is_some() || pad.is_some()) {
            return Err("--ref, --id and --pad filter endpoints, not --routes".into());
        }
        let kind = match get("--kind") {
            None => None,
            Some(_) if !routes => return Err("--kind needs --routes".into()),
            Some("track") => Some(Kind::Track),
            Some("via") => Some(Kind::Via),
            Some("zone") => Some(Kind::Zone),
            Some(_) => return Err("--kind needs track, via or zone".into()),
        };
        let filter = Self {
            part,
            net,
            layer,
            pad,
            routes,
            kind,
            text: get("--match").map(str::to_lowercase),
            copper: get("--copper").is_some(),
        };
        let page = Page {
            offset: integer("--offset")?.unwrap_or(0),
            limit: integer("--limit")?.unwrap_or(40),
            ..Page::default()
        };
        Ok((filter, page))
    }

    fn matches(&self, name: &str) -> bool {
        self.text
            .as_ref()
            .is_none_or(|s| name.to_lowercase().contains(s))
    }

    fn on_layer(&self, obj: &Object) -> bool {
        self.layer.is_none_or(|id| obj.layers.contains(&id))
    }

    fn endpoint(&self, obj: &Object) -> bool {
        obj.kind == Kind::Pad
            && self.part.is_none_or(|id| obj.component == Some(id))
            && self.net.is_none_or(|id| obj.net == id)
            && self.pad.is_none_or(|n| obj.number() == n)
    }
}

/// Count all matches, but allocate JSON only for rows on the requested page.
#[derive(Default)]
struct Page {
    offset: usize,
    limit: usize,
    matched: usize,
    list: Vec<Value>,
}

impl Page {
    fn add(&mut self, row: impl FnOnce() -> Value) {
        if self.matched >= self.offset && self.list.len() < self.limit {
            self.list.push(row());
        }
        self.matched += 1;
    }

    fn finish(self, mut result: Value) -> Value {
        result["matched"] = self.matched.into();
        result["offset"] = self.offset.into();
        result["returned"] = self.list.len().into();
        result["truncated"] = (self.matched.saturating_sub(self.offset) > self.list.len()).into();
        result["list"] = Value::Array(self.list);
        result
    }
}

#[derive(Clone, Default)]
struct Counts {
    kinds: [usize; 7],
    drills: usize,
    pads_without_net: usize,
    widths: Option<[i64; 2]>,
}

impl Counts {
    fn add(&mut self, obj: &Object) {
        self.kinds[obj.kind as usize] += 1;
        self.drills += usize::from(obj.drill.is_some());
        self.pads_without_net += usize::from(obj.kind == Kind::Pad && obj.net == 0);
        if obj.kind == Kind::Track {
            let [min, max] = self.widths.get_or_insert([obj.width; 2]);
            *min = (*min).min(obj.width);
            *max = (*max).max(obj.width);
        }
    }

    fn json(&self) -> Value {
        let count = |kind: Kind| self.kinds[kind as usize];
        let mut row = json!({
            "objects": self.kinds.iter().sum::<usize>(), "pads": count(Kind::Pad),
            "tracks": count(Kind::Track), "vias": count(Kind::Via),
            "zones": count(Kind::Zone), "drills": self.drills,
        });
        if self.pads_without_net > 0 {
            row["pads_without_net"] = self.pads_without_net.into();
        }
        if let Some(range) = self.widths {
            row["track_width_range"] = json!(range.map(mm));
        }
        for (key, kind) in [
            ("graphics", Kind::Graphic),
            ("footprint_graphics", Kind::Footprint),
            ("texts", Kind::Text),
        ] {
            if count(kind) > 0 {
                row[key] = count(kind).into();
            }
        }
        row
    }
}

fn info(board: &Board) -> Value {
    let mut counts = Counts::default();
    for obj in board.objects.iter().filter(|o| !o.secondary) {
        counts.add(obj);
    }
    let mut result = counts.json();
    result["thickness_mm"] = json!(board.thickness.map(mm));
    result["version"] = board.version.into();
    result["nets"] = board.nets.len().saturating_sub(1).into();
    result["components"] = board.components.len().into();
    result["layers"] = board.layers.len().into();
    result["copper_layers"] = board
        .layers
        .iter()
        .filter(|s| s.ends_with(".Cu"))
        .map(|s| json!(s))
        .collect();
    result["coordinates"] = "absolute [x,y], +Y down".into();
    result["note"] = "Net assignments only, not a connectivity check. Counts are physical items; detail rows can include extra layer variants.".into();
    result
}

fn layers(board: &Board, filter: &Filter, mut page: Page) -> Value {
    let mut counts = vec![Counts::default(); board.layers.len()];
    for obj in &board.objects {
        if filter.net.is_none_or(|n| obj.net == n) {
            for &layer in &obj.layers {
                counts[layer].add(obj);
            }
        }
    }
    for (name, stats) in board.layers.iter().zip(counts) {
        let copper = name.ends_with(".Cu");
        if (!filter.copper || copper)
            && filter.matches(name)
            && (filter.net.is_none() || stats.kinds.iter().any(|&n| n != 0))
        {
            page.add(|| {
                let mut row = stats.json();
                row["name"] = name.as_str().into();
                row["copper"] = copper.into();
                row
            });
        }
    }
    page.finish(json!({}))
}

#[derive(Clone, Default)]
struct PartCounts {
    pads: usize,
    without_net: usize,
    nets: usize,
}

impl PartCounts {
    fn json(&self, board: &Board, id: usize) -> Value {
        let part = &board.components[id];
        json!({"id": id + 1, "uuid": part.uuid, "ref": part.reference, "value": part.value,
            "at": part.at.map(mm), "layer": board.layers[part.layer],
            "footprint": part.footprint, "angle_deg": part.angle,
            "pads": self.pads, "nets": self.nets, "pads_without_net": self.without_net})
    }
}

fn components(board: &Board, filter: &Filter, mut page: Page) -> Value {
    let mut counts = vec![PartCounts::default(); board.components.len()];
    let mut links = HashSet::new();
    for pad in board
        .objects
        .iter()
        .filter(|o| o.kind == Kind::Pad && !o.secondary)
    {
        let Some(id) = pad.component else { continue };
        let part = &mut counts[id];
        part.pads += 1;
        if pad.net == 0 {
            part.without_net += 1;
        } else if links.insert((id, pad.net)) {
            part.nets += 1;
        }
    }
    for (id, c) in board.components.iter().enumerate() {
        if filter.layer.is_none_or(|layer| c.layer == layer)
            && filter.net.is_none_or(|net| links.contains(&(id, net)))
            && (filter.matches(&c.reference) || filter.matches(&c.value))
        {
            page.add(|| counts[id].json(board, id));
        }
    }
    page.finish(json!({}))
}

fn component(board: &Board, id: usize, filter: &Filter, mut page: Page) -> Value {
    let mut counts = PartCounts::default();
    let mut nets = HashSet::new();
    for obj in &board.objects {
        if obj.component != Some(id) || obj.kind != Kind::Pad {
            continue;
        }
        counts.pads += usize::from(!obj.secondary);
        if obj.net == 0 {
            counts.without_net += usize::from(!obj.secondary);
        } else {
            nets.insert(obj.net);
        }
        if filter.endpoint(obj) && filter.on_layer(obj) {
            page.add(|| pad(board, obj, false));
        }
    }
    counts.nets = nets.len();
    page.finish(counts.json(board, id))
}

fn nets(board: &Board, filter: &Filter, mut page: Page) -> Value {
    let mut counts = vec![Counts::default(); board.nets.len()];
    let mut owners = vec![0usize; board.nets.len()];
    let mut selected = vec![filter.part.is_none() && filter.layer.is_none(); board.nets.len()];
    let mut links = HashSet::new();
    for obj in board.objects.iter().filter(|o| o.net != 0) {
        if !obj.secondary {
            counts[obj.net].add(obj);
        }
        if obj.kind == Kind::Pad {
            if let Some(id) = obj.component {
                if links.insert((id, obj.net)) {
                    owners[obj.net] += 1;
                }
            }
        }
        if filter.on_layer(obj) && (filter.part.is_none() || filter.endpoint(obj)) {
            selected[obj.net] = true;
        }
    }
    for (id, name) in board.nets.iter().enumerate().skip(1) {
        if selected[id] && filter.matches(name) {
            page.add(|| {
                let mut row = counts[id].json();
                row["name"] = name.as_str().into();
                row["components"] = owners[id].into();
                row
            });
        }
    }
    page.finish(json!({}))
}

fn net(board: &Board, id: usize, filter: &Filter, mut page: Page) -> Value {
    let mut counts = Counts::default();
    let mut owners = HashSet::new();
    let mut used = vec![false; board.layers.len()];
    for obj in board.objects.iter().filter(|o| o.net == id) {
        if !obj.secondary {
            counts.add(obj);
        }
        if obj.kind == Kind::Pad {
            owners.extend(obj.component);
        }
        for &layer in &obj.layers {
            used[layer] = true;
        }
        if !filter.on_layer(obj) {
            continue;
        }
        if filter.routes {
            if matches!(obj.kind, Kind::Track | Kind::Via | Kind::Zone)
                && filter.kind.is_none_or(|k| k == obj.kind)
            {
                page.add(|| route(board, obj));
            }
        } else if filter.endpoint(obj) {
            page.add(|| pad(board, obj, true));
        }
    }
    let mut result = counts.json();
    result["name"] = board.nets[id].as_str().into();
    result["components"] = owners.len().into();
    result["layers"] = board
        .layers
        .iter()
        .zip(used)
        .filter(|&(_, on)| on)
        .map(|(s, _)| json!(s))
        .collect();
    result["showing"] = if filter.routes { "routes" } else { "pads" }.into();
    page.finish(result)
}

fn mm(nm: i64) -> f64 {
    nm as f64 / MM
}

fn layer_names(board: &Board, obj: &Object) -> Value {
    obj.layers.iter().map(|&i| json!(board.layers[i])).collect()
}

// The hole goes through these layers, but there is no copper around it.
pub fn without_ring(row: &mut Value, board: &Board, obj: &Object) {
    let bare = obj.bare().iter().filter(|l| obj.layers.contains(l));
    let names: Vec<_> = bare.map(|&l| board.layers[l].as_str()).collect();
    if !names.is_empty() {
        row["without_ring"] = json!(names);
    }
}

// Both oval pads and slots are capsules. Start/end are the cap centres.
fn capsule(a: Pt, b: Pt, diameter: i64) -> Value {
    let center = [0, 1].map(|i| (a[i] as f64 + b[i] as f64) / (2. * MM));
    let mut row = json!({"at": center, "diameter": mm(diameter)});
    if a != b {
        let axis = (a[0].abs_diff(b[0]) as f64).hypot(a[1].abs_diff(b[1]) as f64);
        row["length"] = ((axis.round() + diameter as f64) / MM).into();
        row["start"] = json!(a.map(mm));
        row["end"] = json!(b.map(mm));
    }
    row
}

fn drill(obj: &Object) -> Value {
    obj.drill.map_or(Value::Null, |(a, b, d)| capsule(a, b, d))
}

// A compact location for polygon pads and zone contours. Only inspect the
// stored coordinates, not outline stroke thickness or a reconstructed fill.
fn point_bounds(obj: &Object) -> Value {
    let mut min = [i64::MAX; 2];
    let mut max = [i64::MIN; 2];
    let mut include = |p: Pt| {
        for i in 0..2 {
            min[i] = min[i].min(p[i]);
            max[i] = max[i].max(p[i]);
        }
    };
    for shape in &obj.shapes {
        match shape {
            Shape::Polygon(points) => points.iter().copied().for_each(&mut include),
            Shape::Stroke(a, b, _) => {
                include(*a);
                include(*b);
            }
            _ => return Value::Null,
        }
    }
    if min[0] > max[0] {
        Value::Null
    } else {
        json!([min.map(mm), max.map(mm)])
    }
}

fn pad(board: &Board, obj: &Object, endpoint: bool) -> Value {
    // The first shape of a custom pad is only its anchor, not its extent.
    let mut row = match obj.shapes.first() {
        Some(Shape::Stroke(a, b, d)) => {
            let mut row = capsule(*a, *b, *d);
            row["shape"] = if a == b { "circle" } else { "oval" }.into();
            row
        }
        Some(Shape::Rect {
            center,
            size,
            angle,
            radius,
        }) => json!({
            "shape": if *radius > 0 { "roundrect" } else { "rect" },
            "at": center.map(mm), "size": size.map(mm), "angle_deg": angle, "radius": mm(*radius),
        }),
        // Original centres aren't retained for chamfers and trapezoids.
        Some(Shape::Polygon(_)) => {
            json!({"shape": "polygon", "at": null, "bounds": point_bounds(obj)})
        }
        _ => json!({"at": null}),
    };
    if obj.shapes.len() > 1 {
        row =
            json!({"shape": "custom", "at": row["at"], "anchor": row, "shapes": obj.shapes.len()});
    }
    row["pad"] = obj.number().into();
    if let Some(pin) = &obj.contact {
        row["mount"] = json!(pin.kind);
        row["anchor_mm"] = json!(pin.at.map(mm));
        if row["at"].is_null() {
            row["at"] = json!(pin.at.map(mm));
        }
        if !pin.function.is_empty() {
            row["pin_function"] = json!(pin.function);
        }
        if !pin.electrical.is_empty() {
            row["pin_type"] = json!(pin.electrical);
        }
    }
    if obj.secondary {
        row["layer_variant"] = true.into();
    }
    row["uuid"] = json!(obj.uuid);
    row["layers"] = layer_names(board, obj);
    without_ring(&mut row, board, obj);
    row["drill"] = drill(obj);
    if endpoint {
        let part = obj.component.map(|id| &board.components[id]);
        row["component_id"] = json!(obj.component.map(|id| id + 1));
        row["ref"] = json!(part.map(|c| &c.reference));
        row["value"] = json!(part.map(|c| &c.value));
    } else {
        row["net"] = if obj.net == 0 {
            Value::Null
        } else {
            board.nets[obj.net].as_str().into()
        };
    }
    row
}

fn route(board: &Board, obj: &Object) -> Value {
    let mut row = match obj.kind {
        Kind::Track => {
            let mut row = match obj.shapes.first() {
                Some(Shape::Stroke(a, b, _)) => {
                    json!({"shape": "segment", "start": a.map(mm), "end": b.map(mm)})
                }
                Some(Shape::Arc(a, m, b, _)) => {
                    json!({"shape": "arc", "start": a.map(mm), "mid": m.map(mm), "end": b.map(mm)})
                }
                _ => json!({}),
            };
            row["kind"] = "track".into();
            row["width"] = mm(obj.width).into();
            row
        }
        Kind::Via => {
            let at = match obj.shapes.first() {
                Some(Shape::Stroke(a, _, _)) => Some(a.map(mm)),
                _ => None,
            };
            json!({"kind": "via", "type": obj.contact.as_ref().map(|p|&p.kind), "at": at, "diameter": mm(obj.width), "drill": drill(obj)})
        }
        Kind::Zone => {
            json!({"kind": "zone", "stored_fill": obj.fill==super::Fill::Stored, "shapes": obj.shapes.len(), "point_bounds": point_bounds(obj)})
        }
        _ => unreachable!("only route objects"),
    };
    if obj.secondary {
        row["layer_variant"] = true.into();
    }
    row["uuid"] = json!(obj.uuid);
    if obj.contour != 0 {
        row["contour"] = obj.contour.into();
    }
    row["layers"] = layer_names(board, obj);
    without_ring(&mut row, board, obj);
    row
}

/// Also used for pixel hits and both sides of a revision comparison.
pub fn object(b: &Board, index: &super::Index, id: usize) -> Value {
    let o = &b.objects[id];
    let mut row = match o.kind {
        Kind::Pad => pad(b, o, true),
        Kind::Track | Kind::Via | Kind::Zone => route(b, o),
        _ => json!({"uuid":o.uuid, "layers":layer_names(b,o)}),
    };
    row["object_id"] = (id + 1).into();
    row["kind"] = format!("{:?}", o.kind).into();
    row["description"] = index.describe(b, id).into();
    row["component_id"] = json!(o.component.map(|i| i + 1));
    row["component_uuid"] = json!(o.component.and_then(|i| b.components[i].uuid.as_ref()));
    row["ref"] = json!(o.component.map(|i| &b.components[i].reference));
    row["pad"] = json!(o
        .contact
        .as_ref()
        .filter(|p| !p.number.is_empty())
        .map(|p| &p.number));
    row["net"] = json!((o.net != 0).then(|| &b.nets[o.net]));
    row["bounds_mm"] = json!(index.object_bounds(id).map(mm));
    row
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    fn board() -> Board {
        super::super::parse(
            br#"(kicad_pcb (version 20260206)
            (layers (0 F.Cu signal) (2 B.Cu signal) (4 In1.Cu signal) (1 F.Mask user))
            (net "GND") (net "0") (net "unused")
            (footprint "ic" (layer B.Cu) (at 10 20 90)
                (property "Reference" "U4") (property "Value" "Driver")
                (pad "A1" thru_hole roundrect (at 2 3 -90) (size 2 4)
                    (drill oval .5 1.5 (offset .25 0)) (layers "*.Cu" "F.Mask") (net "GND"))
                (pad "2" smd circle (at 1 0) (size .5 .5) (layers B.Cu) (net "GND"))
                (pad "3" smd oval (at 2 0) (size 2 1) (layers B.Cu) (net "0"))
                (pad "4" smd rect (at 3 0) (size 1 1) (layers B.Cu)))
            (footprint "r" (layer F.Cu) (at 5 6) (property "Reference" "R3")
                (pad "1" smd rect (at .000001 0) (size 1 1) (layers F.Cu) (net "GND")))
            (segment (start 1 0) (end 2 0) (width .25) (layer F.Cu) (net "GND"))
            (arc (start 2 0) (mid 3 -1) (end 4 0) (width .125) (layer B.Cu) (net "GND"))
            (via (at 4 0) (size .8) (drill .3) (layers F.Cu B.Cu) (net "GND"))
            (zone (layer In1.Cu) (net "GND") (polygon (pts (xy 0 0) (xy 5 0) (xy 5 5)))))"#,
            &AtomicBool::new(false),
        )
        .unwrap()
    }

    fn ask(b: &Board, line: &str) -> Result<Value, String> {
        let mut words = line.split_whitespace();
        query(
            b,
            words.next().unwrap(),
            &words.map(String::from).collect::<Vec<_>>(),
        )
    }

    #[test]
    fn placement_pad_offsets_and_net_zero() {
        let b = board();
        let part = ask(&b, "component --ref=u4").unwrap();
        assert_eq!(part["at"], json!([10., 20.]));
        assert_eq!(part["pads"], 4);
        assert_eq!(part["nets"], 2);
        assert_eq!(part["pads_without_net"], 1);
        let pads = &part["list"];
        assert_eq!(pads[0]["net"], "GND");
        assert_eq!(pads[0]["at"], json!([13., 18.25]));
        assert_eq!(
            pads[0]["layers"],
            json!(["F.Cu", "In1.Cu", "B.Cu", "F.Mask"])
        );
        assert_eq!(
            pads[0]["drill"],
            json!({"at": [13., 18.], "diameter": 0.5, "length": 1.5,
            "start": [13.5, 18.], "end": [12.5, 18.]})
        );
        assert_eq!(pads[2]["net"], "0");
        assert!(pads[3]["net"].is_null());
        assert_eq!(
            ask(&b, "component --ref U4 --pad A1 --net GND --layer F.Cu").unwrap()["matched"],
            1
        );
    }

    #[test]
    fn paged_endpoints_have_whole_net_counts() {
        let b = board();
        let net = ask(&b, "net --name GND --limit 1 --offset=1").unwrap();
        assert_eq!(net["components"], 2);
        assert_eq!(net["matched"], 3);
        assert_eq!(net["returned"], 1);
        assert_eq!(net["truncated"], true);
        assert_eq!(net["list"][0]["ref"], "U4");
        assert_eq!(net["list"][0]["pad"], "2");
        let r = ask(&b, "net --name GND --ref R3").unwrap();
        assert_eq!(r["pads"], 3);
        assert_eq!(r["matched"], 1);
        assert_eq!(r["list"][0]["at"], json!([5.000001, 6.]));
        assert_eq!(
            ask(&b, "net --name GND --limit 0").unwrap()["list"],
            json!([])
        );
    }

    #[test]
    fn route_detail_keeps_arcs_widths_and_expanded_via_layers() {
        let b = board();
        let routes = ask(&b, "net --name GND --routes").unwrap();
        assert_eq!(routes["track_width_range"], json!([0.125, 0.25]));
        assert_eq!(routes["matched"], 4);
        assert_eq!(routes["list"][0]["width"], 0.25);
        assert_eq!(routes["list"][1]["mid"], json!([3., -1.]));
        assert_eq!(routes["list"][2]["drill"]["diameter"], 0.3);
        assert_eq!(
            routes["list"][2]["layers"],
            json!(["F.Cu", "In1.Cu", "B.Cu"])
        );
        assert_eq!(routes["list"][3]["kind"], "zone");
        assert_eq!(
            routes["list"][3]["point_bounds"],
            json!([[0., 0.], [5., 5.]])
        );
        let via = ask(&b, "net --name GND --routes --kind via --layer In1.Cu").unwrap();
        assert_eq!(via["matched"], 1);
        assert_eq!(via["list"][0]["diameter"], 0.8);
    }

    #[test]
    fn summaries_filter_by_placement_or_object_and_keep_warnings() {
        let b = board();
        let info = query(&b, "info", &[]).unwrap();
        assert_eq!(info["unit"], "mm");
        assert_eq!(info["components"], 2);
        assert_eq!(info["nets"], 3);
        assert_eq!(info["pads"], 5);
        assert_eq!(info["import_warnings"], 1);
        assert!(info["warnings"][0].as_str().unwrap().contains("outline"));
        assert_eq!(
            ask(&b, "components --net GND --layer F.Cu").unwrap()["matched"],
            1
        );
        assert_eq!(
            ask(&b, "components --match driv").unwrap()["list"][0]["ref"],
            "U4"
        );
        assert_eq!(ask(&b, "nets --ref U4").unwrap()["matched"], 2);
        assert_eq!(
            ask(&b, "nets --match unused").unwrap()["list"][0]["pads"],
            0
        );
        let stack = ask(&b, "layers --copper --net GND").unwrap();
        assert_eq!(stack["matched"], 3);
        assert_eq!(stack["list"][1]["name"], "In1.Cu");
        assert_eq!(stack["list"][1]["pads"], 1);
        assert_eq!(stack["list"][1]["vias"], 1);
    }

    #[test]
    fn reject_ambiguous_targets_and_wrong_options() {
        let mut b = board();
        b.components[1].reference = "U4".into();
        b.nets.push("gnd".into());
        assert!(ask(&b, "net --name GND").is_ok());
        assert_eq!(ask(&b, "component --id 2").unwrap()["pads"], 1);
        for line in [
            "component --ref U4",
            "nets --ref U4",
            "net --name Gnd",
            "net --name GN",
            "component --id 0",
            "net",
            "info --limit 1",
            "nets --limit -1",
            "net --name --routes",
            "component --ref U4 --id 1",
            "nets --match a --match=b",
            "layers --copper=false",
            "net --name GND --routes --pad A1",
            "net --name GND --kind via",
            "nets --layer bad",
        ] {
            assert!(ask(&b, line).is_err(), "{}", line);
        }
    }
}
