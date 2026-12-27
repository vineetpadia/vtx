//! Openings, annular rings and line patterns. The expected numbers are
//! those of KiCad's own plots of equivalent boards.
use super::super::{Display, Object};
use super::*;

const LAYERS: &str = r#"(layers (0 "F.Cu" signal) (4 "In1.Cu" signal) (2 "B.Cu" signal)
    (1 "F.Mask" user) (3 "B.Mask" user) (13 "F.Paste" user) (17 "Dwgs.User" user))"#;

fn board(setup: &str, items: &str) -> Board {
    let text = format!("(kicad_pcb (version 20241229) {LAYERS} (setup {setup}) {items})");
    parse(text.as_bytes(), &AtomicBool::new(false)).unwrap()
}
fn pad(setup: &str, footprint: &str, pad: &str) -> Board {
    let item = format!(r#"(footprint "p" (layer "F.Cu") (at 0 0) {footprint} (pad "1" {pad}))"#);
    let b = board(setup, &item);
    assert!(b.warnings.is_empty(), "{:?}", b.warnings);
    assert_eq!(b.objects.iter().filter(|o| !o.secondary).count(), 1);
    b
}
fn on<'a>(b: &'a Board, layer: &str) -> &'a [Shape] {
    let id = b.layers.iter().position(|l| l == layer).unwrap();
    let mut found = b.objects.iter().filter(|o| o.layers.contains(&id));
    let shapes = found.next().map_or(&[][..], |o| &o.shapes);
    assert!(found.next().is_none());
    shapes
}
fn rect(shapes: &[Shape]) -> (Pt, i64) {
    match shapes {
        [Shape::Rect { size, radius, .. }] => (*size, *radius),
        other => panic!("not one rectangle: {:?}", other),
    }
}
fn extent(shapes: &[Shape]) -> [i64; 4] {
    let mut b = [i64::MAX, i64::MAX, i64::MIN, i64::MIN];
    let mut add = |p: Pt, r: i64| {
        for j in 0..2 {
            b[j] = b[j].min(p[j] - r);
            b[j + 2] = b[j + 2].max(p[j] + r);
        }
    };
    for shape in shapes {
        match shape {
            Shape::Polygon(p) => p.iter().for_each(|&p| add(p, 0)),
            Shape::Stroke(a, b, w) => [a, b].iter().for_each(|&&p| add(p, w / 2)),
            other => panic!("unexpected {:?}", other),
        }
    }
    b
}

const SMD: &str = r#"(layers "F.Cu" "F.Mask" "F.Paste")"#;

#[test]
fn clearances_come_from_pad_then_footprint_then_board() {
    let rects = |b: &Board| ["F.Cu", "F.Mask", "F.Paste"].map(|l| rect(on(b, l)));
    let shape = format!("smd rect (at 0 0) (size 1.6 1) {SMD}");
    let plain = pad("(pad_to_mask_clearance 0)", "", &shape);
    assert_eq!(plain.objects.len(), 1);

    let setup = "(pad_to_mask_clearance .05) (pad_to_paste_clearance -.03) \
        (pad_to_paste_clearance_ratio -.05)";
    let b = pad(setup, "", &shape);
    assert_eq!(b.objects.len(), 3);
    assert_eq!(b.objects[0].layers, [0]);
    let contact = b.objects[0].contact.as_ref().unwrap();
    assert!(b.objects[1..]
        .iter()
        .all(|o| std::sync::Arc::ptr_eq(o.contact.as_ref().unwrap(), contact)));
    assert_eq!(
        rects(&b),
        [
            ([1_600_000, 1_000_000], 0),
            ([1_700_000, 1_100_000], 50_000), // growing rounds the corners
            ([1_380_000, 840_000], 0),
        ]
    );
    // Overrides are separate: the absolute paste margin of the footprint
    // combines with the ratio of the pad, and zero is a value.
    let b = pad(
        setup,
        "(solder_mask_margin .2) (solder_paste_margin -.1)",
        &format!("{shape} (solder_mask_margin 0) (solder_paste_margin_ratio .1)"),
    );
    assert_eq!(
        rects(&b)[1..],
        [
            ([1_600_000, 1_000_000], 0),
            ([1_720_000, 1_000_000], 60_000)
        ]
    );
}

#[test]
fn openings_without_copper_keep_their_size_and_can_vanish_otherwise() {
    let margins = "(solder_mask_margin .1) (solder_paste_margin_ratio -1)";
    let b = pad(
        "",
        margins,
        r#"smd rect (at 0 0) (size 1.2 1) (layers "F.Mask" "F.Paste")"#,
    );
    assert_eq!(b.objects.len(), 1);
    assert_eq!(rect(&b.objects[0].shapes).0, [1_200_000, 1_000_000]);
    let b = pad(
        "",
        margins,
        &format!("smd oval (at 0 0) (size 1.2 1) {SMD}"),
    );
    assert_eq!(b.objects.len(), 2);
    assert!(on(&b, "F.Paste").is_empty());
    assert!(matches!(
        on(&b, "F.Mask"),
        [Shape::Stroke([-100_000, 0], [100_000, 0], 1_200_000)]
    ));
}

#[test]
fn opening_shapes_follow_kicads_plots() {
    let paste = |shape: &str, margin: &str| {
        let b = pad(
            "",
            "",
            &format!("smd {shape} {SMD} (solder_mask_margin 0) {margin}"),
        );
        on(&b, "F.Paste").to_vec()
    };
    let round = "roundrect (at 0 0) (size 1.6 1) (roundrect_rratio .25)";
    // A plain clearance offsets the corner radius, a ratio scales it.
    assert_eq!(rect(&paste(round, "(solder_paste_margin .15)")).1, 400_000);
    assert_eq!(rect(&paste(round, "(solder_paste_margin -.12)")).1, 130_000);
    assert_eq!(rect(&paste(round, "(solder_paste_margin -.27)")).1, 0);
    assert_eq!(
        rect(&paste(round, "(solder_paste_margin_ratio -.15)")).1,
        175_000
    );

    let chamfer = format!("{round} (chamfer_ratio .25) (chamfer top_left)");
    let [Shape::Polygon(p)] = &paste(&chamfer, "(solder_paste_margin -.12)")[..] else {
        panic!()
    };
    assert_eq!(p[0], [-680_000, -190_000]);
    assert_eq!(p[1], [-490_000, -380_000]);

    let taper = "trapezoid (at 0 0) (size 1.4 1.2) (rect_delta .5 0)";
    let [Shape::Polygon(p)] = &paste(taper, "(solder_paste_margin -.1)")[..] else {
        panic!()
    };
    let mut p = p.clone();
    p.sort_unstable();
    let near = |a: Pt, b: Pt| (0..2).all(|j| (a[j] - b[j]).abs() < 100);
    assert!(near(p[0], [-600_000, -708_100]) && near(p[3], [600_000, 279_500]));
    let grown = extent(&paste(taper, "(solder_paste_margin .15)"));
    assert!(near([grown[0], grown[2]], [-850_000, 850_000]));
    assert!((grown[3] - 1_000_000).abs() < 3000 && grown[1] == -grown[3]);
}

#[test]
fn custom_pads_shrink_as_one_outline() {
    // Two abutting halves: shrinking each would leave a slit between them.
    let halves = "smd custom (at 0 0) (size .2 .2) (options (anchor circle)) (primitives
        (gr_poly (pts (xy -1 -1) (xy 0 -1) (xy 0 1) (xy -1 1)) (width 0) (fill yes))
        (gr_poly (pts (xy 0 1) (xy 1 1) (xy 1 -1) (xy 0 -1)) (width 0) (fill yes)))";
    let b = pad("", "(solder_paste_margin -.1)", &format!("{halves} {SMD}"));
    let paste = on(&b, "F.Paste");
    assert!(matches!(paste, [Shape::Polygon(_)]));
    assert_eq!(extent(paste), [-900_000, -900_000, 900_000, 900_000]);
    assert_eq!(on(&b, "F.Mask").len(), 3);

    // The hole of a ring survives as a doubled bridge.
    let ring = "smd custom (at 0 0) (size .1 .1) (options (anchor circle)) (primitives
        (gr_circle (center 0 0) (end 1 0) (width .4) (fill none)))";
    let b = pad("", "(solder_paste_margin -.1)", &format!("{ring} {SMD}"));
    let [Shape::Polygon(p)] = on(&b, "F.Paste") else {
        panic!()
    };
    let mut twice = p.windows(2).filter(|e| e[0][1] == e[1][1]).count();
    twice -= p.windows(2).filter(|e| e[0] == e[1]).count();
    assert!(twice >= 2);
    let area: i128 = (0..p.len())
        .map(|i| geometry::cross([0, 0], p[i], p[(i + 1) % p.len()]))
        .sum();
    let expected = 2. * std::f64::consts::PI * (1.1_f64.powi(2) - 0.9_f64.powi(2)) * 1e12;
    assert!((area.abs() as f64 / expected - 1.).abs() < 0.01);
}

#[test]
fn vias_open_the_mask_only_where_the_file_says_so() {
    let sides = |setup: &str, via: &str| {
        let item =
            format!(r#"(via (at 1 2) (size .8) (drill .3) (layers "F.Cu" "B.Cu") {via} (net 0))"#);
        let b = board(setup, &item);
        assert_eq!(b.objects[0].layers, [0, 1, 2]);
        assert_eq!(b.objects.iter().filter(|o| !o.secondary).count(), 1);
        let open = |l| on(&b, l).len() == 1;
        [open("F.Mask"), open("B.Mask")]
    };
    assert_eq!(sides("", ""), [false; 2]);
    assert_eq!(sides("(tenting front back)", ""), [false; 2]);
    assert_eq!(sides("(tenting none)", ""), [true; 2]);
    assert_eq!(sides("(tenting (front no) (back yes))", ""), [true, false]);
    assert_eq!(sides("(tenting none)", "(tenting front back)"), [false; 2]);
    assert_eq!(sides("", "(tenting (front no) (back none))"), [true, false]);
    assert_eq!(
        sides("(tenting front)", "(tenting (front none) (back none))"),
        [false, true]
    );
    assert_eq!(sides("(pcbplotparams (viasonmask true))", ""), [true; 2]);
    let b = board(
        "(pad_to_mask_clearance .05) (tenting none)",
        r#"(via blind (at 1 2) (size .8) (drill .3) (layers "In1.Cu" "B.Cu"))"#,
    );
    assert!(on(&b, "F.Mask").is_empty());
    assert!(matches!(on(&b, "B.Mask"), [Shape::Stroke(_, _, 900_000)]));
}

#[test]
fn copper_artwork_opens_the_mask_by_its_own_or_the_boards_clearance() {
    let line = |margin: &str, layers: &str| {
        let item = format!("(gr_line (start 0 0) (end 1 0) (width .2) (layers {layers}) {margin})");
        board("(pad_to_mask_clearance .05)", &item)
    };
    let width = |b: &Board| match on(b, "F.Mask") {
        [Shape::Stroke(_, _, w)] => *w,
        _ => 0,
    };
    let both = r#""F.Cu" "F.Mask""#;
    assert_eq!(width(&line("", both)), 300_000);
    assert_eq!(width(&line("(solder_mask_margin 0)", both)), 200_000);
    assert_eq!(width(&line("(solder_mask_margin -.05)", both)), 100_000);
    assert_eq!(width(&line("(solder_mask_margin -.1)", both)), 0);
    assert_eq!(
        width(&line("(solder_mask_margin .1)", "\"F.Mask\"")),
        200_000
    );
}

const UNUSED: &str = "(remove_unused_layers yes)";
const ENDS: &str = "(keep_end_layers yes) (zone_layer_connections)";
fn bare(options: &str, others: &str) -> Vec<usize> {
    let b = board(
        "",
        &format!(
            r#"(net 1 "A") (via (at 0 0) (size .8) (drill .3) (layers "F.Cu" "B.Cu") {options} (net 1)) {others}"#
        ),
    );
    assert_eq!(b.objects[0].layers, [0, 1, 2]);
    b.objects[0].bare().to_vec()
}

#[test]
fn unused_rings_go_unless_something_reaches_the_hole() {
    let used = format!("{UNUSED} {ENDS}");
    let track = |y: f64, layer: &str| {
        format!(r#"(segment (start -1 {y}) (end 1 {y}) (width .2) (layer "{layer}") (net 1))"#)
    };
    assert!(bare("", "").is_empty());
    assert_eq!(bare(&used, ""), [1]);
    assert_eq!(bare(&used, &track(0., "B.Cu")), [1]);
    assert!(bare(&used, &track(0.249, "In1.Cu")).is_empty());
    // Copper that only overlaps the ring does not count.
    assert_eq!(bare(&used, &track(0.251, "In1.Cu")), [1]);
    let arc = r#"(arc (start -1 1) (mid 0 .249) (end 1 1) (width .2) (layer "In1.Cu") (net 1))"#;
    assert!(bare(&used, arc).is_empty());
    assert_eq!(bare(&used, &arc.replace(".249", ".251")), [1]);
    assert_eq!(
        bare(&format!("{UNUSED} (zone_layer_connections \"F.Cu\")"), ""),
        [1, 2]
    );
    let all = format!("{UNUSED} (zone_layer_connections)");
    assert_eq!(bare(&all, &track(0., "F.Cu")), [1, 2]);
    // The second option implies the first.
    assert_eq!(bare(&format!("(remove_unused_layers no) {ENDS}"), ""), [1]);
    // Other vias connect with their ring, or with the hole if that may go too.
    let via = |x: f64, options: &str| {
        format!(r#"(via (at {x} 0) (size .8) (drill .3) (layers "F.Cu" "B.Cu") {options} (net 1))"#)
    };
    assert!(bare(&used, &via(0.5, "")).is_empty());
    assert_eq!(bare(&used, &via(0.5, &used)), [1]);
    let drawing = r#"(gr_line (start 0 0) (end 1 0) (width .2) (layer "In1.Cu") (net 1))"#;
    assert_eq!(bare(&used, drawing), [1]);
}

#[test]
fn pads_drop_rings_by_the_shape_of_their_neighbours() {
    let of = |x: f64, shape: &str| {
        let b = board(
            "",
            &format!(
                r#"(footprint "a" (layer "F.Cu") (at 0 0)
                (pad "1" thru_hole oval (at 0 0) (size 1.6 1) (drill oval 1 .4) (layers "*.Cu" "*.Mask") {UNUSED} {ENDS}))
                (footprint "b" (layer "F.Cu") (at {x} 0 90)
                (pad "1" thru_hole {shape} (at 0 0 90) (size 1 1) (drill .2) (layers "*.Cu")))"#
            ),
        );
        b.objects[0].bare().to_vec()
    };
    for shape in ["rect", "circle", "trapezoid"] {
        assert!(of(0.99, shape).is_empty());
        assert_eq!(of(1.01, shape), [1]);
    }
}

#[test]
fn rings_inside_zones_stay_if_their_connections_were_not_stored() {
    let zone = r#"(zone (net 1) (net_name "A") (layer "In1.Cu") (min_thickness .2) (filled_areas_thickness no)
        (filled_polygon (layer "In1.Cu") (pts (xy -2 -2) (xy 2 -2) (xy 2 2) (xy -2 2))))"#;
    assert!(bare(UNUSED, zone).iter().eq(&[0, 2]));
    assert_eq!(
        bare(
            UNUSED,
            &zone.replace("(net 1) (net_name \"A\")", "(net 2) (net_name \"B\")")
        ),
        [0, 1, 2]
    );
    assert_eq!(bare(&format!("{UNUSED} {ENDS}"), zone), [1]);
}

#[test]
fn layers_without_a_ring_show_only_the_hole() {
    let b = board(
        "",
        &format!(
            r#"(via (at 0 0) (size .8) (drill .3) (layers "F.Cu" "B.Cu") {UNUSED} {ENDS})
            (footprint "m" (layer "F.Cu") (at 5 0) (pad "" np_thru_hole circle (at 0 0) (size 3 3) (drill 3) (layers "*.Cu" "*.Mask")))"#
        ),
    );
    let mut d = Display {
        center: [0.; 2],
        scale: 10.,
        flip: false,
        visible: vec![true; b.layers.len()],
        active: 1,
        dim: false,
        opacity: 1.,
        kinds: [true; 7],
        selected: None,
        highlight: None,
        marks: None,
        grid: 0.,
    };
    let (via, hole): (&Object, &Object) = (&b.objects[0], &b.objects[1]);
    assert!(via.plated() && !hole.plated());
    assert_eq!(hole.bare(), [0, 1, 2]);
    // The ring is that of a visible layer that has one.
    assert_eq!(d.layer(via), Some(0));
    d.visible = b.layers.iter().map(|l| l == "In1.Cu").collect();
    assert_eq!((d.layer(via), d.layer(hole)), (Some(1), Some(1)));
    let index = super::super::Index::build(&b, &AtomicBool::new(false)).unwrap();
    let pick = |d: &Display, p| (index.pick(&b, d, p, 0), index.probe(&b, d, p, 0));
    assert_eq!(pick(&d, [300_000, 0]), (None, None));
    assert_eq!(pick(&d, [0, 0]), (None, Some(0)));
    assert_eq!(pick(&d, [5_000_000, 1_000_000]), (None, Some(1)));
    d.visible.fill(true);
    assert_eq!(pick(&d, [300_000, 0]), (Some(0), Some(0)));
}

fn marks(item: &str) -> Vec<Shape> {
    let plot = "(pcbplotparams (dashed_line_dash_ratio 12) (dashed_line_gap_ratio 3))";
    let b = board(plot, item);
    assert!(b.warnings.is_empty(), "{:?}", b.warnings);
    b.objects[0].shapes.clone()
}

#[test]
fn dashes_are_measured_between_round_ends() {
    let line = |style: &str| {
        marks(&format!(
            r#"(gr_line (start 0 0) (end 9 0) (stroke (width .1) (type {style})) (layer "Dwgs.User"))"#
        ))
        .iter()
        .map(|s| match s {
            Shape::Stroke([a, 0], [b, 0], 100_000) => [*a, *b],
            other => panic!("{:?}", other),
        })
        .collect::<Vec<_>>()
    };
    let dash = line("dash");
    assert_eq!(dash[..2], [[0, 1_100_000], [1_500_000, 2_600_000]]);
    assert_eq!(dash.last(), Some(&[9_000_000, 9_000_000]));
    assert_eq!(line("dot")[1], [420_000, 440_000]);
    assert_eq!(
        line("dash_dot")[1..3],
        [[1_500_000, 1_520_000], [1_920_000, 3_020_000]]
    );
    assert_eq!(line("dash_dot_dot")[3], [2_340_000, 3_440_000]);
    assert_eq!(line("default"), [[0, 9_000_000]]);
}

#[test]
fn sides_restart_the_dashes_but_circles_do_not() {
    let style = r#"(stroke (width .1) (type dash)) (layer "Dwgs.User")"#;
    let rect = marks(&format!("(gr_rect (start 0 0) (end 8 6) {style})"));
    assert!(rect
        .iter()
        .any(|s| matches!(s, Shape::Stroke([8_000_000, 0], [8_000_000, 1_100_000], _))));
    let circle = marks(&format!("(gr_circle (center 4 4) (end 8 4) {style})"));
    assert_eq!(circle.len(), 17 + 1); // one dash crosses the seam of the arcs
    let Shape::Arc(a, _, b, _) = circle[1] else {
        panic!()
    };
    assert!(a[1] - 5_465_000 < 1000 && b[0] - 7_184_000 < 1000);
    // Arcs run in the direction of growing angles whichever way they are stored.
    for ends in [
        "(start 0 0) (mid 4 1.5) (end 8 0)",
        "(start 8 0) (mid 4 1.5) (end 0 0)",
    ] {
        let arc = marks(&format!("(gr_arc {ends} {style})"));
        assert!(matches!(arc[0], Shape::Arc([8_000_000, 0], ..)));
        assert_eq!(arc.len(), 6);
    }
}

#[test]
fn patterns_are_bounded() {
    let b = board(
        "",
        r#"(gr_line (start 0 0) (end 900000 0) (stroke (width .000001) (type dot)) (layer "Dwgs.User"))
        (gr_rect (start 0 0) (end 900000 9) (stroke (width .000001)) (fill cross_hatch) (layer "Dwgs.User"))"#,
    );
    assert_eq!(b.warnings.len(), 2);
    assert_eq!(b.objects.len(), 2);
    assert!(b.objects.iter().all(|o| o.shapes.len() < 10));
}

#[test]
fn hatches_lie_on_the_board_grid() {
    let hatch = |fill: &str| {
        marks(&format!(
            r#"(gr_rect (start 10 10) (end 18 16) (stroke (width .1)) (fill {fill}) (layer "Dwgs.User"))"#
        ))
    };
    let diagonal = |s: &Shape, slope: i64| match *s {
        Shape::Stroke([a, b], [c, d], 100_000) if a != c && b != d => {
            assert_eq!(a + slope * b, c + slope * d);
            Some(a + slope * b)
        }
        _ => None,
    };
    for (fill, slope) in [("hatch", 1), ("reverse_hatch", -1)] {
        let lines: Vec<_> = hatch(fill)
            .iter()
            .filter_map(|s| diagonal(s, slope))
            .collect();
        assert_eq!(lines.len(), 13);
        assert!(lines.iter().all(|c| c % 1_000_000 == 0));
    }
    assert_eq!(hatch("cross_hatch").len(), 10 + 10 + 4);
}

#[test]
fn collinear_arcs_are_lines_or_full_circles() {
    let arc = |points: &str| {
        let b = board(
            "",
            &format!("(gr_arc {points} (width .1) (layer \"Dwgs.User\"))"),
        );
        assert!(b.warnings.is_empty());
        b.objects[0].shapes.clone()
    };
    assert!(matches!(
        arc("(start 0 0) (mid 1 0) (end 2 0)")[..],
        [Shape::Stroke([0, 0], [2_000_000, 0], _)]
    ));
    assert!(matches!(
        arc("(start 0 0) (mid 2 0) (end 0 0)")[..],
        [
            Shape::Arc([0, 0], [1_000_000, 1_000_000], [2_000_000, 0], _),
            Shape::Arc([2_000_000, 0], [1_000_000, -1_000_000], [0, 0], _)
        ]
    ));
}

#[test]
fn polygons_without_area_are_not_reported_as_missing_copper() {
    let points = "(pts (xy 1 2) (xy 1 2.1) (xy 1 2.3))";
    let b = board(
        "",
        &format!(
            r#"(gr_poly {points} (stroke (width 0)) (fill yes) (layer "F.Cu"))
        (zone (layer "F.Cu") (filled_areas_thickness no) (filled_polygon (layer "F.Cu") {points})
            (filled_polygon (layer "F.Cu") (pts (xy 0 0) (xy 1 0) (xy 0 1))))"#
        ),
    );
    assert!(b.warnings.is_empty());
    assert!(matches!(
        b.objects[0].shapes[..],
        [Shape::Stroke(
            [1_000_000, 2_000_000],
            [1_000_000, 2_300_000],
            1
        )]
    ));
    assert_eq!(b.objects[1].shapes.len(), 1);
    let g = super::super::Geometry::build(&b, &AtomicBool::new(false)).unwrap();
    assert!(g.warnings().is_empty());
}

#[test]
fn older_zone_contours_get_their_pen() {
    let strokes = |version: &str, option: &str| {
        let text = format!(
            r#"(kicad_pcb (version {version}) {LAYERS} (zone (layer "F.Cu") (min_thickness .4) {option}
            (filled_polygon (layer "F.Cu") (pts (xy 0 0) (xy 5 0) (xy 0 5)))))"#
        );
        let b = parse(text.as_bytes(), &AtomicBool::new(false)).unwrap();
        assert!(b.warnings.is_empty());
        let shapes = &b.objects[0].shapes;
        shapes
            .iter()
            .filter(|s| matches!(s, Shape::Stroke(_, _, 400_000)))
            .count()
    };
    assert_eq!(strokes("20211014", ""), 3);
    assert_eq!(strokes("20241229", "(filled_areas_thickness no)"), 0);
    assert_eq!(strokes("20260206", ""), 0);
}

#[test]
fn dimension_lines_stop_at_the_label() {
    let b = board(
        "",
        r#"(dimension (type aligned) (layer "Dwgs.User") (pts (xy 0 0) (xy 20 0)) (height -4)
        (style (thickness .1) (arrow_length 1.27) (text_position_mode 1) (arrow_direction inward) (extension_offset .5))
        (gr_text "20.00" (at 10 -4 0) (layer "Dwgs.User") (effects (font (size 1 1) (thickness .15)))))"#,
    );
    let s = &b.objects[0].shapes;
    let (Shape::Stroke(a, b, _), Shape::Stroke(c, d, _)) = (&s[0], &s[1]) else {
        panic!()
    };
    assert_eq!((*a, *d), ([0, -4_000_000], [20_000_000, -4_000_000]));
    assert!(b[0] > 6_000_000 && b[0] < 8_000_000 && c[0] == 20_000_000 - b[0]);
    // The tail of an inward arrow is outside of the measured span.
    assert!(s.iter().any(|s| matches!(
        s,
        Shape::Stroke([0, -4_000_000], [-2_540_000, -4_000_000], _)
    )));
}

#[test]
fn tables_draw_separators_around_merged_cells() {
    let b = board(
        "",
        r#"(table (column_count 2) (layer "Dwgs.User")
        (border (external no) (header yes) (stroke (width .15) (type solid)))
        (separators (rows yes) (cols yes) (stroke (width .1) (type solid)))
        (cells (table_cell "a" (start 0 0) (end 5 2) (span 1 1) (layer "Dwgs.User"))
            (table_cell "b" (start 5 0) (end 9 2) (span 1 1) (layer "Dwgs.User"))
            (table_cell "c" (start 0 2) (end 9 4) (span 2 1) (layer "Dwgs.User"))
            (table_cell "" (start 5 2) (end 9 4) (span 0 0) (layer "Dwgs.User"))
            (table_cell "d" (start 0 4) (end 5 6) (span 1 1) (layer "Dwgs.User"))
            (table_cell "e" (start 5 4) (end 9 6) (span 1 1) (layer "Dwgs.User"))))"#,
    );
    let texts = b.objects.iter().filter(|o| o.kind == Kind::Text).count();
    assert_eq!(texts, 5);
    let lines: Vec<_> = b
        .objects
        .iter()
        .filter(|o| o.kind == Kind::Graphic)
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!((lines[0].width, lines[0].shapes.len()), (150_000, 3));
    assert_eq!((lines[1].width, lines[1].shapes.len()), (100_000, 2));
}
