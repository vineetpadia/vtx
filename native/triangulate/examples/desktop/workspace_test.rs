//! Opt-in GPU integration test. Uses its own never-shown window and no input synthesis.
use super::*;
use tabs::Action;
use winit::platform::windows::EventLoopBuilderExtWindows;

struct Check {
    app: App,
    dir: PathBuf,
    cycles: usize,
    baseline: Option<usize>,
}
impl ApplicationHandler<Event> for Check {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let app = &mut self.app;
        if app.viewer.is_some() {
            return;
        }
        app.resumed(event_loop);
        let v = app.viewer.as_mut().unwrap();
        v.reveal = None;
        let dir = &self.dir;
        assert_eq!(v.window.is_visible(), Some(false));
        assert!(!v.applied.as_ref().unwrap().auto_check);
        if std::env::var("VTX_TAB_STRESS").as_deref() == Ok("1") {
            for (name, height) in [("a.obj", 1), ("b.obj", 4)] {
                let tetra = format!("v 0 0 0\nv 1 0 0\nv 0 1 0\nv 0 0 {height}\nf 1 3 2\nf 1 2 4\nf 2 3 4\nf 3 1 4\n");
                std::fs::write(dir.join(name), tetra).unwrap();
            }
            app.open(dir.join("a.obj"));
            assert!(app.loading);
            return;
        }
        let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../sample.step");
        for i in 0..3 {
            let target =
                UploadTarget::ready(app.viewer.as_ref().unwrap().renderer.uploader.clone());
            let scene = model::load(&source, &target).unwrap();
            let path = dir.join(format!("revision-{i}.step"));
            std::fs::copy(&source, &path).unwrap();
            app.user_event(
                event_loop,
                Event::Loaded(Loaded {
                    path: path.clone(),
                    name: model_name(&path),
                    model_stamp: markup::stamp(&path),
                    started: Instant::now(),
                    result: Ok(scene),
                }),
            );
            let v = app.viewer.as_mut().unwrap();
            assert_eq!(v.ui.as_ref().unwrap().tools.bar.names.len(), i + 1);
            v.camera.zoom = 1. + i as f32;
            v.redraw().unwrap();
        }
        for i in [0, 1, 2, 0, 2] {
            app.tab_action(Action::Select(i));
            let v = app.viewer.as_mut().unwrap();
            assert_eq!(v.camera.zoom, 1. + i as f32);
            assert_eq!(v.name, format!("revision-{i}.step"));
            v.redraw().unwrap();
        }
        app.tab_action(Action::Undo(false));
        assert_ne!(app.viewer.as_ref().unwrap().camera.zoom, 3.);
        app.tab_action(Action::Undo(true));
        assert_eq!(app.viewer.as_ref().unwrap().camera.zoom, 3.);
        app.tab_action(Action::Compare(0));
        let v = app.viewer.as_mut().unwrap();
        for mode in [
            comparison::Mode::SideBySide,
            comparison::Mode::Overlay,
            comparison::Mode::Difference,
        ] {
            v.ui.as_mut().unwrap().tools.bar.options.mode = mode;
            v.redraw().unwrap();
        }
        v.camera.zoom = 0.45;
        let (original, layout) = v.workspace.hot_snapshot(&v.camera);
        assert_eq!(original.zoom, 3.);
        app.tab_action(Action::Finish);
        let v = app.viewer.as_mut().unwrap();
        v.reveal = Some(Instant::now());
        v.workspace = tabs::Workspace::from_hot(&layout.unwrap(), v).unwrap();
        v.reveal = None;
        v.refresh_tabs();
        app.tab_action(Action::Select(1));
        assert_eq!(app.viewer.as_ref().unwrap().camera.zoom, 2.);
        app.tab_action(Action::Select(2));
        assert_eq!(app.viewer.as_ref().unwrap().camera.zoom, 3.);
        let v = app.viewer.as_ref().unwrap();
        assert!(!v.workspace.unsaved() && !v.ui.as_ref().unwrap().tools.markup.unsaved());
        app.tab_action(Action::Close(1));
        app.tab_action(Action::Close(1));
        assert_eq!(app.viewer.as_ref().unwrap().name, "revision-0.step");
        app.tab_action(Action::Close(0));
        let v = app.viewer.as_mut().unwrap();
        assert!(v.scene.is_none());
        assert_eq!(v.window.is_visible(), Some(false));
        v.redraw().unwrap();
        event_loop.exit();
    }

    // Drive real imports one completion at a time; the hidden window gets no WM_PAINT.
    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: Event) {
        let Event::Loaded(loaded) = event else {
            panic!("unexpected background event")
        };
        if let Err(error) = &loaded.result {
            panic!("import: {}", error);
        }
        let first = loaded.path == self.dir.join("a.obj");
        let app = &mut self.app;
        assert!(app.loading);
        app.user_event(event_loop, Event::Loaded(loaded));
        let v = app.viewer.as_mut().unwrap();
        assert_quiet(v);
        assert!(!v.journal.can_undo() && !v.journal.can_redo());
        assert!(v.scene_dirty);
        assert_eq!(
            v.ui.as_ref().unwrap().tools.bar.names.len(),
            if first { 1 } else { 2 }
        );
        if first {
            exercise_display(v, self.cycles);
            v.ui.as_mut().unwrap().tools.markup.mark_dirty();
            v.observe();
            start_features(v);
            app.open(self.dir.join("b.obj"));
            assert!(app.loading);
            return;
        }

        assert!(v.workspace.unsaved());
        assert_eq!(v.camera.style, camera::DisplayStyle::Original);
        assert!(v.scene.as_ref().unwrap().diameter > 3.);
        v.camera.zoom = 2.;
        v.redraw().unwrap();
        app.tab_action(Action::Select(0));
        let v = app.viewer.as_mut().unwrap();
        assert_eq!(v.camera.zoom, 1.25);
        assert_eq!(v.camera.style, camera::DisplayStyle::XRay);
        assert!(v.scene.as_ref().unwrap().diameter < 3.);
        assert!(v.ui.as_ref().unwrap().tools.markup.unsaved());
        assert!(!v.ui.as_ref().unwrap().tools.indexing);
        assert!(v.scene_dirty);
        v.redraw().unwrap();
        for redo in [false, true, false] {
            app.tab_action(Action::Undo(redo));
            let v = app.viewer.as_ref().unwrap();
            assert_eq!(v.ui.as_ref().unwrap().tools.markup.unsaved(), redo);
            assert_eq!(v.journal.can_redo(), !redo);
        }
        app.tab_action(Action::Select(1));
        let v = app.viewer.as_mut().unwrap();
        assert_eq!(v.camera.zoom, 2.);
        assert!(!v.journal.can_redo());
        assert_quiet(v);
        start_features(v);
        app.tab_action(Action::Close(1));
        let v = app.viewer.as_ref().unwrap();
        assert_quiet(v);
        assert!(v.journal.can_redo());
        assert_eq!(v.name, "a.obj");
        app.tab_action(Action::Close(0));
        let v = app.viewer.as_mut().unwrap();
        assert_quiet(v);
        assert!(v.scene.is_none() && app.current_file.is_none());
        assert!(v.ui.as_ref().unwrap().tools.bar.names.is_empty());
        assert!(v.scene_dirty);
        v.redraw().unwrap();
        assert!(!v.scene_dirty && v.first_frame.is_none());
        self.cycles += 1;
        if self.cycles % 20 == 0 {
            // Flush finite egui layout repaints; a standing repaint loop must not pass.
            for _ in 0..8 {
                if v.ui_repaint.is_none() {
                    break;
                }
                v.redraw().unwrap();
            }
            assert!(v.ui_repaint.is_none(), "empty viewer never settled");
            v.renderer
                .uploader
                .device
                .poll(wgpu::PollType::Wait)
                .unwrap();
            let bytes = private_bytes();
            eprintln!("tab stress: cycles={} private_bytes={bytes:?}", self.cycles);
            if self.cycles == 20 {
                self.baseline = bytes;
            }
            if self.cycles == 100 {
                const BUDGET: usize = 128 * 1024 * 1024;
                if let (Some(start), Some(end)) = (self.baseline, bytes) {
                    eprintln!(
                        "private bytes growth={} budget={BUDGET}",
                        end as i64 - start as i64
                    );
                    assert!(end <= start.saturating_add(BUDGET));
                } else {
                    eprintln!("memory check disabled: private byte counters unavailable");
                }
                app.about_to_wait(event_loop);
                // With updates, watches and hot sessions disabled only settings polling remains.
                assert_eq!(
                    event_loop.control_flow(),
                    winit::event_loop::ControlFlow::WaitUntil(
                        app.viewer.as_ref().unwrap().settings_due
                    )
                );
                event_loop.exit();
                return;
            }
        }
        app.open(self.dir.join("a.obj"));
        assert!(app.loading);
    }

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
}

fn assert_quiet(v: &Viewer) {
    let tools = &v.ui.as_ref().unwrap().tools;
    assert_eq!(v.window.is_visible(), Some(false));
    assert!(v.interaction.feature_job.is_none() && v.interaction.pick.is_none());
    assert!(!tools.indexing && !tools.pending && !tools.analysis.busy());
    // Fail before invoking any path that could display a discard dialog.
    assert!(!tools.markup.unsaved());
}

fn start_features(v: &mut Viewer) {
    let tools = &mut v.ui.as_mut().unwrap().tools;
    if !tools.measure {
        tools.toggle_measure();
    }
    let uploader = &v.renderer.uploader;
    // Start without polling: even a tiny model has an outstanding handle at teardown.
    let job =
        features::Job::start(v.scene.as_ref().unwrap(), &uploader.device, &uploader.queue).unwrap();
    v.interaction.feature_job = Some(job);
    tools.indexing = true;
}

fn exercise_display(v: &mut Viewer, cycle: usize) {
    v.camera.zoom = 1.25;
    let before = v.camera.clone();
    let large = cycle % 20 < 10;
    let scale = if large { 1.25 } else { 1. };
    if cycle % 10 == 0 {
        let size = if large {
            PhysicalSize::new(960u32, 720)
        } else {
            PhysicalSize::new(800u32, 600)
        };
        let _ = v.window.request_inner_size(size);
        v.resize(v.window.inner_size());
        // Exercise effective UI scaling without changing the desktop DPI.
        v.ui.as_ref().unwrap().ctx.set_zoom_factor(scale);
    }
    for style in camera::DisplayStyle::ALL.iter().copied() {
        let tools = &mut v.ui.as_mut().unwrap().tools;
        match style {
            camera::DisplayStyle::Original => tools.open_views(),
            camera::DisplayStyle::Monochrome => tools.open_analysis(),
            camera::DisplayStyle::Components => tools.open_properties(),
            camera::DisplayStyle::XRay => tools.toggle_measure(),
        }
        v.camera.style = style;
        v.camera.edges = !v.camera.edges;
        v.scene_dirty = true;
        v.redraw().unwrap();
        assert!(!v.scene_dirty);
        assert_eq!(v.camera.zoom, before.zoom);
        assert_eq!(v.camera.rotation, before.rotation);
        assert_eq!(v.camera.pan, before.pan);
    }
    assert_eq!(v.ui.as_ref().unwrap().ctx.zoom_factor(), scale);
}

// PROCESS_MEMORY_COUNTERS_EX: two DWORDs followed by nine SIZE_Ts.
// Private commit avoids working-set trimming noise; it does not measure VRAM.
fn private_bytes() -> Option<usize> {
    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        cb: u32,
        faults: u32,
        usage: [usize; 8],
        private: usize,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn K32GetProcessMemoryInfo(
            process: *mut std::ffi::c_void,
            counters: *mut Counters,
            size: u32,
        ) -> i32;
    }
    let mut c = Counters::default();
    let size = std::mem::size_of::<Counters>() as u32;
    // SAFETY: current-process pseudo-handle and a writable buffer of the declared size.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, size) };
    (ok != 0 && c.cb == size && c.private != 0).then_some(c.private)
}

#[test]
#[ignore = "requires a Windows GPU; set VTX_TAB_STRESS=1 for 100 cycles"]
fn independent_document_tabs() {
    // Re-exec just this test so no concurrent test sees redirected profile paths.
    const CHILD: &str = "VTX_TAB_TEST_ROOT";
    let Some(root) = std::env::var_os(CHILD) else {
        let id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("vtx-tab-test-{}-{id}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "desktop::workspace_test::independent_document_tabs",
                "--nocapture",
            ])
            .env(CHILD, &dir)
            .env("APPDATA", &dir)
            .env("LOCALAPPDATA", &dir)
            .env("USERPROFILE", &dir)
            .status();
        std::fs::remove_dir_all(dir).unwrap();
        assert!(status.unwrap().success());
        return;
    };
    let dir = PathBuf::from(root);
    assert!(dir.is_absolute() && dir.parent() == Some(std::env::temp_dir().as_path()));
    for key in ["APPDATA", "LOCALAPPDATA", "USERPROFILE"] {
        assert_eq!(std::env::var_os(key).as_deref(), Some(dir.as_os_str()));
    }
    std::fs::create_dir(dir.join("VTX")).unwrap();
    std::fs::write(
        dir.join("VTX/settings.json"),
        br#"{"updates.autoCheck":false,"files.rememberFiles":false}"#,
    )
    .unwrap();
    let event_loop = EventLoop::<Event>::with_user_event()
        .with_any_thread(true)
        .build()
        .unwrap();
    let app = App::new(event_loop.create_proxy(), None, None, None);
    let mut check = Check {
        app,
        dir,
        cycles: 0,
        baseline: None,
    };
    event_loop.run_app(&mut check).unwrap();
    if std::env::var("VTX_TAB_STRESS").as_deref() == Ok("1") {
        assert_eq!(check.cycles, 100);
    }
}
