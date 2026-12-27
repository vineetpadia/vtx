//! Heights and colors from the stackup, with KiCad's usual board as fallback.
use super::super::{Board, Stackup, MM};

pub const COPPER: [u8; 4] = [206, 160, 72, 255];
const COPPER_THICKNESS: f64 = 0.035;
const MASK_THICKNESS: f64 = 0.01;
const SILK_THICKNESS: f64 = 0.01;
const BOARD_THICKNESS: f64 = 1.6;

pub struct Stack {
    /// Layer index in the board of F.Cu, the inner ones and B.Cu, in order.
    pub layers: Vec<Option<usize>>,
    /// Lower and upper face of each in mm. Inner ones lie in the substrate.
    pub copper: Vec<[f64; 2]>,
    pub thickness: f64,
    pub masked: [bool; 2], // top, bottom, as all of these
    pub mask_thickness: [f64; 2],
    pub silk: [f64; 2],
    pub mask: [[u8; 4]; 2],
    pub ink: [[u8; 4]; 2],
    pub body: [u8; 4],
}

impl Stack {
    pub fn new(board: &Board, warnings: &mut Vec<String>) -> Self {
        let find = |name: &str| board.layers.iter().position(|l| l == name);
        let mut layers = vec![find("F.Cu")];
        layers.extend((0..board.layers.len()).map(Some).filter(|&l| {
            let name = &board.layers[l.unwrap()];
            name.ends_with(".Cu") && name != "F.Cu" && name != "B.Cu"
        }));
        layers.push(find("B.Cu"));
        let n = layers.len();
        let row = |name: &str| board.stackup.iter().position(|s| s.name == name);
        let thick = |row: Option<usize>, default: f64| match row.map(|i| board.stackup[i].thickness)
        {
            Some(t) if t > 0 => (t as f64 / MM).min(1.),
            _ => default,
        };
        let outer = [row("F.Cu"), row("B.Cu")];
        let outer_thickness = outer.map(|r| thick(r, COPPER_THICKNESS));
        // KiCad writes "F.Mask"; the type names the side for other writers.
        let side = |word: [&str; 2], kind: &str| {
            [0, 1].map(|i| {
                row(word[i]).or_else(|| {
                    let kind = format!("{} {kind}", ["Top", "Bottom"][i]);
                    board
                        .stackup
                        .iter()
                        .position(|s| s.kind.eq_ignore_ascii_case(&kind))
                })
            })
        };
        let mask = side(["F.Mask", "B.Mask"], "Solder Mask");
        let silk = side(["F.SilkS", "B.SilkS"], "Silk Screen");
        let mask_thickness = mask.map(|r| thick(r, MASK_THICKNESS));

        let mut copper = Vec::new();
        let mut thickness = 0.;
        if let [Some(first), Some(last)] = outer {
            let between = board.stackup.get(first + 1..last).unwrap_or_default();
            thickness = between.iter().map(|s| s.thickness.max(0) as f64 / MM).sum();
            if thickness > 1e-3 && thickness < 100. {
                let mut z = thickness;
                let mut faces = std::collections::HashMap::new();
                for s in between {
                    let next = z - s.thickness.max(0) as f64 / MM;
                    faces.insert(s.name.as_str(), [next, z]);
                    z = next;
                }
                copper = layers[1..n - 1]
                    .iter()
                    .filter_map(|l| faces.get(board.layers[(*l)?].as_str()).copied())
                    .collect();
            } else {
                thickness = 0.;
            }
        }
        if thickness == 0. {
            // The board thickness includes the outer copper and mask.
            let total = match board.thickness {
                Some(t) if t > 0 => (t as f64 / MM).min(100.),
                _ => BOARD_THICKNESS,
            };
            let coats: f64 = outer_thickness.iter().chain(&mask_thickness).sum();
            thickness = if total > 2. * coats {
                total - coats
            } else {
                total
            };
        }
        if copper.len() != n - 2 {
            if !board.stackup.is_empty() {
                warnings
                    .push("Stackup does not list every copper layer; spacing them evenly".into());
            }
            let half = (COPPER_THICKNESS * 0.5).min(thickness * 0.2 / n as f64);
            copper = (1..n - 1)
                .map(|i| thickness * (1. - i as f64 / (n - 1) as f64))
                .map(|z| [z - half, z + half])
                .collect();
        }
        copper.insert(0, [thickness, thickness + outer_thickness[0]]);
        copper.push([-outer_thickness[1], 0.]);
        let color = |r: Option<usize>| r.map_or("", |i| board.stackup[i].color.as_str());
        let core = board
            .stackup
            .iter()
            .find(|s| dielectric(s) && !s.color.is_empty());
        Self {
            masked: [0, 1].map(|i| {
                let layer = find(["F.Mask", "B.Mask"][i]).is_some();
                layer && (board.stackup.is_empty() || mask[i].is_some())
            }),
            mask_thickness,
            silk: silk.map(|r| thick(r, SILK_THICKNESS)),
            mask: mask.map(|r| named(color(r), 212).unwrap_or([18, 74, 44, 212])),
            ink: silk.map(|r| named(color(r), 255).unwrap_or(WHITE)),
            body: core
                .and_then(|s| laminate(&s.color))
                .unwrap_or([128, 118, 78, 255]),
            layers,
            copper,
            thickness,
        }
    }
    /// Outer face of the mask above the substrate.
    pub fn mask_face(&self, side: usize) -> f64 {
        let [low, high] = self.copper[side * (self.copper.len() - 1)];
        high - low + self.mask_thickness[side]
    }
}

fn dielectric(s: &Stackup) -> bool {
    ["core", "prepreg", "dielectric"]
        .iter()
        .any(|k| s.kind.eq_ignore_ascii_case(k) || s.name.starts_with(k))
}

const WHITE: [u8; 4] = [238, 238, 232, 255];

// "#RRGGBB" or "#RRGGBBAA"
fn hex(color: &str, alpha: u8) -> Option<[u8; 4]> {
    let digits = color.strip_prefix('#').filter(|d| d.is_ascii())?;
    let byte = |i: usize| u8::from_str_radix(digits.get(2 * i..2 * i + 2)?, 16).ok();
    let a = if digits.len() == 8 { byte(3)? } else { alpha };
    (digits.len() == 6 || digits.len() == 8).then_some([byte(0)?, byte(1)?, byte(2)?, a])
}

fn named(color: &str, alpha: u8) -> Option<[u8; 4]> {
    let mut alpha = alpha;
    let [r, g, b] = match color.to_ascii_lowercase().as_str() {
        "green" => [18, 74, 44],
        "red" => [190, 20, 24],
        "blue" => [10, 48, 130],
        "purple" => [58, 16, 84],
        "black" => {
            // What little light the others let through would turn this brown.
            alpha = alpha.max(242);
            [16, 16, 18]
        }
        "white" => [WHITE[0], WHITE[1], WHITE[2]],
        "yellow" => [190, 170, 20],
        _ => return hex(color, alpha),
    };
    Some([r, g, b, alpha])
}

fn laminate(color: &str) -> Option<[u8; 4]> {
    let color = color.to_ascii_lowercase();
    Some(match color.as_str() {
        c if c.starts_with("ptfe") => [226, 224, 214, 255],
        c if c.starts_with("polyimide") => [190, 118, 30, 255],
        c if c.starts_with("phenolic") => [146, 98, 58, 255],
        c if c.starts_with("alumin") => [176, 178, 182, 255],
        _ => return hex(&color, 255),
    })
}
