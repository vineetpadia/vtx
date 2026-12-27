//! Read-only PCB document. All coordinates are absolute board nanometres, Y down.
mod desktop;
mod gpu;
mod index;
pub mod models;
mod parallel;
mod parse;
pub mod query;
pub mod review;
#[allow(dead_code)] // until the 3D view builds on it
pub mod solid;
mod view;
pub(super) use desktop::{Document, Loader};

pub fn matches(path: &std::path::Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("kicad_pcb"))
}

/// Build the two independent products without serializing tessellation and indexing.
pub(super) fn prepare(
    board: &Board,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<(Index, Geometry), String> {
    std::thread::scope(|s| {
        let job = std::thread::Builder::new()
            .name("vtx pcb index".into())
            .spawn_scoped(s, || Index::build(board, cancel))
            .map_err(|e| e.to_string())?;
        let geometry = Geometry::build(board, cancel);
        let index = job.join().map_err(|_| "PCB indexing failed")??;
        Ok((index, geometry?))
    })
}
pub use gpu::{Geometry, Gpu};
pub use index::Index;
pub use parse::parse;
pub use view::View;

pub type Pt = [i64; 2];
pub type Bounds = [i64; 4]; // x_min, y_min, x_max, y_max
pub const MM: f64 = 1_000_000.;
#[derive(Default, Debug, Clone)]
pub struct Board {
    pub version: u32,
    pub thickness: Option<i64>,
    pub layers: Vec<String>, // dense canonical names in stack order
    pub nets: Vec<String>,   // dense, 0 = no net
    pub components: Vec<Component>,
    pub objects: Vec<Object>,
    pub warnings: Vec<String>,
    // 3D metadata only. Nothing here is resolved or decoded for the 2D view.
    pub stackup: Vec<Stackup>,
    pub embedded: Vec<Embedded>,
}
/// One physical layer, top to bottom, as written in (setup (stackup ...)).
#[derive(Debug, Clone)]
pub struct Stackup {
    pub name: String,   // "F.Cu", "dielectric 1", ...
    pub kind: String,   // "copper", "core", "prepreg", "Top Solder Mask", ...
    pub thickness: i64, // nm, sublayers summed, 0 when not given
    pub color: String,  // "Green", "#RRGGBBAA" or empty
}
/// Base64 of a zstd frame. Keep the location, not another copy of the data.
#[derive(Debug, Clone)]
pub struct Embedded {
    pub name: String,
    pub data: std::ops::Range<usize>, // bytes of the source file
}
/// A 3D model reference, verbatim. Offsets are mm in the footprint frame with
/// Y *up*; rotations are degrees, as in KiCad's footprint properties dialog.
#[derive(Debug, Clone, PartialEq)]
pub struct Model {
    pub path: String,
    pub offset: [f64; 3],
    pub scale: [f64; 3],
    pub rotate: [f64; 3],
    pub hidden: bool,
}
#[derive(Debug, Clone)]
pub struct Component {
    pub uuid: Option<Box<str>>,
    pub reference: String,
    pub value: String,
    pub footprint: String,
    pub angle: f64,
    pub at: Pt,
    pub layer: usize,
    pub models: Vec<Model>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Kind {
    Zone,
    Graphic,
    Track,
    Pad,
    Via,
    Text,
    Footprint,
}
/// Stored once per physical pad/via, even with per-layer padstack shapes.
#[derive(Debug, Default, Clone)]
pub struct Contact {
    pub number: String,
    pub at: Pt,
    pub kind: String,
    pub function: String,
    pub electrical: String,
    /// Copper layers of the span without an annular ring (removed as unused).
    /// The hole is still there, so `Object::layers` keeps them.
    pub bare: Vec<usize>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Fill {
    #[default]
    None,
    Stored,
    Outline,
    Keepout,
}

#[derive(Debug, Clone)]
pub struct Object {
    pub uuid: Option<Box<str>>, // source item, shared by its layer variants
    pub contour: u32,           // stored fill number within a zone layer, one-based, 0 otherwise
    pub kind: Kind,             // Footprint = footprint graphics; text independent
    pub layers: Vec<usize>,     // one or more; via span expanded, wildcard pads expanded
    pub net: usize,
    pub component: Option<usize>,
    pub contact: Option<std::sync::Arc<Contact>>,
    pub fill: Fill,
    pub secondary: bool, // extra layer representation of an already-counted object
    pub width: i64,      // track width or via diameter
    pub drill: Option<(Pt, Pt, i64)>, // capsule endpoints and diameter
    pub shapes: Vec<Shape>, // union, excluding drill
}
impl Object {
    fn number(&self) -> &str {
        self.contact.as_ref().map_or("", |p| &p.number)
    }
    /// Layers of the span on which only the hole exists.
    pub fn bare(&self) -> &[usize] {
        self.contact.as_ref().map_or(&[], |p| &p.bare)
    }
    pub fn plated(&self) -> bool {
        self.contact
            .as_ref()
            .is_none_or(|p| p.kind != "np_thru_hole")
    }
}

#[derive(Debug, Clone)]
pub enum Shape {
    Stroke(Pt, Pt, i64),  // full width, round caps; coincident = disk
    Arc(Pt, Pt, Pt, i64), // start,mid,end,width
    Rect {
        center: Pt,
        size: Pt,
        angle: f64,
        radius: i64,
    }, // degrees KiCad positive CCW (screen y down)
    Polygon(Vec<Pt>),     // filled, stored fractured contour
    Text {
        at: Pt,
        size: Pt,
        angle: f64,
        mirror: bool,
        style: TextStyle,
        text: String,
    }, // `at` is the anchor named by style.align
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextStyle {
    pub align: [i8; 2], // -1 left/top, 0 centre, 1 right/bottom, before mirroring
    pub italic: bool,
    pub line_spacing: f64,
    pub outlined: bool, // sibling polygons are the ink; this only names the text
}
impl Default for TextStyle {
    fn default() -> Self {
        Self {
            align: [0; 2],
            italic: false,
            line_spacing: 1.,
            outlined: false,
        }
    }
}
pub struct Scene {
    pub board: Board,
    pub index: Index,
    pub geometry: Geometry,
}
pub struct Display {
    pub center: [f64; 2], // mm
    pub scale: f64,       // physical px/mm
    pub flip: bool,
    pub visible: Vec<bool>,
    pub active: usize,
    pub dim: bool,
    pub opacity: f32,
    pub kinds: [bool; 7],
    pub selected: Option<usize>,
    pub highlight: Option<usize>,
    pub marks: Option<review::Marks>,
    pub grid: f64, // mm, 0 off
}
impl Display {
    /// The one layer an object is painted in: active first, then stack order.
    /// Only if every visible layer of its span lacks a ring is it one of `bare`.
    pub fn layer(&self, o: &Object) -> Option<usize> {
        if !self.kinds[o.kind as usize] {
            return None;
        }
        self.pick(&o.layers, o.bare())
    }
    fn pick(&self, layers: &[usize], bare: &[usize]) -> Option<usize> {
        let find = |bore: bool| {
            let shown = |&l: &usize| {
                self.visible.get(l).copied().unwrap_or(false) && bare.contains(&l) == bore
            };
            if shown(&self.active) && layers.contains(&self.active) {
                return Some(self.active);
            }
            layers.iter().copied().find(shown)
        };
        find(false).or_else(|| if bare.is_empty() { None } else { find(true) })
    }
}
pub fn color(name: &str) -> [u8; 3] {
    match name {
        "F.Cu" => [224, 72, 72],
        "B.Cu" => [76, 129, 235],
        "Edge.Cuts" => [245, 207, 80],
        "F.SilkS" | "F.Silkscreen" => [95, 235, 219],
        "B.SilkS" | "B.Silkscreen" => [227, 135, 215],
        s if s.ends_with(".Mask") => [165, 93, 204],
        s if s.ends_with(".Paste") => [188, 193, 205],
        s if s.ends_with(".Cu") => [
            [99, 201, 96],
            [235, 161, 68],
            [184, 116, 232],
            [78, 188, 211],
        ][s.bytes().map(usize::from).sum::<usize>() % 4],
        _ => [166, 181, 196],
    }
}
