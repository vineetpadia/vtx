use super::*;

/// A disposable directory tree. Paths are relative and use `/`.
struct Tree(PathBuf);
impl Tree {
    fn new(name: &str, files: &[&str]) -> Self {
        let root = std::env::temp_dir().join(format!("vtx-models-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for f in files {
            let path = root.join(f);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, f).unwrap();
        }
        Self(root)
    }
    fn dir(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    fn text(&self, name: &str) -> String {
        self.dir(name).to_str().unwrap().to_owned()
    }
    /// Each fixture's contents identify the file, even if the host accepts
    /// a different spelling of its name (case-insensitive Windows/APFS).
    fn find(&self, r: &mut Resolver, path: &str) -> String {
        match r.resolve(path) {
            Ok(Found {
                source: Source::File(p),
                ..
            }) => {
                assert!(p.starts_with(&self.0));
                fs::read_to_string(p).unwrap()
            }
            Ok(Found {
                source: Source::Embedded(n),
                ..
            }) => format!("embedded {n}"),
            Err(e) => format!("error: {e}"),
        }
    }
}
impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn vars(list: &[(&str, String)]) -> Vars {
    list.iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect()
}

fn library(name: &str) -> (Tree, Resolver) {
    let tree = Tree::new(
        name,
        &[
            "project/lib/Part One.step",
            "project/lib/50% off.step",
            "project/Loose.WRL",
            "v9/R.3dshapes/R_0402.wrl",
            "v9/R.3dshapes/R_0402.step",
            "v10/R.3dshapes/R_0402.step",
            "v10/R.3dshapes/Only10.STEP",
            "v10/R.3dshapes/a.b.stpZ",
            "v10/R.3dshapes/odd.igs",
            "v10/R.3dshapes/both.igs",
            "v10/R.3dshapes/both.stp",
            "chosen/R.3dshapes/R_0402.step",
            "packages/3rdparty/P.3dshapes/X.step",
            "other/deep/y.step",
        ],
    );
    let roots = Roots {
        // Exercise the same drive-letter handling as Roots::detect when the
        // temporary project and its absolute paths are on a Windows volume.
        windows: cfg!(windows),
        project: tree.dir("project"),
        vars: vars(&[
            ("KICAD9_3DMODEL_DIR", tree.text("v9")),
            ("KICAD10_3DMODEL_DIR", tree.text("v10")),
            ("MY_LIB", "${MY_ROOT}/deep".into()),
            ("MY_ROOT", tree.text("other")),
            ("LOOP", "${LOOP}/x".into()),
            ("EMPTY", "  ".into()),
        ]),
        packages: vec![tree.dir("packages/3rdparty")],
        ..Default::default()
    };
    let resolver = Resolver::new(roots.with_libraries(Vec::new()));
    (tree, resolver)
}

#[test]
fn variables_versions_and_formats() {
    let (tree, mut r) = library("variables");
    let r = &mut r;
    assert_eq!(r.roots.libraries, [tree.dir("v10"), tree.dir("v9")]);
    for (path, expected) in [
        // The named version first, then the newest that has the file.
        (
            "${KICAD9_3DMODEL_DIR}/R.3dshapes/R_0402.wrl",
            "v9/R.3dshapes/R_0402.wrl",
        ),
        (
            "${KICAD10_3DMODEL_DIR}/R.3dshapes/R_0402.wrl",
            "v10/R.3dshapes/R_0402.step",
        ),
        (
            "${KICAD6_3DMODEL_DIR}/R.3dshapes/R_0402.wrl",
            "v10/R.3dshapes/R_0402.step",
        ),
        (
            "$(KISYS3DMOD)/R.3dshapes/Only10.wrl",
            "v10/R.3dshapes/Only10.STEP",
        ),
        (
            ":KICAD9_3DMODEL_DIR:R.3dshapes/Only10.wrl",
            "v10/R.3dshapes/Only10.STEP",
        ),
        (
            "${KICAD8_3DMODEL_DIR}\\R.3dshapes\\r_0402.WRL",
            "v10/R.3dshapes/R_0402.step",
        ),
        (
            "${KICAD8_3DMODEL_DIR}/R.3dshapes/a.b.wrl",
            "v10/R.3dshapes/a.b.stpZ",
        ),
        (
            "${KICAD8_3DMODEL_DIR}/R.3dshapes/both.igs",
            "v10/R.3dshapes/both.stp",
        ),
        (
            "${KICAD8_3DMODEL_DIR}/R.3dshapes/odd.igs",
            "v10/R.3dshapes/odd.igs",
        ),
        // Project files, spaces, percent signs, extension case.
        ("${KIPRJMOD}/lib/Part One.step", "project/lib/Part One.step"),
        (
            "${KIPRJMOD}/lib/Part%20One.stp",
            "project/lib/Part One.step",
        ),
        ("${KIPRJMOD}/lib/50% off.step", "project/lib/50% off.step"),
        ("  lib/Part One.step ", "project/lib/Part One.step"),
        ("./lib\\part one.STEP", "project/lib/Part One.step"),
        ("loose.wrl", "project/Loose.WRL"),
        // Legacy relative path into the library; nested variables.
        ("R.3dshapes/R_0402.wrl", "v10/R.3dshapes/R_0402.step"),
        ("${MY_LIB}/y.step", "other/deep/y.step"),
        ("/${MY_LIB}/y.step", "other/deep/y.step"),
        (
            "${KICAD9_3RD_PARTY}/P.3dshapes/X.step",
            "packages/3rdparty/P.3dshapes/X.step",
        ),
        (
            "${KICAD_3RD_PARTY}/P.3dshapes/X.wrl",
            "packages/3rdparty/P.3dshapes/X.step",
        ),
        // Unknown variable, but the project has the file.
        ("${SOMEONES}/lib/Part One.step", "project/lib/Part One.step"),
        ("kicad-embed://a b.step", "embedded a b.step"),
    ] {
        assert_eq!(tree.find(r, path), expected, "{}", path);
    }
    for path in [
        "${LOOP}/y.step",
        "${EMPTY}/y.step",
        "${NOPE}/y.step",
        "${UNCLOSED/y.step",
        "${KIPRJMOD}/lib",
        "${KIPRJMOD}/",
        "${KIPRJMOD}",
        "",
        "/",
        "::",
        "..",
        "https://example.com/a.step",
        "a\0b.step",
    ] {
        assert!(tree.find(r, path).starts_with("error"), "{}", path);
    }
    let found = r
        .resolve("${KICAD6_3DMODEL_DIR}/R.3dshapes/R_0402.wrl")
        .unwrap();
    assert!(found.substituted);
    assert_eq!(
        found.redirected,
        Some(("KICAD6_3DMODEL_DIR".into(), tree.dir("v10")))
    );
    let found = r
        .resolve("${KICAD9_3DMODEL_DIR}/R.3dshapes/r_0402.WRL")
        .unwrap();
    assert!(!found.substituted && found.redirected.is_none());
}

#[test]
fn the_chosen_library_wins_and_foreign_installs_are_recognized() {
    let (tree, mut r) = library("chosen");
    r.roots.chosen = Some(tree.dir("chosen"));
    for path in [
        "${KICAD9_3DMODEL_DIR}/R.3dshapes/R_0402.wrl",
        "C:\\Program Files\\KiCad\\7.0\\share\\kicad\\3dmodels\\R.3dshapes\\R_0402.wrl",
        "/usr/nowhere/kicad/modules/packages3d/R.3dshapes/R_0402.wrl",
        "file:///C:/KiCad/3dmodels/R.3dshapes/R_0402.step",
    ] {
        assert_eq!(
            tree.find(&mut r, path),
            "chosen/R.3dshapes/R_0402.step",
            "{path}"
        );
    }
    let only = "${KICAD9_3DMODEL_DIR}/R.3dshapes/Only10.step";
    assert_eq!(tree.find(&mut r, only), "v10/R.3dshapes/Only10.STEP");
    let own = format!("{}/deep/Y.stp", tree.text("other"));
    assert_eq!(tree.find(&mut r, &own), "other/deep/y.step");
    assert!(tree
        .find(&mut r, "C:/Users/someone/y.step")
        .starts_with("error"));
}

#[test]
fn windows_rules_refuse_shares_and_devices() {
    let (tree, mut r) = library("windows");
    r.roots.windows = true;
    for path in [
        "\\\\server\\share\\a.step",
        "//server/share/a.step",
        "\\\\.\\pipe\\x.step",
        "C:\\dir\\NUL",
        "${KIPRJMOD}/com1.step",
        "aux/a.step",
    ] {
        assert!(tree.find(&mut r, path).starts_with("error"), "{}", path);
    }
    r.roots.vars.insert("Lib_Dir".into(), tree.text("other"));
    assert_eq!(
        tree.find(&mut r, "${LIB_DIR}/deep/y.step"),
        "other/deep/y.step"
    );
}

#[test]
fn configuration_versions_and_install_locations() {
    let tree = Tree::new(
        "install",
        &[
            "config/kicad/9.0/kicad_common.json",
            "config/kicad/10.0/kicad_common.json",
            "config/kicad/colors/x",
            "pf/KiCad/8.0/share/kicad/3dmodels/a",
            "pf/KiCad/10.0/share/kicad/3dmodels/a",
            "pf/KiCad/9.0/share/kicad/other/a",
            "home/.local/share/kicad/9.0/3rdparty/a",
        ],
    );
    let found = versions(&tree.dir("config/kicad"));
    let names: Vec<_> = found.iter().map(|p| p.file_name().unwrap()).collect();
    assert_eq!(names, ["10.0", "9.0", "colors"]);
    let config = tree.dir("config/kicad/10.0/kicad_common.json");
    fs::write(&config, r#"{"environment":{"vars":{"MINE":"/x","N":3}}}"#).unwrap();
    let v = json(&config).unwrap();
    assert_eq!(
        strings(&v["environment"]["vars"]),
        vars(&[("MINE", "/x".into())])
    );
    assert!(strings(&v["environment"]["missing"]).is_empty());
    fs::write(&config, "{ damaged").unwrap();
    assert!(json(&config).is_none());

    let env = |name: &str| {
        let at = match name {
            "ProgramFiles" => "pf",
            "HOME" => "home",
            "APPDATA" => "config",
            _ => return None,
        };
        Some(tree.dir(at).into_os_string())
    };
    let windows = glob_all(&install_patterns("windows", &env)[..1]);
    assert_eq!(
        windows,
        [10, 8].map(|v| tree.dir(&format!("pf/KiCad/{v}.0/share/kicad/3dmodels")))
    );
    assert_eq!(
        config_directories("windows", &env),
        [tree.dir("config/kicad")]
    );
    assert_eq!(
        config_directories("macos", &env),
        [tree.dir("home/Library/Preferences/kicad")]
    );
    assert_eq!(
        config_directories("linux", &env)[0],
        tree.dir("home/.config/kicad")
    );
    assert_eq!(
        user_directories("linux", &env, "3rdparty"),
        [tree.dir("home/.local/share/kicad/9.0/3rdparty")]
    );
    for os in ["windows", "macos", "linux"] {
        assert!(install_patterns(os, &env)
            .iter()
            .all(|p| p.to_str().is_some()));
    }
}

#[cfg(unix)]
#[test]
fn pipes_and_directories_are_never_models() {
    let tree = Tree::new("special", &["p/a.step", "p/dir.step/x"]);
    let fifo = tree.dir("p/pipe.step");
    let made = std::process::Command::new("mkfifo").arg(&fifo).status();
    let mut r = Resolver::new(Roots {
        project: tree.dir("p"),
        ..Default::default()
    });
    assert!(tree.find(&mut r, "dir.step").starts_with("error"));
    assert!(tree.find(&mut r, "/dev/zero").starts_with("error"));
    if made.is_ok_and(|s| s.success()) {
        assert!(tree.find(&mut r, "pipe.step").starts_with("error"));
        assert!(super::super::read_file(&fifo, 10).is_err());
    }
    assert!(super::super::read_file(&tree.dir("p/a.step"), 3).is_err());
}
