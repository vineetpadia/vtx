use super::*;

fn read(s: &str) -> Board {
    parse(s.as_bytes(), &AtomicBool::new(false)).unwrap()
}

#[test]
fn exact_decimal_nm_and_sparse_legacy_codes() {
    let b = read(
        r#"(kicad_pcb (version 20211014)
        (segment (start -1.000001 +.000001) (end 2012.999999 0.0000019) (width .003) (layer "F.Cu") (net 900000001))
        (arc (start 1 0) (mid 0 -1) (end -1 0) (width .2) (layer "B.Cu") (net 7))
        (net 0 "") (net 7 "VCC") (net 900000001 "A (B)")
        (layers (0 "F.Cu" signal "top") (31 "B.Cu" signal)))"#,
    );
    assert_eq!(b.version, 20211014);
    assert_eq!(b.nets, ["", "VCC", "A (B)"]);
    assert_eq!(b.objects[0].net, 2);
    assert!(matches!(
        b.objects[0].shapes[0],
        Shape::Stroke([-1_000_001, 1], [2_012_999_999, 1], 3000)
    ));
    assert!(matches!(
        b.objects[1].shapes[0],
        Shape::Arc([1_000_000, 0], [0, -1_000_000], [-1_000_000, 0], 200_000)
    ));
    assert!(b.warnings.is_empty());
}

#[test]
fn physical_stack_blind_via_and_named_numeric_net() {
    let b = read(
        r#"(kicad_pcb (version 20260206)
        (layers (0 "F.Cu" signal) (2 "B.Cu" signal) (4 "In1.Cu" signal) (6 "In2.Cu" signal) (1 "F.Mask" user))
        (via blind (at 1 2) (size .7) (drill .3) (layers "B.Cu" "In1.Cu") (net "0"))
        (via micro (at 2 3) (size .4) (drill .1) (layers "F.Cu" "In1.Cu") (net "0"))
        (via (at 3 4) (size .55) (drill .22) (layers "F.Cu" "B.Cu") (net "")))"#,
    );
    assert_eq!(b.layers, ["F.Cu", "In1.Cu", "In2.Cu", "B.Cu", "F.Mask"]);
    assert_eq!(b.nets, ["", "0"]);
    assert_eq!(b.objects[0].layers, [1, 2, 3]);
    assert_eq!(b.objects[1].layers, [0, 1]);
    assert_eq!(b.objects[2].layers, [0, 1, 2, 3]);
    assert_eq!(b.objects[2].net, 0);
    assert_eq!(
        b.objects[0].drill,
        Some(([1_000_000, 2_000_000], [1_000_000, 2_000_000], 300_000))
    );
    assert!(b.warnings.is_empty());
}

#[test]
fn backside_footprint_rotates_positions_not_pad_or_text_angles() {
    let b = read(
        r#"(kicad_pcb (version 20240108)
        (layers (0 "F.Cu" signal) (1 "In1.Cu" signal) (31 "B.Cu" signal) (38 "B.Mask" user) (39 "F.Mask" user) (36 "B.SilkS" user))
        (footprint "R" (layer "B.Cu") (at 10 20 90)
            (property "Reference" "R42" (at 1 2 30) (layer "B.SilkS") (effects (font (size 1 .8)) (justify mirror)))
            (property "Value" "12kΩ" (at 2 1) (layer "B.SilkS") (hide yes))
            (fp_arc (start 0 1) (mid 1 0) (end 0 -1) (stroke (width .1) (type solid)) (layer "B.SilkS"))
            (pad "D1" thru_hole roundrect (at 2 3 -90) (size 2 4) (roundrect_rratio .2)
                (drill oval .5 1.5 (offset .25 0)) (layers "*.Cu" "B.Cu" "*.Mask") (net 4 "GND"))))"#,
    );
    let c = &b.components[0];
    assert_eq!((&*c.reference, &*c.value, c.layer), ("R42", "12kΩ", 2));
    assert_eq!(b.objects.len(), 3);
    assert!(b.objects.iter().all(|o| o.component == Some(0)));
    assert!(
        matches!(&b.objects[0].shapes[0], Shape::Text {at:[12_000_000,19_000_000],size:[800_000,1_000_000],angle:30.,mirror:true,text,..} if text=="R42")
    );
    assert!(matches!(
        b.objects[1].shapes[0],
        Shape::Arc(
            [11_000_000, 20_000_000],
            [10_000_000, 19_000_000],
            [9_000_000, 20_000_000],
            100_000
        )
    ));
    let pad = &b.objects[2];
    assert_eq!(pad.layers, [0, 1, 2, 3, 4]);
    assert_eq!(pad.number(), "D1");
    assert_eq!(b.nets[pad.net], "GND");
    assert_eq!(
        pad.drill,
        Some(([13_500_000, 18_000_000], [12_500_000, 18_000_000], 500_000))
    );
    assert!(matches!(
        pad.shapes[0],
        Shape::Rect {
            center: [13_000_000, 18_250_000],
            size: [2_000_000, 4_000_000],
            angle: -90.,
            radius: 400_000
        }
    ));
    assert!(b.warnings.is_empty());
}

#[test]
fn kicad_11_footprint_transform_preserves_pad_placement() {
    let b = read(
        r#"(kicad_pcb (version 20261031) (layers (0 F.Cu signal) (2 B.Cu signal))
        (footprint "usb" (layer F.Cu)
            (transform (translate 5 12) (rotate -90) (scale 1 1))
            (pad "1" smd rect (at -2.4 -2.47 270) (size .8 .4) (layers F.Cu) (net "VBUS"))))"#,
    );
    assert_eq!(b.components[0].at, [5_000_000, 12_000_000]);
    assert_eq!(b.components[0].angle, -90.);
    assert!(matches!(
        b.objects[0].shapes[0],
        Shape::Rect {
            center: [7_470_000, 9_600_000],
            angle: 270.,
            ..
        }
    ));
    assert!(b.warnings.is_empty());
}

#[test]
fn unsupported_transform_is_not_drawn_at_the_wrong_location() {
    let b = read(
        r#"(kicad_pcb (layers (0 F.Cu signal) (2 B.Cu signal))
        (footprint "scaled" (layer F.Cu) (transform (translate 5 12) (scale 2 1)))
        (footprint "broken" (layer F.Cu) (transform (translate 1 2) (rotate bad))))"#,
    );
    assert!(b.components.is_empty());
    assert!(b.warnings.iter().any(|w| w.contains("non-unit scale")));
    assert!(b.warnings.iter().any(|w| w.contains("malformed footprint")));
}

#[test]
fn legacy_fields_custom_anchor_primitives_and_npth() {
    let b = read(
        r#"(kicad_pcb (version 20221018)
        (layers (0 F.Cu signal) (1 In1.Cu signal) (31 B.Cu signal) (37 F.SilkS user))
        (footprint "pkg" (at 10 20 -90) (layer F.Cu)
            (fp_text reference locked "J7" (at 1 1) (layer F.SilkS) hide)
            (fp_text value "abc" (at 2 1) (layer F.SilkS) (effects hide))
            (fp_text user "${REFERENCE} = ${VALUE}" (at 1 2 180 unlocked) (layer F.SilkS))
            (pad "1" smd custom (at 1 2 90) (size .3 .4) (layers "F&B.Cu") (options (anchor rect))
                (primitives (gr_poly (pts (xy 0 0) (xy 1 0) (xy 1 1)) (width 0) (fill yes))
                    (gr_line (start 0 0) (end 1 0) (width .2))
                    (gr_circle (center 0 0) (end 0 1) (width .1) (fill no))
                    (gr_arc (start 1 0) (mid 0 1) (end -1 0) (width .1))))
            (pad "" np_thru_hole circle (at 0 0) (size 3 3) (drill 3) (layers "*.Cu"))))"#,
    );
    assert_eq!(b.objects.len(), 3);
    assert!(matches!(&b.objects[0].shapes[0],Shape::Text{text,angle:180.,..} if text=="J7 = abc"));
    let p = &b.objects[1];
    assert_eq!(p.layers, [0, 2]);
    assert!(matches!(
        p.shapes[0],
        Shape::Rect {
            center: [8_000_000, 21_000_000],
            angle: 90.,
            ..
        }
    ));
    assert!(matches!(&p.shapes[1], Shape::Polygon(pts) if pts[2]==[9_000_000,20_000_000]));
    assert!(matches!(
        p.shapes[2],
        Shape::Stroke([8_000_000, 21_000_000], [8_000_000, 20_000_000], 200_000)
    ));
    assert!(matches!(
        p.shapes[5],
        Shape::Arc(_, [9_000_000, 21_000_000], _, 100_000)
    ));
    assert_eq!(
        b.objects[2].drill,
        Some((
            [10_000_000, 20_000_000],
            [10_000_000, 20_000_000],
            3_000_000
        ))
    );
    assert!(b.warnings.is_empty());
}

#[test]
fn zone_contours_remain_fractured_and_layer_specific() {
    let b = read(
        r#"(kicad_pcb (version 20260206) (layers (0 F.Cu signal) (2 B.Cu signal))
        (zone (layers "*.Cu") (net "GND")
            (polygon (pts (xy -1 -1) (xy 10 -1) (xy 0 10)))
            (filled_polygon (layer F.Cu) (pts (xy 0 0) (xy 5 0) (xy 1 1) (xy 1 2) (xy 2 1) (xy 1 1) (xy 5 0) (xy 0 5)))
            (filled_polygon (layer B.Cu) (pts (xy 1 0) (xy 2 0) (xy 0 2)))
            (filled_polygon (layer F.Cu) (island yes) (pts (xy 6 6) (xy 7 6) (xy 7 7))))
        (zone (layer F.Cu) (polygon (pts (xy 0 1) (xy 1 2) (xy 2 0))))
        (zone (layers "F&B.Cu") (keepout (tracks not_allowed)) (polygon (pts (xy 0 1) (xy 1 2) (xy 2 0)))))"#,
    );
    assert_eq!(b.objects.len(), 5);
    assert_eq!(b.objects[0].layers, [0]);
    assert_eq!(b.objects[1].layers, [1]);
    assert_eq!(b.objects[0].shapes.len(), 1);
    assert_eq!(b.objects[2].contour, 2);
    assert!(b.objects[2].secondary);
    assert!(
        matches!(&b.objects[0].shapes[0],Shape::Polygon(p) if p.len()==8 && p[1]==p[6] && p[2]==p[5])
    );
    assert!(b.objects[3..]
        .iter()
        .all(|z| z.shapes.iter().all(|s| matches!(s, Shape::Stroke(..)))));
    assert!(b.warnings.iter().any(|s| s.contains("outline")));
}

#[test]
fn graphics_strokes_fills_curves_and_escaped_text() {
    let b = read(
        r#"(kicad_pcb (version 20241229) (layers (25 "Edge.Cuts" user))
        # (broken "comment
        (gr_rect (start 0 0) (end 10 4) (layer "Edge.Cuts") (stroke (width .2) (type default)) (fill no))
        (gr_circle (center 1 3) (end 1 4) (layer "Edge.Cuts") (fill solid) (width 0))
        (gr_curve (pts (xy 0 0) (xy 0 1) (xy 1 1) (xy 1 0)) (layer "Edge.Cuts") (width .1))
        (gr_text "A\"β\\(\n;)" (at 2 3 90) (layer "Edge.Cuts"))
        (gr_poly (pts (xy 0 0) (arc (start 1 0) (mid 2 1) (end 1 2)) (xy 0 2)) (fill yes) (layer "Edge.Cuts")))"#,
    );
    assert_eq!(b.objects.len(), 5);
    assert_eq!(b.objects[0].shapes.len(), 4);
    assert!(matches!(
        b.objects[1].shapes[0],
        Shape::Stroke(_, _, 2_000_000)
    ));
    assert!(b.objects[2].shapes.len() > 2);
    assert!(matches!(&b.objects[3].shapes[0],Shape::Text{text,..} if text=="A\"β\\(\n;)"));
    assert!(
        matches!(&b.objects[4].shapes[0],Shape::Polygon(p) if p.contains(&[2_000_000,1_000_000]))
    );
    assert!(b.warnings.is_empty());
}

#[test]
fn layered_padstacks_and_non_orthogonal_rotation() {
    let b = read(
        r#"(kicad_pcb (version 20260206) (layers (0 F.Cu signal) (4 In1.Cu signal) (2 B.Cu signal))
        (footprint "P" (layer F.Cu) (at 3 2 45)
            (pad "1" thru_hole oval (at 1 0) (size 2 1) (drill .4) (layers "*.Cu")
                (padstack (mode front_inner_back)
                    (layer "Inner" (shape trapezoid) (size 2 2) (rect_delta .2 0))
                    (layer "B.Cu" (shape roundrect) (size 2 1) (roundrect_rratio 0) (chamfer_ratio .2) (chamfer top_left))))))"#,
    );
    assert_eq!(b.objects.len(), 3);
    let on = |id| b.objects.iter().find(|o| o.layers == [id]).unwrap();
    assert!(matches!(
        on(0).shapes[0],
        Shape::Stroke([3_207_107, 1_292_893], [4_207_107, 1_292_893], 1_000_000)
    ));
    assert!(matches!(&on(1).shapes[0],Shape::Polygon(p) if p.len()==4));
    assert!(matches!(&on(2).shapes[0],Shape::Polygon(p) if p.len()==5));
    assert!(b.warnings.is_empty());
}

#[test]
fn bom_dsn_byte_escapes_and_third_party_decimal_forms() {
    let b = read(
        "\u{feff} # header\r\n(kicad_pcb (version 20260206) (layers (0 F.Cu signal))
        (gr_text \"\\xC2\\265\\x41\" (at 1e-6 -1.2e-4) (layer F.Cu))
        (gr_text \"hidden\" (layer F.Cu) (at 0 0) (effects (hide yes))))",
    );
    assert_eq!(b.objects.len(), 1);
    assert!(matches!(&b.objects[0].shapes[0], Shape::Text {at:[1,-120],text,..} if text=="µA"));
    assert_eq!(nm("-123.4567899"), Some(-123_456_789));
    for bad in ["", ".", "-", "2.3.4", "NaN", "1e-999", "1e999", "-.1e+"] {
        assert_eq!(nm(bad), None);
    }
}

#[test]
fn malformed_contour_does_not_bridge_across_missing_vertices() {
    let b = read(
        r#"(kicad_pcb (version 20260206) (layers (0 F.Cu signal))
        (zone (layer F.Cu) (net "PWR")
            (filled_polygon (pts (xy 0 0) (xy 2 0) (xy NaN 1) (xy 0 2)))
            (filled_polygon (pts (xy 3 0) (xy 4 1) (xy 3 2)))))"#,
    );
    assert_eq!(b.objects.len(), 1);
    assert_eq!(b.objects[0].shapes.len(), 1);
    assert!(matches!(&b.objects[0].shapes[0], Shape::Polygon(p) if p[0]==[3_000_000,0]));
    assert!(b.warnings.iter().any(|s| s.contains("contour")));
}

#[test]
fn negative_one_nm_pen_keeps_filled_artwork_but_not_negative_tracks() {
    let b = read(
        r#"(kicad_pcb (version 20241229) (layers (0 F.Cu signal))
        (gr_poly (pts (xy 0 0) (xy 1 0) (xy 0 1)) (stroke (width -0.000001) (type solid)) (fill yes) (layer F.Cu))
        (segment (start 0 0) (end 1 0) (width -0.000001) (layer F.Cu))
        (future_conductor (layer F.Cu)))"#,
    );
    assert_eq!(b.objects.len(), 1);
    assert!(matches!(&b.objects[0].shapes[..], [Shape::Polygon(_)]));
    assert!(b.warnings.iter().any(|s| s.contains("segment")));
    assert!(b.warnings.iter().any(|s| s.contains("future_conductor")));
}

#[test]
fn dimension_uses_saved_label_and_extension_positions() {
    let board = read(
        r#"(kicad_pcb (version 20241229) (layers (40 Dwgs.User user))
      (dimension (type aligned) (layer Dwgs.User) (pts (xy 2 1) (xy 2 3)) (height -1)
       (style (thickness 0.15)) (gr_text "2,00 mm" (at 4 2 90) (layer Dwgs.User))))"#,
    );
    assert!(board.warnings.is_empty());
    assert_eq!(board.objects.len(), 2);
    assert!(matches!(
        board.objects[0].shapes[0],
        Shape::Stroke([3_000_000, 1_000_000], [3_000_000, 3_000_000], 150_000)
    ));
    assert!(matches!(&board.objects[1].shapes[0],Shape::Text{text,..} if text=="2,00 mm"));
}

#[test]
fn malformed_input_and_cancellation_are_bounded() {
    for bad in [
        "",
        "(footprint Foo)",
        "(kicad_pcb (segment)",
        "(kicad_pcb))",
        "(kicad_pcb (net \"bad))",
        "(kicad_pcb)(kicad_pcb)",
    ] {
        assert!(parse(bad.as_bytes(), &AtomicBool::new(false)).is_err());
    }
    let deep = format!("(kicad_pcb {}{})", "(future ".repeat(300), ")".repeat(300));
    assert!(parse(deep.as_bytes(), &AtomicBool::new(false)).is_err());
    assert!(parse(b"(kicad_pcb)", &AtomicBool::new(true)).is_err());
    assert!(parse(b"(kicad_pcb (net \"\xff\"))", &AtomicBool::new(false)).is_err());
    let b = read(
        r#"(kicad_pcb (version 20260206) (layers (0 F.Cu signal))
        (segment (start NaN 1) (width .1) (end 1 2) (layer F.Cu))
        (segment (start 9999999999999999999999 0) (width .1) (end 1 2) (layer F.Cu))
        (gr_future (payload (nested (payload)))) (image (data anything))
        (segment (start 0 1) (end 1 2) (width .1) (layer F.Cu)))"#,
    );
    assert_eq!(b.objects.len(), 1);
    assert_eq!(b.warnings.len(), 3);
    assert!(b.warnings.iter().any(|s| s.contains("gr_future")));
}

#[test]
fn models_stackup_and_embedded_files_are_located_not_decoded() {
    let source = r#"(kicad_pcb (version 20250101) (layers (0 F.Cu signal) (2 B.Cu signal))
        (setup (stackup (layer "F.Mask" (type "Top Solder Mask") (color "Black") (thickness 0.01))
            (layer "dielectric 1" (type "prepreg") (thickness 0.07) (material "a") addsublayer (thickness 0.05))))
        (footprint "R" (layer F.Cu) (at 1 2)
            (model "${KICAD9_3DMODEL_DIR}/R.step" (offset (xyz 1 -0.5 0)) (scale (xyz 1 1 1)) (rotate (xyz -90 0 45)))
            (model "old.wrl" (at (xyz 0.1 0 0)) (scale (xyz 0.3937 0.3937 0.3937)) (rotate (xyz 0 0 0)))
            (model "kicad-embed://x.step" (hide yes) (offset (xyz 0 0 0))))
        (embedded_files (file (name "x.step") (type model) (data |KLUv/SA=
            AAAA|) (checksum "0"))))"#;
    let b = read(source);
    assert_eq!(b.stackup.len(), 2);
    assert_eq!(b.stackup[1].thickness, 120_000);
    assert_eq!(b.stackup[0].color, "Black");
    let m = &b.components[0].models;
    assert_eq!(m.len(), 3);
    assert_eq!(
        (m[0].offset, m[0].rotate),
        ([1., -0.5, 0.], [-90., 0., 45.])
    );
    assert!((m[1].offset[0] - 2.54).abs() < 1e-12 && m[1].scale[0] == 0.3937);
    assert!(m[2].hidden && !m[0].hidden);
    assert_eq!(b.embedded.len(), 1);
    assert!(source[b.embedded[0].data.clone()].starts_with("KLUv/SA="));
    assert!(source[b.embedded[0].data.clone()]
        .trim_end()
        .ends_with("AAAA"));
}
