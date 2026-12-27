use super::*;

#[test]
fn session_can_trace_a_pin_and_pick_it_without_a_gpu() {
    let path = std::env::temp_dir().join(format!("vtx-pcb-{}.kicad_pcb", std::process::id()));
    let source = r#"(kicad_pcb (version 20241229) (general (thickness 1.6))
      (layers (0 F.Cu signal) (4 In1.Cu signal) (2 B.Cu signal))
      (net 1 "VBUS")
      (footprint "Package:Demo" (layer F.Cu) (at 20 10 90)
        (property "Reference" "U4") (property "Value" "Switch")
        (pad "1" smd rect (at 0 1 90) (size 2 1) (layers F.Cu) (net 1 "VBUS")
            (pinfunction "IN") (pintype "power_in")))
      (via micro (at 24 10) (size 0.4) (drill 0.2) (layers F.Cu In1.Cu) (net 1)))"#;
    std::fs::write(&path, source).unwrap();
    let mut session = Pcb::open(&path).unwrap();
    let info = session.run("info", &[]).unwrap();
    assert_eq!(info["thickness_mm"], 1.6);
    let part = session
        .run("component", &["--ref".into(), "U4".into()])
        .unwrap();
    assert_eq!(part["angle_deg"], 90.);
    assert_eq!(part["footprint"], "Package:Demo");
    let pin = &part["list"][0];
    assert_eq!(pin["pin_function"], "IN");
    assert_eq!(pin["pin_type"], "power_in");
    assert_eq!(pin["at"], json!([21., 10.]));
    let net = session
        .run(
            "net",
            &[
                "--name".into(),
                pin["net"].as_str().unwrap().into(),
                "--routes".into(),
            ],
        )
        .unwrap();
    assert_eq!(net["list"][0]["type"], "micro");
    assert!(session.index.is_none() && session.gpu.is_none());
    let pick = session
        .run(
            "pick",
            &[
                "--zoom".into(),
                "U4".into(),
                "--at".into(),
                "700,500".into(),
            ],
        )
        .unwrap();
    assert_eq!(pick["hits"][0]["object"]["net"], "VBUS");
    assert!(session.gpu.is_none());
    assert!(session
        .run(
            "render",
            &["-o".into(), path.to_string_lossy().into_owned()]
        )
        .is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), source);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn review_commands_keep_the_session_and_both_revisions_intact() {
    let dir = std::env::temp_dir().join(format!("vtx-review-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let current = dir.join("new.kicad_pcb");
    let before = dir.join("old.kicad_pcb");
    let groups = dir.join("islands.json");
    let source = r#"(kicad_pcb (version 20260206) (layers (0 F.Cu signal) (2 B.Cu signal))
       (segment (start -2 0) (end 2 0) (width .2) (layer F.Cu) (uuid "T1") (net "A"))
       (segment (start 0 1) (end 2 1) (width .2) (layer B.Cu) (uuid "T2") (net "A")))"#;
    let old = source.replace("-2 0", "-3 0");
    std::fs::write(&current, source).unwrap();
    std::fs::write(&before, &old).unwrap();
    std::fs::write(&groups, r#"{"groups":{"A":[["t1"],["t2"]]}}"#).unwrap();
    let mut pcb = Pcb::open(&current).unwrap();
    let mut run = |s: &str| {
        let mut words = super::super::split(s).unwrap();
        pcb.run(&words.remove(0), &words)
    };
    let near = run("near --at 0,0 --radius 1 --offset 1").unwrap();
    assert_eq!(near["matched"], 2);
    assert_eq!(near["list"][0]["distance_mm"], 0.9);
    assert_eq!(
        run("near --at 0,0 --radius 1 --layer F.Cu --limit 0").unwrap()["matched"],
        1
    );
    assert_eq!(
        run("locate --uuid T1").unwrap()["list"][0]["start"],
        json!([-2., 0.])
    );
    let report = format!("--connectivity '{}' --net A --island 2", groups.display());
    let sets = run(&format!("islands {report}")).unwrap();
    assert_eq!(sets["list"][0]["members"][0]["uuid"], "t2");
    let delta = run(&format!("compare --before '{}'", before.display())).unwrap();
    assert_eq!(delta["comparison"]["changed"], 1);
    assert_eq!(delta["list"][0]["before"]["start"], json!([-3., 0.]));
    let hit = run(&format!(
        "pick --before '{}' --center -2.5,0 --radius 1 --at 700,500",
        before.display()
    ))
    .unwrap();
    assert_eq!(hit["hits"][0]["object"]["revision"], "before");
    let hit = run(&format!(
        "pick {report} --center 1,1 --radius 1 --at 700,500"
    ))
    .unwrap();
    assert_eq!(
        hit["hits"][0]["object"]["highlight_rgb"],
        sets["list"][0]["rgb"]
    );
    for bad in [
        "near --at nan,0 --radius 1",
        "near --at 1,2 --radius -1",
        "pick --center 1,2 --at 1,2",
        "pick --island 1 --at 2,3",
        "locate --uuid missing",
    ] {
        assert!(run(bad).is_err(), "{}", bad);
    }
    assert_eq!(run("near --at -2.5,0 --radius 0").unwrap()["matched"], 0);
    assert!(pcb.gpu.is_none());
    assert_eq!(std::fs::read_to_string(current).unwrap(), source);
    assert_eq!(std::fs::read_to_string(before).unwrap(), old);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Opt-in: run on a pinned machine with a representative board, not shared CI.
/// Always run the GPU test separately from competing jobs. A missing metric
/// (e.g. no components or nets in the chosen test board) is a test error.
#[test]
#[ignore = "requires --release, VTX_PCB_FIXTURE and a reference GPU"]
fn pcb_frame_budgets() {
    assert!(!cfg!(debug_assertions), "benchmark in release mode");
    let path =
        std::env::var_os("VTX_PCB_FIXTURE").expect("set VTX_PCB_FIXTURE to a populated .kicad_pcb");
    let mut session = Pcb::open(Path::new(&path)).unwrap();
    let report = session.run("bench-pcb", &[]).unwrap();
    println!("{report}");
    let times = &report["benchmark"]["ms"];
    for (key, limit) in [
        ("navigation", 1000. / 60.),
        ("visibility", 8.),
        ("net_highlight", 10.),
        ("pick", 5.),
        ("search", 10.),
    ] {
        let p95 = times[key]["p95"]
            .as_f64()
            .unwrap_or_else(|| panic!("Missing metric: {}", key));
        assert!(p95 < limit, "{} p95: {} ms, budget {} ms", key, p95, limit);
    }
    if let Ok(budget) = std::env::var("VTX_PCB_PREP_MS") {
        let elapsed =
            session.read_ms + session.parse_ms + times["geometry_and_index"].as_f64().unwrap();
        assert!(
            elapsed < budget.parse().unwrap(),
            "read + parse + prepare: {} ms, budget {} ms",
            elapsed,
            budget
        );
    }
}
