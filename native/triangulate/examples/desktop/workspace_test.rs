//! Opt-in GPU integration test. Uses its own never-shown window and no input synthesis.
use super::*;
use tabs::Action;
use winit::platform::windows::EventLoopBuilderExtWindows;

struct Check(App);
impl ApplicationHandler<Event> for Check {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let app = &mut self.0;
        app.resumed(event_loop);
        let v = app.viewer.as_mut().unwrap();
        v.reveal = None;
        let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../sample.step");
        let dir = std::env::temp_dir().join(format!("vtx-tab-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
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
        app.tab_action(Action::Close(1));
        app.tab_action(Action::Close(1));
        assert_eq!(app.viewer.as_ref().unwrap().name, "revision-0.step");
        app.tab_action(Action::Close(0));
        let v = app.viewer.as_mut().unwrap();
        assert!(v.scene.is_none());
        assert_eq!(v.window.is_visible(), Some(false));
        v.redraw().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        event_loop.exit();
    }
    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
}

#[test]
#[ignore = "requires a Windows GPU; run with isolated APPDATA and LOCALAPPDATA"]
fn independent_document_tabs() {
    let event_loop = EventLoop::<Event>::with_user_event()
        .with_any_thread(true)
        .build()
        .unwrap();
    let app = App::new(event_loop.create_proxy(), None, None, None);
    event_loop.run_app(&mut Check(app)).unwrap();
}
