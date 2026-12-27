//! Expected coordinates are KiCad's own: `kicad-cli pcb export svg` of the
//! same items, in mm from the anchor.
use super::super::super::{gpu::font, Board, Kind, Object, Shape};
use super::outline;
use std::sync::atomic::AtomicBool;

fn board(items: &str) -> Board {
    let text = format!(
        r#"(kicad_pcb (version 20241229) (layers (0 "F.Cu" signal) (2 "B.Cu" signal "back")
            (5 "F.SilkS" user "F.Silkscreen")) (title_block (title "Amp") (rev "2${{TITLE}}")
            (comment 3 "third")) (property "Lot" "${{Batch}}-7") (property "Batch" "B")
            (property "Loop" "${{Loop}}") {items})"#
    );
    super::super::parse(text.as_bytes(), &AtomicBool::new(false)).unwrap()
}

fn strokes(obj: &Object) -> Vec<[f64; 4]> {
    let mut out = Vec::new();
    for shape in &obj.shapes {
        if let Shape::Text {
            at,
            size,
            angle,
            mirror,
            style,
            text,
        } = shape
        {
            let cancel = AtomicBool::new(false);
            font::strokes(
                *at,
                *size,
                *angle,
                *mirror,
                *style,
                obj.width,
                text,
                &cancel,
                |a, b| out.push([a[0], a[1], b[0], b[1]].map(|v| v / 1e6 - 100.)),
            )
            .unwrap();
        }
    }
    out
}

fn text(obj: &Object) -> &str {
    obj.shapes
        .iter()
        .find_map(|s| match s {
            Shape::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .unwrap()
}

#[track_caller]
fn check(item: &str, pen: i64, expected: &[[f64; 4]]) {
    let b = board(item);
    let strokes = strokes(&b.objects[0]);
    assert_eq!(b.objects[0].width, pen);
    assert_eq!(strokes.len(), expected.len(), "{:?}", strokes);
    for (a, b) in strokes.iter().flatten().zip(expected.iter().flatten()) {
        assert!((a - b).abs() < 1e-4, "{:?}", strokes);
    }
}

#[test]
fn strokes_match_kicad_plots() {
    check(
        r#"(gr_text "L" (at 100 100 30) (layer "F.SilkS") (effects (font (size 2 1)
            (thickness 0.2) (italic yes)) (justify left bottom mirror)))"#,
        200_000,
        &[
            [-0.8498, 0.196, -0.4374, -0.0421],
            [-0.4374, -0.0421, -1.6539, -1.6491],
        ],
    );
    check(
        r#"(gr_text "L\nI^{L}" (at 100 100 -90) (layer "F.SilkS") (effects (font (size 1.5 1)
            (thickness 0.15) (line_spacing 1.5)) (justify right top)))"#,
        150_000,
        &[
            [-1.5636, -0.1939, -1.5636, -0.6701],
            [-1.5636, -0.6701, -0.0636, -0.6701],
            [-5.186, -0.9844, -3.686, -0.9844],
            [-4.7517, -0.1749, -4.7517, -0.5558],
            [-4.7517, -0.5558, -3.5517, -0.5558],
        ],
    );
    check(
        r#"(gr_text "~{L}\tI" (at 100 100) (layer "F.SilkS")
            (effects (font (size 1 1) (thickness 0.1))))"#,
        100_000,
        &[
            [-1.8095, 0.4574, -2.2857, 0.4574],
            [-2.2857, 0.4574, -2.2857, -0.5426],
            [-2.4238, -0.8202, -1.8143, -0.8202],
            [2.2857, 0.4574, 2.2857, -0.5426],
        ],
    );
}

#[test]
fn pen_follows_the_text_width_bold_and_a_cap() {
    let pen = |font: &str| {
        board(&format!(
            r#"(gr_text "I" (at 0 0) (layer "F.Cu") (effects (font {font})))"#
        ))
        .objects[0]
            .width
    };
    assert_eq!(pen("(size 3 1)"), 125_000);
    assert_eq!(pen("(size 1 1) bold"), 200_000);
    assert_eq!(pen("(size 1 2) (thickness 0) (bold yes)"), 250_000);
    assert_eq!(pen("(size 1 1) (thickness 0.9)"), 250_000);
    assert_eq!(pen("(size 1 1) (thickness 0.15) (bold yes)"), 150_000);
}

#[test]
fn unbalanced_markup_and_unknown_glyphs_stay_visible() {
    let count = |s: &str| {
        let mut n = 0;
        let known = font::strokes(
            [0; 2],
            [1_000_000; 2],
            0.,
            false,
            Default::default(),
            1,
            s,
            &AtomicBool::new(false),
            |_, _| n += 1,
        )
        .unwrap();
        (n, known)
    };
    let (tilde, brace) = (count("~").0, count("{").0);
    assert_eq!(count("I"), (1, true));
    assert_eq!(count("~{I}"), (2, true));
    assert_eq!(count("~{}^{}_{} \t"), (0, true));
    assert_eq!(count("~{I"), (tilde + brace + 1, true));
    assert_eq!(count("~{I^{I}"), (tilde + brace + 2, true));
    assert_eq!(count("~{I{I}I}"), (2 * brace + 4, true));
    assert_eq!(count("I\u{200b}\u{a0}I"), (2, true));
    assert_eq!(count("I中"), (5, false));
    assert_eq!(count(&"~{".repeat(5000)), (5000 * (tilde + brace), true));
}

#[test]
fn text_variables_come_from_the_board_or_stay() {
    let part = r#"(footprint "lib:QFN" (layer "B.Cu") (at 1 1)
        (property "Reference" "U1" (at 0 0) (layer "B.Cu") (hide yes))
        (property "Value" "a{slash}b" (at 0 0) (layer "B.Cu") (hide yes))
        (property "MPN" "${VALUE}!" (at 0 0) (layer "B.Cu") (hide yes))
        (pad "2" smd rect (at 0 0) (size 1 1) (layers "B.Cu") (net 3 "/x/RST") (pinfunction "~{R}"))
        (fp_text user "TEXT" (at 0 0) (layer "B.Cu")))"#;
    let fp = |s: &str| text(&board(&part.replace("TEXT", s)).objects[1]).to_owned();
    assert_eq!(fp("%R ${VALUE} ${MPN}"), "U1 a/b a/b!");
    assert_eq!(fp("${FOOTPRINT_LIBRARY}:${FOOTPRINT_NAME}"), "lib:QFN");
    assert_eq!(
        fp("${NET_NAME(2)} ${SHORT_NET_NAME(2)} ${PIN_NAME(2)}"),
        "/x/RST RST ~{R}"
    );
    assert_eq!(fp("${NET_NAME(9)} ${mpn}"), "${NET_NAME(9)} ${mpn}");
    assert_eq!(fp("${LAYER} ${Lot}"), "back B-7");
    let gr = |s: &str| {
        let b = board(&format!(
            r#"(gr_text "{s}" (at 0 0) (layer "F.SilkS") (effects (font (size 1 1))))"#
        ));
        text(&b.objects[0]).to_owned()
    };
    assert_eq!(gr("${LAYER} r${REVISION}"), "F.Silkscreen r2Amp");
    assert_eq!(gr("[${COMPANY}${COMMENT3}${}]"), "[third]");
    assert_eq!(gr("${REFERENCE} ${Loop}"), "${REFERENCE} ${Loop}");
    assert_eq!(gr(r"\\${TITLE} ${TITLE"), "${TITLE} ${TITLE");
    assert_eq!(gr("{lt}{brace}{none}~{slash}{tab}"), "<{{none}~{slash}\t");
}

#[test]
fn boxes_wrap_align_and_keep_their_border() {
    let item = |end: &str, justify: &str| {
        let b = board(&format!(
            r#"(gr_text_box "one two  three_{{4}} " (start 100 100) (end {end}) (layer "F.SilkS")
                (effects (font (size 1 1) (thickness 0.15)) (justify {justify})) (border yes)
                (stroke (width 0.1) (type solid)))"#
        ));
        assert!(b.warnings.is_empty());
        let o = &b.objects[0];
        let border = |s: &&Shape| matches!(s, Shape::Stroke(_, _, 100_000));
        assert_eq!(o.shapes.iter().filter(border).count(), 4);
        (text(o).to_owned(), strokes(o)[0])
    };
    let (text, first) = item("105 110", "right bottom");
    assert_eq!(text, "one\ntwo\n\nthree_{4}");
    assert!((first[0] - 1.8156).abs() < 1e-4 && (first[1] - 4.24).abs() < 1e-4);
    let (_, first) = item("106 110", "left top");
    assert!((first[0] - 1.2796).abs() < 1e-4 && (first[1] - 1.8398).abs() < 1e-4);
    // A quarter turn in a rectangle stored as it lies on the board.
    let b = board(
        r#"(gr_text_box "I" (start 100 110) (end 103 100) (angle 90) (layer "F.SilkS")
            (margins 0 0 0 0) (effects (font (size 1 1)) (justify left top)))"#,
    );
    assert!(matches!(
        b.objects[0].shapes[..],
        [Shape::Text {
            at: [100_000_000, 110_000_000],
            ..
        }]
    ));
}

#[test]
fn stored_outlines_replace_strokes_only_while_they_match() {
    let item = |cached: &str| {
        board(&format!(
            r#"(gr_text "O K" (at 100 100) (layer "F.SilkS")
                (effects (font (face "Lato") (size 1 1) (thickness 0.15)))
                (render_cache "{cached}" 0 (polygon
                    (pts (xy 0 0) (xy 4 0) (xy 4 4) (xy 0 4))
                    (pts (xy 3 1) (xy 1 1) (xy 1 3) (xy 3 3)))
                  (polygon (pts (xy 9 9) (xy 9 9) (xy 9 9)))))"#
        ))
    };
    let b = item("O K");
    assert!(b.warnings.is_empty());
    let o = &b.objects[0];
    assert_eq!((o.kind, o.shapes.len()), (Kind::Text, 2));
    assert_eq!(text(o), "O K");
    assert!(strokes(o).is_empty());
    let Shape::Polygon(p) = &o.shapes[0] else {
        panic!()
    };
    assert_eq!(outline::area(p).abs(), 2 * (16 - 4) * 1_000_000_000_000);
    let b = item("old");
    assert_eq!(b.objects[0].shapes.len(), 1);
    assert!(!strokes(&b.objects[0]).is_empty());
    assert_eq!(b.warnings.len(), 1);
}

#[test]
fn knockout_leaves_the_glyph_open() {
    let b = board(
        r#"(gr_text "O" (at 100 100) (layer "F.SilkS" knockout)
            (effects (font (size 9 9) (thickness 1))))"#,
    );
    assert!(b.warnings.is_empty());
    let o = &b.objects[0];
    let mut areas: Vec<_> = o
        .shapes
        .iter()
        .filter_map(|s| match s {
            Shape::Polygon(p) => Some(outline::area(p).abs() as f64 / 2e12),
            _ => None,
        })
        .collect();
    areas.sort_by(|a, b| b.total_cmp(a));
    // The plate around the letter and the island inside it, as in KiCad.
    assert_eq!(areas.len(), 2);
    let expected = [47.976, 34.862];
    for (a, b) in areas.iter().zip(expected) {
        assert!((a - b).abs() < 0.03, "{} {}", a, b);
    }
    assert!(strokes(o).is_empty());
}
