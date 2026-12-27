use super::*;
use std::sync::atomic::AtomicBool;

fn board(items: &str) -> Board {
    let s = format!(
        r#"(kicad_pcb (version 20260206) (layers (0 F.Cu signal) (2 B.Cu signal) (1 F.Mask user)) {items})"#
    );
    super::super::parse(s.as_bytes(), &AtomicBool::new(false)).unwrap()
}
fn fixture() -> (Board, Index) {
    let b = board(
        r#"
        (footprint "chip" (layer F.Cu) (at 10 10) (uuid "CHIP") (property "Reference" "U1")
          (pad "1" smd rect (at 0 0) (size 2 2) (layers F.Cu F.Mask) (solder_mask_margin 0.1) (net "A") (tstamp "Pin")))
        (segment (start 0 10) (end 20 10) (width .2) (layer B.Cu) (net "B") (uuid "track"))
        (via (at 10 10) (size .8) (drill .4) (layers F.Cu B.Cu) (net "A") (uuid "hole"))
        (zone (net "A") (layer F.Cu) (uuid "pour")
          (filled_polygon (layer F.Cu) (pts (xy 0 0) (xy 5 0) (xy 0 5)))
          (filled_polygon (layer F.Cu) (pts (xy 20 0) (xy 25 0) (xy 20 5))))"#,
    );
    let index = Index::build(&b, &AtomicBool::new(false)).unwrap();
    (b, index)
}
#[test]
fn spatial_query_is_a_circle_not_a_window_or_top_pixel() {
    let (b, index) = fixture();
    let near = |xy, r, layer| {
        let c = Circle::parse(xy, r).unwrap();
        index
            .near(&b, c.at, c.radius, layer, None)
            .into_iter()
            .map(|(i, d)| (b.objects[i].uuid.as_deref().unwrap(), d))
            .collect::<Vec<_>>()
    };
    let hits = near("10,10", "0", None);
    for id in ["pin", "track", "hole"] {
        assert!(hits.contains(&(id, 0.)));
    }
    assert_eq!(near("10,10.5", "0.4", Some(1))[1], ("track", 0.4));
    assert!(near("12,12", "1.3", Some(0)).is_empty());
    assert!(near("4,4", "1", Some(0)).is_empty());
    assert_eq!(near("1,1", "0", Some(0)), [("pour", 0.)]);
    assert!(Circle::parse("nan,0", "1").is_err());
    assert!(Circle::parse("1,0", "-1").is_err());
}
#[test]
fn source_identity_spans_variants_not_related_tracks() {
    let (b, index) = fixture();
    let pad = locate(&b, &index, "PIN").unwrap();
    assert_eq!(pad.ids.len(), 2);
    assert_eq!(pad.bounds, [8_900_000, 8_900_000, 11_100_000, 11_100_000]);
    assert_eq!(locate(&b, &index, "chip").unwrap().ids, pad.ids);
    assert_eq!(locate(&b, &index, "pour").unwrap().ids.len(), 2);
    assert!(locate(&b, &index, "unknown").is_err());
}
#[test]
fn external_islands_can_split_a_single_pour_without_inventing_memberships() {
    let (b, index) = fixture();
    let json = br#"{"names":{},"groups":{"A":[["PIN",{"uuid":"pour","layer":"F.Cu","contour":1}],[{"uuid":"pour","layer":"F.Cu","contour":2}]]}}"#;
    let sets = parse_islands(&b, &index, json, None, None).unwrap();
    let pour = index.uuid(&b, "pour");
    assert_eq!(sets.groups[0].objects.len(), 2);
    assert_ne!(sets.marks[pour[0]], sets.marks[pour[1]]);
    assert_eq!(sets.marks[index.uuid(&b, "hole")[0]], 0);
    let one = parse_islands(&b, &index, json, Some(1), Some(2)).unwrap();
    assert_eq!(one.groups[0].objects, [pour[1]]);
    assert_eq!(one.marks[pour[0]], 0);
    for bad in [
        r#"[["pin"],["pin"]]"#,
        r#"[["track"]]"#,
        r#"[["missing"]]"#,
        r#"[[{"uuid":"pour","contour":1}]]"#,
    ] {
        let data = format!(r#"{{"groups":{{"A":{bad}}}}}"#);
        assert!(parse_islands(&b, &index, data.as_bytes(), None, None).is_err());
    }
}
#[test]
fn copper_diff_matches_geometry_then_identity_and_preserves_multiplicity() {
    let old = board(
        r#"
        (segment (start 0 0) (end 2 0) (width .1) (layer F.Cu) (net "A") (uuid "old"))
        (segment (start 0 0) (end 2 0) (width .1) (layer F.Cu) (net "A") (uuid "duplicate"))
        (segment (start 0 1) (end 2 1) (width .1) (layer F.Cu) (net "A") (uuid "edit"))
        (zone (net "A") (layer F.Cu) (filled_polygon (pts (xy 0 0) (xy 2 0) (xy 0 2))))
        (zone (net "A") (layer F.Cu) (polygon (pts (xy 0 0) (xy 2 0) (xy 0 2))))"#,
    );
    let new = board(
        r#"
        (via (at 2 2) (size .5) (drill .25) (layers F.Cu B.Cu) (net "B") (uuid "via"))
        (segment (start 2 0) (end 0 0) (width .1) (layer F.Cu) (net "A") (uuid "new"))
        (segment (start 0 1) (end 2 1) (width .1) (layer B.Cu) (net "A") (uuid "edit"))
        (zone (net "A") (layer F.Cu) (filled_polygon (pts (xy 2 0) (xy 0 0) (xy 0 2) (xy 2 0))))"#,
    );
    let diff = compare::overlay(&new, old, &AtomicBool::new(false)).unwrap();
    assert_eq!(diff.unchanged, 2);
    assert_eq!(
        diff.changes.iter().map(|c| c.status()).collect::<Vec<_>>(),
        ["added", "changed", "removed"]
    );
    for c in &diff.changes {
        if let Some(i) = c.before {
            assert_eq!(diff.board.nets[diff.board.objects[i].net], "A");
            assert_ne!(diff.marks[i] & OLD, 0);
        }
    }
    assert_eq!(new.objects.len(), 4);
    let mut diff = diff;
    diff.restrict(Some(1), None);
    assert_eq!(diff.counts(), [1, 0, 1]);
    assert_eq!(diff.board.objects.len(), new.objects.len() + 1);
    assert_eq!(diff.board.objects.len(), diff.marks.len());
    super::super::Geometry::build(&diff.board, &AtomicBool::new(false)).unwrap();
}

#[test]
fn filtering_diffs_compacts_ghost_ids_and_picks_current_copper_first() {
    let old = board(
        r#"
        (segment (start 0 0) (end 20 0) (width .3) (layer F.Cu) (net "X"))
        (via (at 1 0) (size .8) (drill .4) (layers F.Cu B.Cu) (net "A") (uuid "v"))
        (segment (start 1 0) (end 10 0) (width .3) (layer F.Cu) (net "A") (uuid "t"))"#,
    );
    let new =
        board(r#"(segment (start 0 0) (end 11 0) (width .5) (layer F.Cu) (net "A") (uuid "t"))"#);
    let cancel = AtomicBool::new(false);
    let mut diff = compare::overlay(&new, old, &cancel).unwrap();
    diff.restrict(None, Some(1));
    assert_eq!(diff.counts(), [0, 1, 1]);
    let b = &diff.board;
    assert_eq!(b.objects.len(), 3);
    let (index, _) = super::super::prepare(b, &cancel).unwrap();
    assert_eq!(
        b.objects[diff.changes[1].before.unwrap()].uuid.as_deref(),
        Some("v")
    );
    let mut d = super::super::Display::initial(b);
    d.marks = Some(diff.marks);
    assert_eq!(index.pick(b, &d, [1_000_000, 0], 0), Some(0));
    assert_eq!(index.pick(b, &d, [5_000_000, 0], 0), Some(0));
}
