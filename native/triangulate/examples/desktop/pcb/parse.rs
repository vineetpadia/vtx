//! Read-only KiCad 6–11 PCB import. Section order isn't significant: resolve
//! the layer stack and legacy net codes before decoding the borrowed items.
use super::{parallel, Board, Component, Kind, Object, Pt, Shape};
use std::{
    collections::HashMap,
    sync::atomic::{AtomicBool, Ordering},
};

mod aperture;
mod dimension;
mod geometry;
#[cfg(test)]
mod geometry_tests;
mod models;
mod outline;
mod pads;
mod rings;
mod split;
mod stroke;
mod syntax;
mod table;
#[cfg(test)]
mod tests;
mod text;
use geometry::Transform;
use syntax::{decoded, directory, nm, unquote, Expr, Fields};

const CANCELLED: &str = "Cancelled";
const BUDGET: usize = 1 << 20; // generated dashes and hatch lines of a board

pub fn parse(bytes: &[u8], cancel: &AtomicBool) -> Result<Board, String> {
    parse_on(parallel::threads(bytes.len(), 128 << 10), bytes, cancel)
}

pub(super) fn parse_on(threads: usize, bytes: &[u8], cancel: &AtomicBool) -> Result<Board, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err(CANCELLED.into());
    }
    let directory = directory(bytes, threads, cancel)?;
    let mut reader = Reader {
        board: Board {
            nets: vec![String::new()],
            ..Board::default()
        },
        names: HashMap::new(),
        codes: HashMap::new(),
        source: bytes.as_ptr() as usize,
        setup: Default::default(),
        margins: Default::default(),
        budget: BUDGET,
        vars: Default::default(),
        cancel,
        recent: 0,
        fork: None,
    };
    let mut files = Vec::new();
    for &e in &directory.header {
        if reader.cancelled() {
            return Err(CANCELLED.into());
        }
        match e.key {
            "version" => {
                reader.board.version = e
                    .first()
                    .parse()
                    .map_err(|_| "Invalid KiCad board version")?
            }
            "general" => reader.board.thickness = e.field("thickness").nm(),
            "property" | "title_block" => reader.variables(e),
            "layers" => {
                reader.variables(e);
                for layer in e.entries() {
                    if layer.key.parse::<u32>().is_err() || reader.layer(layer.first()).is_none() {
                        reader.warn("Invalid KiCad layer entry");
                    }
                }
            }
            "net" => {
                reader.net(e, "");
            }
            "setup" => {
                reader.setup = aperture::Setup::read(e);
                if e.field("solder_mask_min_width").nm().unwrap_or(0) > 0 {
                    reader.warn("Narrow solder mask webs shown; minimum web width not applied");
                }
                reader.stackup(e.field("stackup"));
            }
            "embedded_files" => files.push(e),
            _ => (),
        }
    }
    if reader.board.layers.is_empty() {
        reader.warn("Missing layer table; assuming two copper layers");
        reader.board.layers.extend(["F.Cu".into(), "B.Cu".into()]);
    }
    // KiCad 9+ uses id 2 for B.Cu, *before* the inner layer IDs.
    // IDs are neither vector indices nor physical stack positions.
    reader.board.layers.sort_by_key(|s| copper_order(s));
    if reader.board.version < 20210000 || reader.board.version >= 20270000 {
        reader.warn("Unrecognized KiCad version; reading supported items only");
    }
    reader.sections(threads, &files, &directory.items)?;
    if reader.cancelled() {
        return Err(CANCELLED.into());
    }
    let mut board = reader.board;
    finish(&mut board, cancel);
    if cancel.load(Ordering::Relaxed) {
        return Err(CANCELLED.into());
    }
    Ok(board)
}

/// Whatever depends on more than one item, once all of them are decoded.
fn finish(board: &mut Board, cancel: &AtomicBool) {
    rings::remove_unused(board, cancel);
}

fn copper_order(s: &str) -> u32 {
    match s {
        "F.Cu" => 0,
        "B.Cu" => u32::MAX - 1,
        _ => s
            .strip_prefix("In")
            .and_then(|s| s.strip_suffix(".Cu"))
            .and_then(|s| s.parse().ok())
            .unwrap_or(u32::MAX),
    }
}

// KiCad 6/7 spell the same DRC identity `tstamp`. Never inherit a
// footprint's identity into its children, even when they have no ID.
fn uuid(f: Fields<'_, '_>) -> Option<Box<str>> {
    let mut id = f.get("uuid").first();
    if id.is_empty() {
        id = f.get("tstamp").first();
    }
    (!id.is_empty() && id.len() <= 128).then(|| id.to_ascii_lowercase().into_boxed_str())
}

fn object(kind: Kind, layers: Vec<usize>, net: usize, component: Option<usize>) -> Object {
    Object {
        uuid: None,
        contour: 0,
        kind,
        layers,
        net,
        component,
        contact: None,
        fill: Default::default(),
        secondary: false,
        width: 0,
        drill: None,
        shapes: Vec::with_capacity(1),
    }
}

struct Reader<'a> {
    board: Board,
    names: HashMap<String, usize>,
    codes: HashMap<u32, usize>,
    source: usize,          // address of the input, to report embedded data by offset
    setup: aperture::Setup, // board-wide, complete before any item is read
    margins: aperture::Margins, // of the current footprint, else the board's
    budget: usize,          // generated dashes and hatch lines still allowed
    vars: text::Variables,  // of the board, for text
    cancel: &'a AtomicBool,
    recent: usize,                 // the layer found last
    fork: Option<split::Fork<'a>>, // a worker: `board.nets` has only its own
}

impl Reader<'_> {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    fn warn(&mut self, msg: &str) {
        // Don't flood the UI or allocate one diagnostic for every instance
        // of an unsupported item repeated across a large board.
        let warnings = &mut self.board.warnings;
        if warnings.len() <= 32 && !warnings.iter().any(|w| w == msg) {
            if warnings.len() == 32 {
                warnings.push(
                    "Additional import warnings suppressed; geometry may be incomplete".into(),
                );
            } else {
                warnings.push(msg.to_owned());
            }
            self.note_warning();
        }
    }

    fn named_net(&mut self, name: &str) -> usize {
        if name.is_empty() {
            return 0;
        }
        if let Some(id) = self.known_name(name) {
            return id;
        }
        let id = self.new_net(name);
        self.names.insert(name.to_owned(), id);
        id
    }

    fn net(&mut self, field: Expr<'_>, fallback: &str) -> usize {
        let mut args = field.words();
        let Some(first) = args.next() else {
            return self.named_net(&decoded(fallback));
        };
        // 6–9: (net code [name]); 10: (net "name") with no table.
        let Ok(code) = first.parse::<u32>() else {
            return self.named_net(&decoded(first));
        };
        if code == 0 {
            return 0;
        }
        if let Some(id) = self.declared(code) {
            return id;
        }
        let name = decoded(args.next().unwrap_or(fallback));
        self.coded_net(code, &name)
    }

    fn layer(&mut self, name: &str) -> Option<usize> {
        if name.is_empty() || name.len() > 256 || name.contains('*') {
            return None;
        }
        let all = &mut self.board.layers;
        if all.get(self.recent).is_some_and(|s| s == name) {
            return Some(self.recent);
        }
        if let Some(id) = all.iter().position(|s| s == name) {
            self.recent = id;
            return Some(id);
        }
        if all.len() >= 256 {
            return None;
        }
        all.push(name.to_owned());
        Some(all.len() - 1)
    }

    fn layers(&mut self, fields: Fields<'_, '_>) -> Option<Vec<usize>> {
        let single = fields.get("layer");
        if single.present() {
            let name = single.first();
            if !name.contains('*') && name != "F&B.Cu" {
                return Some(vec![self.layer(name)?]);
            }
        }
        let list = if single.present() {
            single
        } else {
            fields.get("layers")
        };
        let mut result = Vec::new();
        for (index, raw) in list.words().enumerate() {
            if index >= 256 {
                return None;
            }
            let name = unquote(raw);
            if let Some(suffix) = name.strip_prefix('*') {
                let before = result.len();
                for (id, layer) in self.board.layers.iter().enumerate() {
                    if layer.ends_with(suffix) {
                        result.push(id);
                    }
                }
                // Small third-party exports sometimes omit technical layers.
                if before == result.len() {
                    match suffix {
                        ".Mask" | ".Paste" | ".Adhes" | ".SilkS" | ".Fab" | ".CrtYd" | ".Cu" => {
                            result.push(self.layer(&format!("F{suffix}"))?);
                            result.push(self.layer(&format!("B{suffix}"))?);
                        }
                        _ => self.warn("Unrecognized layer wildcard"),
                    }
                }
            } else if name == "F&B.Cu" {
                result.push(self.layer("F.Cu")?);
                result.push(self.layer("B.Cu")?);
            } else {
                result.push(self.layer(name)?);
            }
        }
        result.sort_unstable();
        result.dedup();
        (!result.is_empty()).then_some(result)
    }

    fn items(&mut self, items: &[Expr<'_>], xf: Transform, component: Option<usize>) {
        let mut scratch = Vec::new();
        for &e in items {
            if self.cancelled() {
                break;
            }
            match e.key {
                "segment" | "arc" | "via" | "footprint" | "module" | "pad" | "zone" | "target"
                | "point" | "dimension" | "table" => (),
                "property" if component.is_some() => (),
                key if key.starts_with("gr_") || key.starts_with("fp_") => (),
                "image" | "barcode" | "teardrop" | "track" => {
                    self.warn(&format!("Unsupported KiCad {} geometry", e.key));
                    continue;
                }
                // Known non-geometry fields are opaque. Never descend into
                // arbitrary extension payloads, but surface unfamiliar board
                // sections so a future copper primitive cannot vanish silently.
                "version" | "generator" | "generator_version" | "host" | "general" | "paper"
                | "page" | "title_block" | "layers" | "setup" | "property" | "net"
                | "net_class" | "group" | "generated" | "embedded_fonts" | "embedded_files"
                | "uuid" => continue,
                key if component.is_none() => {
                    self.warn(&format!(
                        "Unrecognized board section {:.64}; contents not displayed",
                        key
                    ));
                    continue;
                }
                _ => continue,
            }
            scratch.clear();
            scratch.extend(e.entries());
            let f = Fields(&scratch);
            let start = self.board.objects.len();
            let result = match e.key {
                "footprint" | "module" if component.is_none() => self.footprint(e, f),
                "dimension" => self.dimension(f, component),
                "table" => self.table(f, component),
                "pad" | "via" => self.pad_or_via(e, f, xf, component),
                "zone" => self.zone(f, component),
                "gr_text" | "fp_text" | "property" | "gr_text_box" | "fp_text_box" => {
                    self.text_among(e, f, items, xf, component)
                }
                "segment" | "arc" | "target" | "point" => self.graphic(e, f, xf, component),
                key if matches!(
                    key.strip_prefix("gr_").or_else(|| key.strip_prefix("fp_")),
                    Some("line" | "arc" | "rect" | "circle" | "poly" | "curve")
                ) =>
                {
                    self.graphic(e, f, xf, component)
                }
                _ => {
                    self.warn(&format!("Unsupported KiCad {:.64} geometry", e.key));
                    continue;
                }
            };
            if !matches!(e.key, "footprint" | "module") {
                if let Some(id) = uuid(f) {
                    for obj in &mut self.board.objects[start..] {
                        obj.uuid = Some(id.clone());
                    }
                }
            }
            if result.is_none() {
                self.warn(&format!("Skipped malformed {} item", e.key));
            }
        }
    }

    fn footprint(&mut self, e: Expr<'_>, f: Fields<'_, '_>) -> Option<()> {
        // KiCad 11 rewrites legacy (at x y angle) placements on save.
        // Only the footprint placement changes, not child pad coordinates.
        let transform = f.get("transform");
        let (at, angle) = if transform.present() {
            let scale = transform.field("scale");
            if scale.present() && scale.pair()? != [1_000_000, 1_000_000] {
                self.warn("Skipped footprint with unsupported non-unit scale");
                return Some(());
            }
            let rotate = transform.field("rotate");
            let angle = if rotate.present() {
                rotate.number()?
            } else {
                0.
            };
            (transform.field("translate").pair()?, angle)
        } else {
            f.get("at").at()?
        };
        let layer = if f.get("layer").present() {
            self.layer(f.get("layer").first())?
        } else {
            self.warn("Footprint without a layer; assuming F.Cu");
            self.layer("F.Cu")?
        };
        let mut part = Component {
            uuid: uuid(f),
            reference: String::new(),
            value: String::new(),
            angle,
            footprint: decoded(e.words().next().unwrap_or_default()).into_owned(),
            at,
            layer,
            models: models::models(f),
        };
        self.embedded(f.get("embedded_files"));
        for &entry in f.0 {
            if !matches!(entry.key, "property" | "fp_text") {
                continue;
            }
            let mut words = entry.words();
            let Some(key) = words.next() else {
                continue;
            };
            let Some(value) = words.find(|s| *s != "locked") else {
                continue;
            };
            match unquote(key) {
                "Reference" | "reference" => part.reference = decoded(value).into_owned(),
                "Value" | "value" => part.value = decoded(value).into_owned(),
                _ => (),
            }
        }
        let id = self.board.components.len();
        self.board.components.push(part);
        // On B.Cu KiCad has already flipped the local coordinates and layer
        // names. Applying a second reflection here would mirror the part.
        self.margins = self.setup.margins.read(f);
        self.items(f.0, Transform::new(at, angle), Some(id));
        Some(())
    }
}
