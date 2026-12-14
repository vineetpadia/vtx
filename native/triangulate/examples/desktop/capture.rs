//! One on-demand viewport readback at a time. Compose and encode files off-thread.
use super::{
    camera::Camera, model::Scene, readback::Readback, render::Renderer, report::Report, ui::Tools,
    Result,
};
use std::{path::PathBuf, sync::mpsc, thread};
#[cfg(any(test, not(feature = "packaged-desktop")))]
use std::{
    path::Path,
    time::{Duration, Instant},
};

#[derive(Clone, Copy)]
pub enum Request {
    Copy,
    Save,
}

#[derive(Default)]
pub struct Capture {
    pending: Option<Pending>,
}

enum Target {
    Clipboard,
    Png(PathBuf),
    Review(PathBuf, bool, Box<Report>),
}

fn save_path(name: &str, description: &str, extension: &str) -> Result<Option<PathBuf>> {
    let Some(mut path) = rfd::FileDialog::new()
        .add_filter(description, &[extension])
        .set_file_name(name)
        .save_file()
    else {
        return Ok(None);
    };
    if path.extension().is_none() {
        path.set_extension(extension);
        if path.exists() {
            return Err("File already exists. Select the file to replace it.".into());
        }
    }
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case(extension))
    {
        return Err(format!("Choose a file with a .{extension} extension").into());
    }
    Ok(Some(path))
}

enum Pending {
    Reading {
        readback: Readback,
        size: [u32; 2],
        bgra: bool,
        target: Target,
    },
    Writing(mpsc::Receiver<std::result::Result<String, String>>),
}

impl Capture {
    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }

    pub fn start(
        &mut self,
        request: Request,
        renderer: &Renderer,
        scene: &Scene,
        camera: &Camera,
        size: [u32; 2],
    ) -> Result<()> {
        if self.busy() {
            return Err("A viewport capture is already in progress".into());
        }
        let target = match request {
            Request::Copy => Target::Clipboard,
            Request::Save => {
                let Some(path) = save_path("Viewport.png", "PNG image", "png")? else {
                    return Ok(());
                };
                Target::Png(path)
            }
        };
        self.begin(renderer, scene, camera, size, target)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn report(
        &mut self,
        pdf: bool,
        renderer: &Renderer,
        scene: &Scene,
        camera: &Camera,
        size: [u32; 2],
        model_name: &str,
        tools: &Tools,
    ) -> Result<()> {
        if self.busy() {
            return Err("A viewport capture is already in progress".into());
        }
        let path = if pdf {
            save_path("Review.pdf", "PDF review", "pdf")?
        } else {
            save_path("Review.png", "Annotated PNG", "png")?
        };
        let Some(path) = path else { return Ok(()) };
        let report = Report::snapshot(scene, camera, size, model_name, tools)?;
        self.begin(
            renderer,
            scene,
            camera,
            size,
            Target::Review(path, pdf, Box::new(report)),
        )
    }

    fn begin(
        &mut self,
        renderer: &Renderer,
        scene: &Scene,
        camera: &Camera,
        size: [u32; 2],
        target: Target,
    ) -> Result<()> {
        let (readback, bgra) = renderer.read_view(scene, camera, size)?;
        self.pending = Some(Pending::Reading {
            readback,
            size,
            bgra,
            target,
        });
        Ok(())
    }

    pub fn poll(&mut self, device: &wgpu::Device, ctx: &egui::Context) -> Option<String> {
        match self.advance(device, ctx) {
            Ok(message) => message,
            Err(error) => Some(format!("Viewport capture failed: {error}")),
        }
    }

    fn advance(&mut self, device: &wgpu::Device, ctx: &egui::Context) -> Result<Option<String>> {
        match self.pending.take() {
            None => return Ok(None),
            Some(Pending::Writing(rx)) => match rx.try_recv() {
                Ok(result) => return Ok(Some(result?)),
                Err(mpsc::TryRecvError::Empty) => self.pending = Some(Pending::Writing(rx)),
                Err(error) => return Err(error.into()),
            },
            Some(Pending::Reading {
                readback,
                size,
                bgra,
                target,
            }) => {
                let Some(mut pixels) = readback.try_take(device)? else {
                    self.pending = Some(Pending::Reading {
                        readback,
                        size,
                        bgra,
                        target,
                    });
                    return Ok(None);
                };
                let rgba = move || {
                    if bgra {
                        for pixel in pixels.chunks_exact_mut(4) {
                            pixel.swap(0, 2);
                        }
                    }
                    pixels
                };
                let (path, report) = match target {
                    Target::Clipboard => {
                        let image = egui::ColorImage::from_rgba_unmultiplied(
                            size.map(|v| v as usize),
                            &rgba(),
                        );
                        ctx.copy_image(image);
                        return Ok(Some("Viewport copied to clipboard".into()));
                    }
                    Target::Png(path) => (path, None),
                    Target::Review(path, pdf, report) => (path, Some((pdf, report))),
                };
                let (tx, rx) = mpsc::channel();
                thread::Builder::new()
                    .name("viewport-export".into())
                    .spawn(move || {
                        let result = if let Some((pdf, report)) = report {
                            report.write(&path, pdf, rgba()).map(|()| "review")
                        } else {
                            image::save_buffer_with_format(
                                &path,
                                &rgba(),
                                size[0],
                                size[1],
                                image::ColorType::Rgba8,
                                image::ImageFormat::Png,
                            )
                            .map(|()| "viewport")
                            .map_err(Into::into)
                        }
                        .map(|kind| format!("Saved {kind} to {}", path.display()))
                        .map_err(|error| error.to_string());
                        let _ = tx.send(result);
                    })?;
                self.pending = Some(Pending::Writing(rx));
            }
        }
        Ok(None)
    }

    #[cfg(any(test, not(feature = "packaged-desktop")))]
    fn finish(&mut self, renderer: &Renderer, ctx: &egui::Context) -> Result<()> {
        let start = Instant::now();
        while self.busy() {
            self.advance(&renderer.uploader.device, ctx)?;
            if start.elapsed() > Duration::from_secs(30) {
                return Err("Viewport capture timed out".into());
            }
            thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }
}

/// Exercise the review writer and asynchronous capture path without a dialog.
#[cfg(any(test, not(feature = "packaged-desktop")))]
pub fn check_report(
    renderer: &Renderer,
    scene: &Scene,
    camera: &Camera,
    size: [u32; 2],
    output: &Path,
    tools: &Tools,
) -> Result<()> {
    let ctx = egui::Context::default();
    let mut capture = Capture::default();
    if output
        .extension()
        .is_some_and(|s| s.eq_ignore_ascii_case("pdf"))
    {
        return Err("Choose a PNG path for the review check".into());
    }
    let name = tools
        .markup
        .identity()
        .and_then(|(path, _, _)| path.file_name())
        .or_else(|| output.file_stem())
        .and_then(|s| s.to_str())
        .unwrap_or("Model");
    for pdf in [false, true] {
        let path = if pdf {
            output.with_extension("pdf")
        } else {
            output.to_owned()
        };
        let report = Report::snapshot(scene, camera, size, name, tools)?;
        capture.begin(
            renderer,
            scene,
            camera,
            size,
            Target::Review(path, pdf, Box::new(report)),
        )?;
        capture.finish(renderer, &ctx)?;
    }
    Ok(())
}

/// Exercise both destinations without a native dialog or clipboard integration.
#[cfg(any(test, not(feature = "packaged-desktop")))]
pub(super) fn check(
    renderer: &Renderer,
    scene: &Scene,
    camera: &Camera,
    size: [u32; 2],
    output: &Path,
    reference: &[u8],
) -> Result<()> {
    let ctx = egui::Context::default();
    let mut capture = Capture::default();
    capture.begin(
        renderer,
        scene,
        camera,
        size,
        Target::Png(output.to_owned()),
    )?;
    capture.finish(renderer, &ctx)?;
    let png = image::open(output)?.into_rgba8();
    if png.dimensions() != (size[0], size[1]) || png.as_raw().as_slice() != reference {
        return Err("Saved PNG does not match the clean viewport".into());
    }
    capture.start(Request::Copy, renderer, scene, camera, size)?;
    capture.finish(renderer, &ctx)?;
    let expected = egui::ColorImage::from_rgba_unmultiplied(size.map(|v| v as usize), reference);
    if !ctx.output(|out| {
        out.commands
            .iter()
            .any(|cmd| matches!(cmd, egui::OutputCommand::CopyImage(image) if image == &expected))
    }) {
        return Err("Clipboard image does not match the clean viewport".into());
    }
    Ok(())
}
