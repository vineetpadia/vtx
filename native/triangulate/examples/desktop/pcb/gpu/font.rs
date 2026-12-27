//! Newstroke, the public-domain stroke face KiCad draws board text with, and a
//! single-line layout measured against KiCad's own plots. Strokes go into the
//! ordinary capsule stream, so glyphs remain sharp without a glyph atlas, OS
//! fonts, or a scale-dependent text layout pass.
use super::super::TextStyle;
use super::{check, AtomicBool, Pt};
use std::sync::OnceLock;

// 21 units per text height. Bearings and points are offsets from 'R'.
const EM: f64 = 21.;
const BASELINE: f64 = 8.; // rows of the raw glyph frame above the line origin
const PITCH: f64 = 1.609944; // line to line, in text heights
const HEIGHT: f64 = 1.17; // nominal height of the first line, for justification
const TAB: f64 = 4.; // text widths per four-column tab stop ...
const TAB_INSET: f64 = 5.; // ... less these units
const SCRIPT: f64 = 0.8; // size of sub- and superscripts
const SUBSCRIPT: f64 = 0.12; // their origin, in text heights, down
const SUPERSCRIPT: f64 = -0.28;
const BAR: f64 = -1.23; // overbar height, and trim at both of its ends
const BAR_TRIM: f64 = 0.1;
const SLANT: f64 = 0.125;
// Stand-ins for missing glyphs: the author's, and one as wide as KiCad's Han.
const BOX: &[u8] = b"F^K[KFYFY[K[";
const WIDE_BOX: &[u8] = b"CbG[GF]F][G[";
// Thick pens displace the text slightly from its nominal anchor.
const PEN_X: f64 = 1. / 1.52;
const PEN_Y: f64 = -0.052;

struct Face {
    runs: Vec<(u32, usize)>, // first code point, index of its glyph
    glyphs: Vec<&'static [u8]>,
}

fn face() -> &'static Face {
    static FACE: OnceLock<Face> = OnceLock::new();
    FACE.get_or_init(|| {
        let mut runs = Vec::with_capacity(64);
        let mut glyphs = Vec::with_capacity(3000);
        for line in include_str!("newstroke.txt").lines() {
            if let Some(code) = line.strip_prefix(' ') {
                runs.push((u32::from_str_radix(code, 16).unwrap_or(0), glyphs.len()));
            } else if !runs.is_empty() {
                glyphs.push(line.as_bytes()); // anything earlier is the notice
            }
        }
        Face { runs, glyphs }
    })
}

fn glyph(c: char) -> Option<&'static [u8]> {
    let Face { runs, glyphs } = face();
    let i = runs.partition_point(|r| r.0 <= c as u32).checked_sub(1)?;
    let index = runs[i].1 + (c as u32 - runs[i].0) as usize;
    let end = runs.get(i + 1).map_or(glyphs.len(), |r| r.1);
    (index < end).then(|| glyphs[index])
}

fn offset(byte: u8) -> f64 {
    byte as f64 - b'R' as f64
}

/// Pen width KiCad uses for a stored thickness (0 = none given).
pub(in super::super) fn pen([w, h]: Pt, thickness: i64, bold: bool) -> i64 {
    let pen = if thickness > 0 {
        thickness
    } else if bold {
        w / 5
    } else {
        w / 8 // the width of the text, also when it is taller than wide
    };
    pen.min(w.min(h) / 4).max(1)
}

/// Byte positions of the braces around each markup run, by closing brace.
pub(in super::super) fn markup(line: &str) -> Vec<[usize; 2]> {
    let bytes = line.as_bytes();
    let marked = |i: usize| i > 0 && matches!(bytes[i - 1], b'~' | b'^' | b'_');
    let (mut open, mut pairs) = (Vec::new(), Vec::new());
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'{' {
            open.push(i);
        } else if b == b'}' {
            pairs.extend(open.pop().filter(|&s| marked(s)).map(|start| [start, i]));
        }
    }
    pairs
}

enum Item {
    Glyph(&'static [u8], f64, f64, f64), // x, y of its own origin, scale
    Bar(f64, f64),
}

// `~{overbar}`, `^{superscript}` and `_{subscript}`, freely nested. A marker
// without its closing brace is ordinary text, as are other braces. Text widths
// are the unit of x and text heights that of y. Returns the advance.
fn layout(
    line: &str,
    known: &mut bool,
    cancel: &AtomicBool,
    mut visit: impl FnMut(Item),
) -> Result<f64, String> {
    #[derive(Clone, Copy)]
    struct Run {
        mark: u8,
        start: f64,
        sub: bool,
        sup: bool,
    }
    let bytes = line.as_bytes();
    let mut pairs: Vec<_> = markup(line).into_iter().flatten().collect();
    pairs.sort_unstable();
    let mut pairs = pairs.into_iter().peekable();
    let mut stack: Vec<Run> = Vec::new();
    let mut run = Run {
        mark: 0,
        start: 0.,
        sub: false,
        sup: false,
    };
    // Tab stops count from the last change of markup, in columns.
    let (mut x, mut origin, mut column) = (0., 0., 0usize);
    let mut chars = line.char_indices().enumerate();
    while let Some((n, (i, c))) = chars.next() {
        if n & 255 == 0 {
            check(cancel)?;
        }
        if bytes.get(i + 1) == Some(&b'{') && pairs.peek() == Some(&(i + 1)) {
            pairs.next();
            chars.next(); // the brace
            stack.push(run);
            run = Run {
                mark: bytes[i],
                start: x,
                sub: run.sub || c == '_',
                sup: run.sup || c == '^',
            };
            (origin, column) = (x, 0);
            continue;
        }
        if pairs.peek() == Some(&i) {
            pairs.next();
            if run.mark == b'~' && x > run.start {
                visit(Item::Bar(run.start + BAR_TRIM, x - BAR_TRIM));
            }
            run = stack.pop().unwrap_or(run);
            (origin, column) = (x, 0);
            continue;
        }
        if c == '\t' {
            let stop = |column: usize| origin + column as f64 / 4. * TAB - TAB_INSET / EM;
            column = (column / 4 + 1) * 4;
            if stop(column) <= x {
                column += 4;
            }
            x = stop(column).max(x);
            continue;
        }
        let shape = match glyph(c) {
            Some(shape) => shape,
            None => match c {
                '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' => continue,
                '\u{2060}'..='\u{206f}' | '\u{feff}' => continue,
                _ if c.is_whitespace() => b"LX",
                _ if c < ' ' => glyph('?').unwrap_or(BOX),
                _ => {
                    *known = false;
                    match c {
                        '\u{3400}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' => WIDE_BOX,
                        _ => BOX,
                    }
                }
            },
        };
        let (scale, y) = if run.sub {
            (SCRIPT, SUBSCRIPT)
        } else if run.sup {
            (SCRIPT, SUPERSCRIPT)
        } else {
            (1., 0.)
        };
        let (left, right) = (offset(shape[0]), offset(shape[1]));
        visit(Item::Glyph(
            &shape[2..],
            x - left / EM * scale,
            y,
            scale / EM,
        ));
        x += (right - left) / EM * scale;
        column += 1;
    }
    Ok(x)
}

/// Advance of one line, in nanometres.
pub(in super::super) fn advance(line: &str, size: Pt, cancel: &AtomicBool) -> Result<f64, String> {
    Ok(layout(line, &mut true, cancel, |_| ())? * size[0] as f64)
}

/// Center lines of the glyphs in board coordinates. False: some are unknown.
pub(in super::super) fn strokes(
    at: Pt,
    size: Pt,
    angle: f64,
    mirror: bool,
    style: TextStyle,
    pen: i64,
    text: &str,
    cancel: &AtomicBool,
    mut add: impl FnMut([f64; 2], [f64; 2]),
) -> Result<bool, String> {
    if style.outlined {
        return Ok(true);
    }
    let [w, h] = size.map(|v| v as f64);
    let pen = pen as f64;
    let (s, c) = angle.to_radians().sin_cos();
    let mut known = true;
    let rows = text.lines().count().max(1) as f64;
    let [h_align, v_align] = style.align.map(|a| (a as f64 + 1.) * 0.5);
    let pitch = PITCH * style.line_spacing;
    let top = h * (1. - v_align * (HEIGHT + (rows - 1.) * pitch)) + PEN_Y * pen;
    let mut items = Vec::new();
    for (row, line) in text.lines().enumerate() {
        items.clear();
        let width = layout(line, &mut known, cancel, |item| items.push(item))?;
        let left = -h_align * width * w - style.align[0] as f64 * PEN_X * pen;
        let y0 = top + row as f64 * pitch * h;
        let place = |x: f64, y: f64| {
            let mut x = left + x;
            if mirror {
                x = -x;
            }
            let y = y0 + y;
            [at[0] as f64 + c * x + s * y, at[1] as f64 + c * y - s * x]
        };
        for (n, item) in items.iter().enumerate() {
            if n & 255 == 0 {
                check(cancel)?;
            }
            let (points, x, y, scale) = match *item {
                Item::Glyph(points, x, y, scale) => (points, x, y, scale),
                Item::Bar(a, b) => {
                    add(place(a * w, BAR * h), place(b * w, BAR * h));
                    continue;
                }
            };
            let mut last = None;
            for pair in points.chunks_exact(2) {
                last = if pair[0] == b' ' {
                    None
                } else {
                    let dy = (offset(pair[1]) - BASELINE) * scale * h;
                    let lean = if style.italic { dy * SLANT } else { 0. };
                    let p = place((x + offset(pair[0]) * scale) * w - lean, y * h + dy);
                    if let Some(prev) = last {
                        add(prev, p);
                    }
                    Some(p)
                };
            }
        }
    }
    Ok(known)
}
