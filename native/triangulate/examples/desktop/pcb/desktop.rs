//! PCB loading is independent of CAD import. The startup worker parses and
//! prepares the board while the window is still negotiating a surface.
use super::super::{
    markup, model_name, trace, ui, App, Event, ImportError, Loaded, Result, UploadTarget,
};
use super::{parse, prepare, Gpu, Scene, View};
use std::{
    io::Read,
    panic::{catch_unwind, AssertUnwindSafe},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Instant,
};

mod panel;

struct Prepared {
    scene: Scene,
    gpu: Gpu,
    key: Option<blake3::Hash>,
}

pub struct Document {
    pub view: View,
    data: Arc<Prepared>,
    panel: panel::Panel,
}

// The last reference to a cached/parked board often disappears on the
// window thread. Don't free millions of small shape arrays during a tab swap.
impl Drop for Prepared {
    fn drop(&mut self) {
        if self.scene.board.objects.len() > 50_000 && !std::thread::panicking() {
            let board = std::mem::take(&mut self.scene.board);
            let _ = std::thread::Builder::new()
                .name("vtx pcb release".into())
                .spawn(move || drop(board));
        }
    }
}

impl Document {
    pub fn show(&mut self, ctx: &egui::Context, size: [u32; 2]) -> egui::Rect {
        self.panel.poll(ctx, &self.data, &mut self.view);
        let rect = self
            .view
            .show(ctx, &self.panel.active(&self.data).scene, size);
        self.panel.show(ctx, &self.data, &mut self.view);
        rect
    }

    pub fn draw(
        &self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        size: [u32; 2],
    ) {
        self.panel
            .active(&self.data)
            .gpu
            .draw(queue, encoder, target, size, &self.view.display);
    }
}

#[derive(Default)]
pub struct Loader {
    // A single in-process cache entry scoped to the window's GPU device.
    // Never trust path or mtime alone, even when the watcher initiated a reload.
    cached: Option<Arc<Prepared>>,
    pending: Option<Arc<AtomicBool>>,
}

impl Loader {
    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }
}

fn check(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err("Cancelled".into());
    }
    Ok(())
}

fn load(
    path: &Path,
    target: &UploadTarget,
    cached: Option<Arc<Prepared>>,
    cancel: &AtomicBool,
) -> Result<Document> {
    let start = Instant::now();
    let mut file = std::fs::File::open(path)?;
    let mut bytes = Vec::with_capacity(file.metadata()?.len().min(256 << 20) as usize);
    loop {
        check(cancel)?;
        if Read::by_ref(&mut file)
            .take(1 << 20)
            .read_to_end(&mut bytes)?
            == 0
        {
            break;
        }
    }
    let key = (bytes.len() <= 16 << 20).then(|| blake3::hash(&bytes));
    if let Some(data) = cached.filter(|entry| key.is_some() && entry.key == key) {
        trace(format_args!(
            "PCB cache hit {:.3} ms",
            start.elapsed().as_secs_f64() * 1000.
        ));
        return Ok(Document {
            panel: Default::default(),
            view: View::new(&data.scene),
            data,
        });
    }
    let read = Instant::now();
    let board = parse(&bytes, cancel)?;
    drop(bytes);
    let parsed = Instant::now();
    let (index, mut geometry) = prepare(&board, cancel)?;
    let ready = Instant::now();
    let u = target.get()?;
    check(cancel)?;
    let upload = Instant::now();
    let gpu = Gpu::new(&u.device, &u.queue, u.format, &board, &geometry)?;
    trace(format_args!(
        "PCB read={:.3} parse={:.3} prepare={:.3} wait={:.3} upload_cpu={:.3} ms buffers={} bytes",
        (read - start).as_secs_f64() * 1000.,
        (parsed - read).as_secs_f64() * 1000.,
        (ready - parsed).as_secs_f64() * 1000.,
        (upload - ready).as_secs_f64() * 1000.,
        upload.elapsed().as_secs_f64() * 1000.,
        geometry.bytes()
    ));
    let key = key.filter(|_| geometry.bytes() <= 64 << 20 && board.objects.len() <= 200_000);
    geometry.release_staging();
    let scene = Scene {
        board,
        index,
        geometry,
    };
    Ok(Document {
        panel: Default::default(),
        view: View::new(&scene),
        data: Arc::new(Prepared { scene, gpu, key }),
    })
}

impl App {
    pub(in super::super) fn start_pcb(
        &mut self,
        path: PathBuf,
        target: UploadTarget,
    ) -> std::io::Result<()> {
        let proxy = self.proxy.clone();
        let cached = self.pcb_loader.cached.clone();
        let token = Arc::new(AtomicBool::new(false));
        let cancel = token.clone();
        let started = Instant::now();
        std::thread::Builder::new()
            .name("vtx pcb".into())
            .spawn(move || {
                let name = model_name(&path);
                let model_stamp = markup::stamp(&path);
                let result =
                    catch_unwind(AssertUnwindSafe(|| load(&path, &target, cached, &cancel)))
                        .unwrap_or_else(|_| Err("PCB import failed".into()))
                        .map_err(ImportError::from);
                if !cancel.load(Ordering::Relaxed) {
                    let _ = proxy.send_event(Event::Board(
                        cancel,
                        Box::new(Loaded {
                            name,
                            path,
                            model_stamp,
                            started,
                            result,
                        }),
                    ));
                }
            })?;
        self.pcb_loader.pending = Some(token);
        self.loading = true;
        Ok(())
    }

    pub(in super::super) fn cancel_pcb(&mut self) {
        if let Some(cancel) = self.pcb_loader.pending.take() {
            cancel.store(true, Ordering::Relaxed);
            self.loading = false;
            self.reload_in_progress = None;
            if let Some(v) = self.viewer.as_mut() {
                if let Some(ui) = &mut v.ui {
                    ui.tools.bar.loading = false;
                }
                v.set_activity(ui::Activity::Idle);
                if self.current_file.is_some() {
                    v.window.set_title(&format!("VTX  ·  {}", v.name));
                } else {
                    v.window.set_title(super::super::EMPTY_TITLE);
                }
                v.window.request_redraw();
            }
        }
    }

    pub(in super::super) fn finish_pcb(
        &mut self,
        token: Arc<AtomicBool>,
        loaded: Loaded<Document>,
    ) {
        // A queued completion can race an explicit cancellation.
        if !self
            .pcb_loader
            .pending
            .as_ref()
            .is_some_and(|id| Arc::ptr_eq(&token, id))
        {
            return;
        }
        self.pcb_loader.pending = None;
        self.loading = false;
        let reload = self.reload_in_progress.take().is_some();
        let Some(v) = &mut self.viewer else { return };
        if let Some(ui) = &mut v.ui {
            ui.tools.bar.loading = false;
        }
        let mut doc = match loaded.result {
            Ok(document) => document,
            Err(error) => {
                v.open_failed(&loaded.name, &error.message);
                v.reveal_now();
                return;
            }
        };
        if reload {
            if let Some(old) = &v.pcb {
                doc.view.restore_navigation(
                    &old.view,
                    old.panel.active(&old.data).scene.board.layers == doc.data.scene.board.layers,
                );
            }
        } else if let Some(path) = self.current_file.take() {
            v.park_for_open(path, self.current_stamp.take());
        }
        self.pcb_loader.cached = doc.data.key.map(|_| doc.data.clone());
        v.interaction.reset();
        v.quad = None;
        v.set_activity(ui::Activity::Idle);
        v.window.set_title(&format!("VTX  ·  {}", loaded.name));
        v.name = loaded.name;
        if let Some(ui) = &mut v.ui {
            if !reload && ui.tools.preferences.store.prefs().remember_files {
                ui.tools.recent.remember(&loaded.path);
            }
            ui.tools
                .markup
                .set_model(loaded.path.clone(), loaded.model_stamp);
        }
        self.current_file = Some(loaded.path);
        self.current_stamp = loaded.model_stamp;
        v.pcb = Some(doc);
        v.scene_dirty = true;
        v.first_frame = Some(loaded.started);
        v.refresh_tabs();
        v.reveal_now();
        self.reset_watch();
    }
}
