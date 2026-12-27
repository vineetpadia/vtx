//! Revision-local inspection, shared by the desktop and headless commands.
//! A mark is RGB, plus a bit for geometry from the previous revision. Zero
//! means context, never a claim about whether copper is electrically joined.
use super::{Board, Bounds, Fill, Index, Object, Pt, MM};
use serde::Deserialize;
use std::{collections::BTreeMap, path::Path, sync::Arc};

mod compare;
pub use compare::{compare, Change, Comparison};
#[cfg(test)]
mod tests;

pub type Marks = Arc<Vec<u32>>;
pub const OLD: u32 = 1 << 24;
pub const ADDED: u32 = 0x42ed92;
pub const REMOVED: u32 = 0xff5575 | OLD;
pub const CHANGED: u32 = 0xffc344;
pub const PREVIOUS: u32 = 0xd18aff | OLD;
pub const FOCUS: u32 = 0x5ffff7;
const PALETTE: [u32; 8] = [
    FOCUS, CHANGED, 0xff72b5, 0x94e959, 0x9f94ff, 0xff8956, 0x62aaff, 0xf1ff7e,
];

fn island_color(net: usize, ordinal: usize) -> u32 {
    // Keep the same colors in a net-filtered request as in the full report.
    // For very fragmented nets vary the hue rather than repeating every 8.
    if ordinal < PALETTE.len() {
        return PALETTE[(net - 1 + ordinal) % PALETTE.len()];
    }
    let hue = ((ordinal + net) as f64 * 0.61803398875).fract() * 6.;
    let x = (60. + 190. * (1. - (hue % 2. - 1.).abs())) as u32;
    let [r, g, b] = match hue as usize {
        0 => [250, x, 60],
        1 => [x, 250, 60],
        2 => [60, 250, x],
        3 => [60, x, 250],
        4 => [x, 60, 250],
        _ => [250, 60, x],
    };
    r << 16 | g << 8 | b
}

pub fn rgb(color: u32) -> [u8; 3] {
    [(color >> 16) as u8, (color >> 8) as u8, color as u8]
}

pub fn focus(board: &Board, ids: impl IntoIterator<Item = usize>) -> Marks {
    let mut colors = vec![0; board.objects.len()];
    for i in ids {
        colors[i] = FOCUS;
    }
    Arc::new(colors)
}

pub fn bounds(index: &Index, ids: impl IntoIterator<Item = usize>) -> Option<Bounds> {
    ids.into_iter()
        .map(|i| index.object_bounds(i))
        .reduce(|a, b| {
            [
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[2].max(b[2]),
                a[3].max(b[3]),
            ]
        })
}

#[derive(Clone, Copy)]
pub struct Circle {
    pub at: Pt,
    pub radius: i64,
}
impl Circle {
    pub fn parse(xy: &str, radius: &str) -> Result<Self, String> {
        let mm = |s: &str| {
            s.trim()
                .parse::<f64>()
                .ok()
                .filter(|x| x.is_finite() && x.abs() <= 1e6)
                .ok_or_else(|| format!("Expected a finite coordinate in mm (±1000000), got {s}"))
        };
        let (x, y) = xy.split_once(',').ok_or("Expected X,Y in mm")?;
        let r = mm(radius)?;
        if r < 0. {
            return Err("Radius must be nonnegative".into());
        }
        Ok(Self {
            at: [mm(x)?, mm(y)?].map(|n| (n * MM).round() as i64),
            radius: (r * MM).round() as i64,
        })
    }
    pub fn bounds(self) -> Bounds {
        let [x, y] = self.at;
        let r = self.radius;
        [x - r, y - r, x + r, y + r]
    }
}

pub struct Located {
    pub ids: Vec<usize>,
    pub component: Option<usize>,
    pub bounds: Bounds,
}
pub fn locate(board: &Board, index: &Index, uuid: &str) -> Result<Located, String> {
    let key = uuid.trim().to_ascii_lowercase();
    if key.is_empty() {
        return Err("Expected a KiCad UUID".into());
    }
    let ids = index.uuid(board, &key);
    let mut components = board
        .components
        .iter()
        .enumerate()
        .filter(|(_, c)| c.uuid.as_deref() == Some(&key));
    if let Some((i, _)) = components.next() {
        if !ids.is_empty() || components.next().is_some() {
            return Err(format!("Ambiguous footprint UUID: {key}"));
        }
        return Ok(Located {
            component: Some(i),
            bounds: index.component_bounds(i),
            ids: board
                .objects
                .iter()
                .enumerate()
                .filter_map(|(j, o)| (o.component == Some(i)).then_some(j))
                .collect(),
        });
    }
    let bounds = bounds(index, ids.iter().copied())
        .ok_or_else(|| format!("No displayed object or footprint with UUID {key}"))?;
    Ok(Located {
        ids: ids.to_vec(),
        component: None,
        bounds,
    })
}

fn copper(board: &Board, o: &Object, layer: Option<usize>) -> bool {
    !matches!(o.fill, Fill::Keepout | Fill::Outline)
        && o.layers.iter().any(|&l| {
            layer.is_none_or(|id| id == l)
                && board.layers[l].ends_with(".Cu")
                && !o.bare().contains(&l)
        })
}

// EEflow pad-islands format. Also accept explicit layer/contour selectors
// so external solvers can label individual regions of a multi-polygon pour.
#[derive(Deserialize)]
struct Report {
    groups: BTreeMap<String, Vec<Vec<Member>>>,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum Member {
    Uuid(String),
    Region(Region),
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Region {
    uuid: String,
    layer: Option<String>,
    contour: Option<u32>,
}

pub struct Island {
    pub net: usize,
    pub number: usize,
    pub color: u32,
    pub objects: Vec<usize>,
}

pub struct Islands {
    pub groups: Vec<Island>,
    pub marks: Marks,
}

pub fn islands(
    board: &Board,
    index: &Index,
    path: &Path,
    net: Option<usize>,
    number: Option<usize>,
) -> Result<Islands, String> {
    let report = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    parse_islands(board, index, &report, net, number)
}

fn parse_islands(
    board: &Board,
    index: &Index,
    data: &[u8],
    net: Option<usize>,
    number: Option<usize>,
) -> Result<Islands, String> {
    if number.is_some() && net.is_none() {
        return Err("Selecting an island also requires a net".into());
    }
    let report: Report = serde_json::from_slice(data)
        .map_err(|e| format!("Invalid islands report (expected groups by net): {e}"))?;
    let nets: std::collections::HashMap<_, _> = board
        .nets
        .iter()
        .enumerate()
        .skip(1)
        .map(|(i, n)| (n.as_str(), i))
        .collect();
    let mut groups = Vec::new();
    let mut marks = vec![0; board.objects.len()];
    let mut owner = vec![0; board.objects.len()];
    let mut serial = 0;
    for (name, sets) in report.groups {
        if net.is_some_and(|n| board.nets[n] != name) {
            continue;
        }
        let &n = nets
            .get(name.as_str())
            .ok_or_else(|| format!("Unknown report net: {name}"))?;
        for (j, members) in sets.into_iter().enumerate() {
            let id = j + 1;
            serial += 1;
            let color = island_color(n, j);
            let mut objects = Vec::new();
            for member in members {
                let Region {
                    uuid,
                    layer,
                    contour,
                } = match member {
                    Member::Uuid(uuid) => Region {
                        uuid,
                        layer: None,
                        contour: None,
                    },
                    Member::Region(r) => r,
                };
                let layer = layer
                    .map(|name| {
                        board
                            .layers
                            .iter()
                            .position(|l| l == &name)
                            .ok_or_else(|| format!("Unknown report layer: {name}"))
                    })
                    .transpose()?;
                if contour.is_some() && (layer.is_none() || contour == Some(0)) {
                    return Err("A zone contour needs a layer and a one-based number".into());
                }
                let mut matched = false;
                for &i in index.uuid(board, &uuid.to_ascii_lowercase()) {
                    let o = &board.objects[i];
                    if !copper(board, o, layer) || contour.is_some_and(|k| o.contour != k) {
                        continue;
                    }
                    if o.net != n {
                        return Err(format!("UUID {uuid} is not on report net {name}"));
                    }
                    if owner[i] != 0 && owner[i] != serial {
                        return Err(format!("Conflicting island memberships for {uuid}"));
                    }
                    matched = true;
                    if owner[i] == 0 {
                        objects.push(i);
                        owner[i] = serial;
                    }
                }
                if !matched {
                    return Err(format!(
                        "No matching copper for {uuid} on {name} (island {id})"
                    ));
                }
            }
            if objects.is_empty() {
                return Err(format!("Empty island {id} on {name}"));
            }
            if number.is_none_or(|v| v == id) {
                for &i in &objects {
                    marks[i] = color;
                }
                groups.push(Island {
                    net: n,
                    number: id,
                    color,
                    objects,
                });
            }
        }
    }
    if groups.is_empty() {
        return Err("No matching islands in report".into());
    }
    Ok(Islands {
        groups,
        marks: Arc::new(marks),
    })
}
