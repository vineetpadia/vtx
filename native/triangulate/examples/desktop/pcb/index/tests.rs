use super::super::Component;
use super::*;

fn item(kind: Kind, shape: Shape) -> Object {
    Object {
        uuid: None,
        contour: 0,
        kind,
        layers: vec![0],
        net: 0,
        component: None,
        contact: None,
        fill: Default::default(),
        secondary: false,
        width: 0,
        drill: None,
        shapes: vec![shape],
    }
}

fn board(objects: Vec<Object>) -> Board {
    Board {
        layers: vec!["F.Cu".into(), "B.Cu".into(), "Edge.Cuts".into()],
        nets: vec![String::new(), "GND".into(), "/MCU/USART1_TX".into()],
        objects,
        ..Default::default()
    }
}

fn part(reference: &str, value: &str) -> Component {
    Component {
        uuid: None,
        reference: reference.into(),
        value: value.into(),
        footprint: String::new(),
        angle: 0.,
        at: [500, 300],
        layer: 0,
        models: Vec::new(),
    }
}

fn display() -> Display {
    Display {
        center: [0.; 2],
        scale: 4.,
        flip: false,
        visible: vec![true; 3],
        active: 0,
        dim: false,
        opacity: 1.,
        kinds: [true; 7],
        selected: None,
        highlight: None,
        marks: None,
        grid: 0.,
    }
}

fn index(b: &Board) -> Index {
    Index::build(b, &AtomicBool::new(false)).unwrap()
}

#[test]
fn fractured_pour_with_hole_nested_island_and_doubled_bridges() {
    let mut points: Vec<Pt> = (0..=200).map(|x| [x, 0]).collect();
    points.extend([
        [200, 100],
        [160, 100],
        [160, 40],
        [40, 40],
        [40, 100],
        [90, 100],
        [90, 90],
        [110, 90],
        [110, 110],
        [90, 110],
        [90, 100],
        [40, 100],
        [40, 160],
        [160, 160],
        [160, 100],
        [200, 100],
        [200, 200],
        [0, 200],
    ]);
    for _ in 0..2 {
        let mut zone = item(Kind::Zone, Shape::Polygon(points.clone()));
        for i in 0..12 {
            let p = [300 + i * 100, 0];
            zone.shapes.push(Shape::Stroke(p, p, 8));
        }
        let b = board(vec![zone]);
        let ix = index(&b);
        let pick = |p, t| ix.pick(&b, &display(), p, t);
        assert_eq!(pick([180, 100], 0), Some(0));
        assert_eq!(pick([100, 60], 0), None);
        assert_eq!(pick([100, 100], 0), Some(0));
        assert_eq!(pick([60, 100], 19), None); // return bridge isn't a stroke
        assert_eq!(pick([60, 100], 20), Some(0));
        assert_eq!(pick([0, 50], 0), Some(0)); // implicit closing edge
        assert_eq!(pick([-3, -4], 4), None);
        assert_eq!(pick([-3, -4], 5), Some(0));
        assert_eq!(pick([1400, 0], 0), Some(0));
        points.reverse();
    }
}

#[test]
fn directed_arcs_caps_extrema_and_degenerate_fallback() {
    for (m, b, bounds) in [
        ([60, -80], [-100, 0], [-105, -105, 105, 5]),
        ([0, 100], [0, -100], [-105, -105, 105, 105]),
    ] {
        let board = board(vec![item(Kind::Track, Shape::Arc([100, 0], m, b, 10))]);
        let ix = index(&board);
        let hit = |p| ix.pick(&board, &display(), p, 0).is_some();
        assert_eq!(ix.object_bounds(0), bounds);
        assert!(hit(m) && hit(b) && hit([-105, 0]) && hit([0, -105]));
        assert!(!hit([0, 0]));
        assert_eq!(hit([0, 100]), m[1] > 0);
        assert_eq!(hit([71, -71]), m[1] < 0);
        assert!(hit([103, 4]));
    }
    let b = board(vec![item(
        Kind::Graphic,
        Shape::Arc([0, 0], [200, 0], [100, 0], 5),
    )]);
    let ix = index(&b);
    assert_eq!(ix.bounds(), [-3, -3, 203, 3]);
    assert_eq!(ix.pick(&b, &display(), [202, 0], 0), Some(0));
    assert_eq!(ix.pick(&b, &display(), [203, 0], 0), None);
}

#[test]
fn ccw_rounded_pad_and_mirrored_glyph_use_ink_not_the_box() {
    let pad = item(
        Kind::Pad,
        Shape::Rect {
            center: [0; 2],
            size: [200, 80],
            angle: 45.,
            radius: 20,
        },
    );
    let mut text = item(
        Kind::Text,
        Shape::Text {
            at: [100, 200],
            size: [80; 2],
            angle: 90.,
            mirror: true,
            style: Default::default(),
            text: "L".into(),
        },
    );
    text.width = 4;
    let b = board(vec![pad, text]);
    let ix = index(&b);
    let pick = |p, t| ix.pick(&b, &display(), p, t);
    assert_eq!(ix.object_bounds(0), [-91, -91, 91, 91]);
    assert_eq!(pick([60, -60], 0), Some(0));
    assert_eq!(pick([60, 60], 0), None);
    assert_eq!(pick([91, -44], 0), None);
    assert_eq!(pick([91, -44], 1), Some(0));
    assert_eq!(ix.object_bounds(1), [55, 185, 139, 227]);
    assert_eq!(pick([100, 187], 0), Some(1));
    assert_eq!(pick([137, 210], 0), Some(1));
    assert_eq!(pick([100, 210], 0), None);
    assert_eq!(pick([57, 210], 0), None);
}

#[test]
fn non_painting_primitives_do_not_inflate_bounds_or_pick_in_a_union() {
    let mut obj = item(Kind::Graphic, Shape::Stroke([50, 0], [50, 0], 10));
    obj.shapes.extend([
        Shape::Polygon(vec![[-50, 0], [0, 0], [50, 0]]),
        Shape::Stroke([-50, 0], [50, 0], 0),
        Shape::Stroke([-50, 0], [-50, 0], 10),
    ]);
    let mut empty = item(Kind::Graphic, Shape::Polygon(vec![]));
    empty.shapes.push(Shape::Stroke([300, 50], [300, 100], 0));
    let b = board(vec![obj, empty]);
    let ix = index(&b);
    assert_eq!(ix.bounds(), [-55, -5, 55, 5]);
    assert_eq!(ix.pick(&b, &display(), [0, 0], 1), None);
    assert_eq!(ix.pick(&b, &display(), [-50, 0], 0), Some(0));
}

#[test]
fn visible_slot_erases_underlying_selected_track_across_layers() {
    let track = item(Kind::Track, Shape::Stroke([-100, 0], [100, 0], 10));
    let mut pad = item(Kind::Pad, Shape::Stroke([-40, 0], [40, 0], 100));
    pad.drill = Some(([-40, 0], [40, 0], 40));
    pad.layers = vec![0, 1];
    let b = board(vec![track, pad]);
    let ix = index(&b);
    let mut d = display();
    d.selected = Some(0);
    assert_eq!(ix.pick(&b, &d, [0, 0], 0), None);
    assert_eq!(ix.pick(&b, &d, [0, 0], 19), None);
    assert_eq!(ix.pick(&b, &d, [0, 0], 20), Some(1));
    assert_eq!(ix.pick(&b, &d, [55, 0], 0), None);
    assert_eq!(ix.pick(&b, &d, [51, 18], 0), Some(1));
    d.kinds[Kind::Pad as usize] = false;
    assert_eq!(ix.pick(&b, &d, [0, 0], 0), Some(0));
    d.kinds[Kind::Pad as usize] = true;
    d.visible[0] = false;
    assert_eq!(ix.pick(&b, &d, [61, 0], 0), Some(1));
}

#[test]
fn round_drill_on_inactive_visible_via_masks_other_layers() {
    let track = item(Kind::Track, Shape::Stroke([-100, 0], [100, 0], 20));
    let mut via = item(Kind::Via, Shape::Stroke([0; 2], [0; 2], 80));
    via.layers[0] = 1;
    via.drill = Some(([0; 2], [0; 2], 20));
    let b = board(vec![via, track]);
    let ix = index(&b);
    let mut d = display();
    assert_eq!(ix.pick(&b, &d, [0; 2], 0), None);
    assert_eq!(ix.pick(&b, &d, [20, 0], 0), Some(1));
    d.active = 1;
    assert_eq!(ix.pick(&b, &d, [20, 0], 0), Some(0));
    d.visible[1] = false;
    assert_eq!(ix.pick(&b, &d, [0; 2], 0), Some(1));
}

#[test]
fn proximity_paint_order_and_filters_do_not_depend_on_camera() {
    let zone = item(Kind::Zone, Shape::Stroke([0; 2], [0; 2], 200));
    let track = item(Kind::Track, Shape::Stroke([-100, 0], [100, 0], 10));
    let mut pad = item(Kind::Pad, Shape::Stroke([0; 2], [0; 2], 20));
    pad.layers[0] = 1;
    pad.net = 2;
    let b = board(vec![zone, track, pad]);
    let ix = index(&b);
    let mut d = display();
    let center = |d: &Display| ix.pick(&b, d, [0; 2], 5);
    assert_eq!(center(&d), Some(1));
    d.active = 1;
    assert_eq!(center(&d), Some(2));
    d.active = 0;
    d.highlight = Some(2);
    d.flip = true;
    d.dim = true;
    assert_eq!(center(&d), Some(2));
    d.selected = Some(1);
    assert_eq!(center(&d), Some(1));
    assert_eq!(ix.pick(&b, &d, [0, 9], 5), Some(2)); // exact beats near
    assert_eq!(ix.pick(&b, &d, [40, 9], 4), Some(1)); // prefer trace over pour
    assert_eq!(ix.pick(&b, &d, [40, 9], 3), Some(0));
    d.visible[1] = false;
    d.kinds[Kind::Track as usize] = false;
    assert_eq!(center(&d), Some(0));
    d.opacity = 0.;
    assert_eq!(center(&d), None);
}

#[test]
fn case_insensitive_exact_prefix_and_interior_lookup_with_deduplication() {
    let mut b = board(vec![]);
    b.components = vec![part("R10", "4.7kΩ"), part("R1", "R1"), part("U2", "4.7kΩ")];
    b.nets.extend(["Net-(R1-Pad1)".into(), "R1".into()]);
    let ix = index(&b);
    let search = |s| ix.search(&b, s, 16);
    assert_eq!(
        search(" r1 "),
        [
            Hit::Component(1),
            Hit::Net(4),
            Hit::Component(0),
            Hit::Net(3)
        ]
    );
    assert_eq!(ix.search(&b, "r1", 1), [Hit::Component(1)]);
    for q in ["7", ".7", "7Kω", "4.7KΩ"] {
        assert_eq!(search(q), [Hit::Component(0), Hit::Component(2)]);
    }
    assert_eq!(search("UsArt1_T"), [Hit::Net(2)]);
    assert!(search("   ").is_empty() && ix.search(&b, "gnd", 0).is_empty());
    assert!(search("USART1_RX").is_empty());
}

#[test]
fn fit_uses_outline_and_net_and_component_unions_ignore_unassigned_items() {
    let mut outline = item(
        Kind::Graphic,
        Shape::Rect {
            center: [1000, 500],
            size: [2000, 1000],
            angle: 0.,
            radius: 0,
        },
    );
    outline.layers[0] = 2;
    let legend = item(Kind::Graphic, Shape::Stroke([50_000, 0], [60_000, 0], 100));
    let mut b = board(vec![outline, legend]);
    b.components = vec![part("C1", "1µF"), part("J1", "")];
    for p in [[100, 200], [1100, 800]] {
        let mut pad = item(Kind::Pad, Shape::Stroke(p, p, 40));
        pad.component = Some(0);
        pad.contact = Some(std::sync::Arc::new(super::super::Contact {
            number: "2".into(),
            ..Default::default()
        }));
        pad.net = 1;
        pad.drill = Some((p, p, 20));
        b.objects.push(pad);
    }
    let ix = index(&b);
    assert_eq!(ix.bounds(), [0, 0, 2000, 1000]);
    assert_eq!(ix.object_bounds(2), [80, 180, 120, 220]);
    assert_eq!(ix.component_bounds(0), [80, 180, 1120, 820]);
    assert_eq!(ix.component_bounds(1), [500, 300, 500, 300]);
    assert_eq!(ix.net_bounds(1), Some(ix.component_bounds(0)));
    assert_eq!(ix.net_bounds(0), None);
    assert_eq!(ix.net_bounds(2), None);
    assert_eq!(ix.pick(&b, &display(), [55_000, 0], 0), Some(1));
    let text = ix.describe(&b, 2);
    for word in ["Pad 2", "C1", "1µF", "GND", "F.Cu", "drill", "0.00002 mm"] {
        assert!(text.contains(word), "{}", text);
    }
    b.objects[0].shapes[0] = Shape::Stroke([100, 200], [100, 200], 40);
    assert_eq!(index(&b).bounds(), [80, -50, 60050, 820]);
}

#[test]
fn packed_tree_matches_exhaustive_query_for_uneven_and_empty_leaves() {
    for n in [0, 1, 8, 9, 16, 17, 65, 257, 1003, 70_001] {
        let boxes = (0..n)
            .map(|i| {
                let a = [i * 127 % 941, i * 37 % 503];
                if i % 13 == 8 {
                    EMPTY
                } else {
                    span(a, a, i % 71)
                }
            })
            .collect();
        let tree = Tree::build(boxes, &AtomicBool::new(false)).unwrap();
        for i in 0..100 {
            let query = [9 * i, 5 * i, 9 * i + 12, 5 * i + 30];
            let mut got = vec![];
            tree.visit(query, |j| got.push(j));
            got.sort_unstable();
            let expected: Vec<_> = tree
                .boxes
                .iter()
                .enumerate()
                .filter_map(|(j, &b)| overlaps(b, query).then_some(j))
                .collect();
            assert_eq!(got, expected);
        }
    }
}

#[test]
fn cancelled_and_empty_boards() {
    let b = Board::default();
    assert_eq!(
        Index::build(&b, &AtomicBool::new(true)).err().as_deref(),
        Some("Cancelled")
    );
    let ix = index(&b);
    assert!(ix.bounds()[2] > ix.bounds()[0]);
    assert_eq!(ix.pick(&b, &display(), [0; 2], 0), None);
    assert_eq!(ix.net_bounds(0), None);
    assert!(ix.describe(&b, 0).is_empty());
}

impl Index {
    /// Equal bounds everywhere and equal answers along a diagonal.
    pub(in super::super) fn same(&self, other: &Self, board: &Board) -> bool {
        let d = Display::initial(board);
        let b = self.bounds();
        let at = |i: i64| [0, 1].map(|j| b[j] + (b[j + 2] - b[j]) / 200 * i);
        (self.fit, &self.objects.boxes) == (other.fit, &other.objects.boxes)
            && (&self.components, &self.nets) == (&other.components, &other.nets)
            && (0..200).all(|i| {
                let pick = |index: &Self| index.pick(board, &d, at(i), 100_000);
                pick(self) == pick(other)
            })
    }
}
