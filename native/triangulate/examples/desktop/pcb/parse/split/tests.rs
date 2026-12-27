use super::super::{parse_on, syntax, Fields, Kind, Shape};
use super::*;
use std::fmt::Write;
use std::sync::atomic::AtomicBool;

fn read(threads: usize, bytes: &[u8]) -> String {
    match parse_on(threads, bytes, &AtomicBool::new(false)) {
        Ok(board) => format!("{board:#?}"),
        Err(e) => format!("Error: {e}"),
    }
}

// Every field of the board, or the same error.
#[track_caller]
fn same(input: &[u8]) -> String {
    let expected = read(1, input);
    for threads in [2, 5] {
        let found = read(threads, input);
        if found != expected {
            let line = found.lines().zip(expected.lines()).find(|(a, b)| a != b);
            panic!("{} threads: {:?}", threads, line);
        }
    }
    expected
}

struct Random(u64);
impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(11);
        (self.0 >> 33) as usize % n
    }
}

const START: &str = "(kicad_pcb\n\t(version 20260206)\n\t(general\n\t\t(thickness 1.6)\n\t)
\t(layers\n\t\t(0 \"F.Cu\" signal)\n\t\t(4 \"In1.Cu\" signal)\n\t\t(2 \"B.Cu\" signal)\n\t\t(1 \"F.Mask\" user)\n\t\t(3 \"B.Mask\" user)\n\t)
\t(net 0 \"\")\n\t(net 7 \"VCC\")\n";

// One item per line like KiCad, with everything that could mislead a reader
// starting in the middle of the file.
fn awkward(random: &mut Random, lines: usize, new_layers: bool) -> String {
    let mut s = String::from(START);
    for i in 0..lines {
        let (n, x) = (random.below(9), random.below(1000));
        let _ = match random.below(if new_layers { 18 } else { 17 }) {
            // A string that looks like several items, and the end of one.
            0 => writeln!(s, "\t(gr_text \"{i})\n\t(segment (start 0 0) (end 1 1) (width 1) (layer \"\"F.Cu\"\"))\n\t(\n\t(via \\\" ;\" (at {x} 1) (layer \"F.Cu\"))"),
            1 => writeln!(s, "\t# (comment \"with a quote\n\t(segment (start 0 0) (end {x} 1) (width .1) (layer \"B.Cu\") (net 7))"),
            2 => writeln!(s, "\t(segment\n\t\t(start 0 {x})\n\t\t(end 1 1)\n\t\t(width 0.1)\n\t\t(layer \"F.Cu\")\n\t\t(net \"N{n}\")\n\t\t(uuid \"0-{i}\")\n\t)"),
            // Undeclared codes: only their first use in the file counts.
            3 => writeln!(s, "\t(segment (start 0 {x}) (end 1 1) (width 0.1) (layer \"F.Cu\") (net 10{n}))"),
            4 => writeln!(s, "\t(via (at 0 {x}) (size .5) (drill .2) (layers \"F.Cu\" \"B.Cu\") (net 10{n} \"N{x}\"))"),
            5 => writeln!(s, "\t(zone (net 10{n}) (net_name \"Z{n}\") (layer \"B.Cu\") (filled_polygon (pts (xy 0 0) (xy {x} 0) (xy 0 5))))"),
            // Names and codes which are the same net.
            6 => writeln!(s, "\t(segment (start 0 {x}) (end 1 1) (width 0.1) (layer \"F.Cu\") (net 20{n} \"N{n}\"))"),
            7 => writeln!(s, "\t(gr_future_{} (at 1 1))", random.below(60)),
            8 => writeln!(s, "\t(future_{} (nested (nested)))", random.below(4)),
            9 => writeln!(s, "\t(footprint \"f\"\n\t\t(layer \"F.Cu\")\n\t\t(at {x} 2 {n}0)\n\t\t(property \"Reference\" \"R{i}\" (at 0 0) (layer \"F.Mask\"))\n\t\t(fp_text user \"${{REFERENCE}}\" (at 1 1) (layer \"B.Mask\"))\n\t\t(pad \"1\" thru_hole circle (at 1 1) (size 1 1) (drill .5) (layers \"*.Cu\" \"*.Mask\") (net \"P{x}\"))\n\t\t(embedded_files (file (name \"m{i}\") (data |AAAA|)))\n\t)"),
            10 => {
                // A large zone: arcs, other notations and points in strings.
                let _ = write!(s, "\t(zone\n\t\t(net \"Z\")\n\t\t(layers \"F.Cu\" \"B.Cu\")\n\t\t(name \"(xy 1 2) (xy 3 4)\")\n\t\t(polygon (pts (xy 0 0) (xy 9 0) (xy 0 9)))\n");
                for k in 0..1 + n {
                    let layer = ["F.Cu", "B.Cu"][k % 2];
                    let _ = write!(s, "\t\t(filled_polygon\n\t\t\t(layer \"{layer}\")\n\t\t\t(pts\n");
                    for j in 0..random.below(120) {
                        let _ = match random.below(40) {
                            0 => write!(s, "\n(arc (start {j} 1) (mid {j}.5 2) (end {j} 3))"),
                            1 => write!(s, "(xy 1e1 +{j}.25) "),
                            2 => write!(s, "( xy {j} .5)\n# (xy 7 7)\n"),
                            3 => write!(s, "(xy \"{j}\" 0)"),
                            4 => write!(s, "\n\t(xy {j}\n0)"),
                            _ => write!(s, "\t\t\t\t(xy {j}.{x} -{k}.123456)\n"),
                        };
                    }
                    s.push_str("\t\t\t)\n\t\t)\n");
                }
                writeln!(s, "\t)")
            }
            11 => writeln!(s, "\t(embedded_files\n\t\t(file\n\t\t\t(name \"b{i}\")\n\t\t\t(data |{}|)\n\t\t)\n\t)", "QUJD\n\t\t\t\t".repeat(40 * n)),
            12 => writeln!(s, "\t(net {n} \"late {n}\")"),
            13 => writeln!(s, "\t(gr_line (start 0 0) (end 1 {x}) (layer \"Missing*\"))"),
            14 => writeln!(s, "\t(gr_text \"é\\\\{x}\\xC2\\265\" (at 0 0) (layer \"B.Cu\"))"),
            15 => writeln!(s, "\t(segment (start 0 {x}) (end 1 1)) (arc (start 1 0) (mid 0 1) (end -1 0) (width .1) (layer \"B.Cu\"))"),
            16 => writeln!(s, "\t(table) (image (data \"\\\"(\")) (dimension)"),
            _ => writeln!(s, "\t(gr_line (start 0 0) (end 1 {x}) (width .1) (layer \"In{}.Cu\"))", 2 + n),
        };
    }
    s.push_str(")\n");
    s
}

#[test]
fn threads_agree_on_awkward_boards() {
    let mut random = Random(1);
    let mut warnings = 0;
    let mut proven = 0;
    for i in 0..60 {
        let text = awkward(&mut random, 1 << (i % 11), i % 3 == 0);
        let go = AtomicBool::new(false);
        let found = syntax::speculate(text.as_bytes(), 3, &go).unwrap();
        proven += found.is_some() as usize;
        let board = same(text.as_bytes());
        assert!(!board.starts_with("Error"), "{}", board);
        warnings += board.matches("warnings suppressed").count();
    }
    assert!(warnings > 0);
    assert!((10..50).contains(&proven), "{}", proven);
}

// One wrong byte may close a string, a list or the file, or move an item.
#[test]
fn threads_agree_on_damaged_boards() {
    let mut random = Random(2);
    let text = awkward(&mut random, 100, false).into_bytes();
    let mut errors = 0;
    for _ in 0..600 {
        let mut text = text.clone();
        for _ in 0..1 + random.below(2) {
            let at = random.below(text.len());
            match random.below(4) {
                0 => text.truncate(at + 1),
                1 => drop(text.remove(at)),
                2 => text.insert(at, b"()\"#;\\\n \0\xff"[random.below(10)]),
                _ => text[at] = b"()\"#;\\\n \0\xff"[random.below(10)],
            }
        }
        errors += same(&text).starts_with("Error") as usize;
    }
    assert!((100..590).contains(&errors), "{}", errors);
}

#[test]
fn threads_agree_on_unusual_layouts() {
    let items = "(segment (start 0 0) (end 1 1) (width .1) (layer F.Cu) (net N))".repeat(100);
    for text in [
        // One line, and nested lists indented like items.
        format!("(kicad_pcb (version 20260206) (layers (0 F.Cu signal)){items})"),
        format!("(kicad_pcb (version 20260206)\n(layers (0 F.Cu signal))\n{items}\n)"),
        format!(
            "{START}{}\n)",
            "\t(footprint \"f\"\n\t(layer F.Cu)\n\t(at 1 1)\n\t(fp_line (start 0 0) (end 1 1) (layer F.Cu))\n\t)\n"
                .repeat(50)
        ),
        format!("{START}\t(group {}))", "\n\t(".repeat(120) + &")".repeat(120)),
        format!("{START}\t(group {}))", "\n\t(".repeat(130) + &")".repeat(130)),
        // Everything after the first item is one string.
        format!("{START}\t(gr_text \"{}\" (at 0 0) (layer F.Cu)))", "\n\t(via)".repeat(400)),
        format!("{START}\t(gr_text \"{} (at 0 0) (layer F.Cu)))", "\n\t(via)".repeat(400)),
        format!("{START}\n\n\n) ; end {}", "\n\t(via)".repeat(400)),
        format!("{START}\n)\n{}", "\n\t(via)".repeat(400)),
    ] {
        same(text.as_bytes());
    }
}

#[test]
fn a_large_zone_is_read_ahead() {
    let points: String = (0..4000)
        .map(|i| format!("\t\t\t\t(xy {i}.5 -{i})\n"))
        .collect();
    let text = format!(
        "{START}\t(zone\n\t\t(net \"Z\")\n\t\t(layer \"F.Cu\")\n\t\t(filled_polygon\n\t\t\t(layer \"F.Cu\")\n\t\t\t(pts\n{points}\t\t\t)\n\t\t)\n\t)\n)\n"
    );
    same(text.as_bytes());
    let cancel = AtomicBool::new(false);
    // Found in spite of an item that extends over most pieces.
    let found = syntax::speculate(text.as_bytes(), 4, &cancel)
        .unwrap()
        .unwrap();
    let items: Vec<_> = found.items.into_iter().flatten().collect();
    assert_eq!(items.len(), 6);
    let zone = items[5];
    let runs = zone
        .pieces(3000)
        .iter()
        .map(|p| p.read(&cancel).unwrap())
        .collect();
    let ahead = Ahead::new(runs);
    let entries: Vec<_> = zone.with(&ahead).entries().collect();
    let mut contour = Fields(&entries).get("filled_polygon").field("pts");
    let mut n = 0;
    while let Some(run) = contour.run() {
        assert_eq!(run[0], [n * 1_000_000 + 500_000, -n * 1_000_000]);
        n += run.len() as i64;
    }
    assert_eq!(n, 4000);
    assert!(contour.pop().is_none());
}

#[test]
fn workers_stop_when_cancelled_and_keep_kinds() {
    let text = awkward(&mut Random(3), 300, false);
    let cancelled = parse_on(4, text.as_bytes(), &AtomicBool::new(true));
    assert_eq!(cancelled.unwrap_err(), "Cancelled");
    let board = parse_on(4, text.as_bytes(), &AtomicBool::new(false)).unwrap();
    assert!(board.objects.iter().all(|o| o.net < board.nets.len()));
    let label = board
        .objects
        .iter()
        .find(|o| o.kind == Kind::Text && o.component.is_some());
    assert!(
        matches!(&label.unwrap().shapes[..], [Shape::Text { text, .. }] if text.starts_with('R'))
    );
}

// Workers number components from zero in every task. Nothing remembered by
// number may leak from one footprint into the next.
#[test]
fn fields_of_a_footprint_do_not_leak_between_tasks() {
    let mut s = String::from(START);
    for i in 0..400 {
        let _ = writeln!(s, "\t(footprint \"f\"\n\t\t(layer \"F.Cu\")\n\t\t(at {i} 2)\n\t\t(property \"MPN\" \"part{i}\" (at 0 0) (layer \"F.Mask\") (hide yes))\n\t\t(fp_text user \"${{MPN}}\" (at 1 1) (layer \"B.Mask\"))\n\t)");
    }
    s.push(')');
    let found = same(s.as_bytes());
    for i in [0, 1, 199, 399] {
        assert!(found.contains(&format!("\"part{i}\"")), "part{}", i);
    }
}
