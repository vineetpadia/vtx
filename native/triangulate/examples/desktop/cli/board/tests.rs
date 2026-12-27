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
