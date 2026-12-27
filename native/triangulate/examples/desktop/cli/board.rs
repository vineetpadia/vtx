//! PCB sessions start with just a semantic board. Picking adds a CPU index;
//! only a PNG or an explicit GPU benchmark ever needs an adapter.
use super::super::readback::Readback;
use super::{pcb, render, Options, Result, FORMAT};
use pcb::{query, review, Board, Bounds, Display, Geometry, Gpu, Index, MM};
mod inspect;
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::Instant,
};

pub const HELP: &str = "\
  render       -o PCB.png [--layer F.Cu] [--net GND] [--zoom U4] [--flip] [--size WxH]
  pick         --at X,Y (pixels, repeatable) with the same PCB view options as render
  near         --at X,Y --radius MM [--net NAME] [--layer L] (board mm, not pixels)
  locate       --uuid ID (KiCad item or footprint, including legacy tstamp)
  islands      --connectivity FILE.json [--net NAME [--island N]]
  compare      --before OLD.kicad_pcb [--net NAME] [--layer L] (current file first)
  bench-pcb    offscreen GPU and inspection timings [--size WxH]; use a fresh process
Inspection lists accept --limit N and --offset N. Render/pick also support
--center X,Y --radius MM and --uuid, --connectivity or --before as above.
Render and pick return the same center_mm, px_per_mm and flip transform. A layer
filter isolates it; --net highlights assigned copper across visible layers.
";

#[cfg(test)]
mod tests;

fn ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.
}

pub(super) struct Pcb {
    path: PathBuf,
    board: Board,
    index: Option<Index>,
    gpu: Option<Offscreen>,
    bytes: usize,
    read_ms: f64,
    parse_ms: f64,
}

struct Offscreen {
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: Gpu,
    name: String,
    warnings: Vec<String>,
    buffer_bytes: usize,
    init_ms: f64,
    upload_ms: f64,
}

impl Offscreen {
    fn new(board: &Board, geometry: &Geometry) -> Result<Self> {
        let start = Instant::now();
        let (device, queue, name) = render::initialize(|instance| {
            let adapter = render::adapter(instance, None)?;
            let (device, queue) =
                pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                    label: Some("VTX PCB offscreen"),
                    required_limits: wgpu::Limits::default().using_resolution(adapter.limits()),
                    ..Default::default()
                }))?;
            Ok((device, queue, adapter.get_info().name))
        })?;
        let init_ms = ms(start);
        let start = Instant::now();
        let renderer = Gpu::new(&device, &queue, FORMAT, board, geometry)?;
        queue.submit([]);
        device.poll(wgpu::PollType::Wait)?;
        Ok(Self {
            device,
            queue,
            renderer,
            name,
            warnings: geometry.warnings().to_vec(),
            buffer_bytes: geometry.bytes(),
            init_ms,
            upload_ms: ms(start),
        })
    }
    fn texture(&self, [width, height]: [u32; 2]) -> Result<wgpu::Texture> {
        if width.max(height) > self.device.limits().max_texture_dimension_2d {
            return Err("Image exceeds GPU dimensions".into());
        }
        Ok(self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("PCB view"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        }))
    }
    fn draw(&self, display: &Display, target: &wgpu::Texture) -> wgpu::CommandEncoder {
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let view = target.create_view(&Default::default());
        self.renderer.draw(
            &self.queue,
            &mut encoder,
            &view,
            [target.width(), target.height()],
            display,
        );
        encoder
    }
    fn png(&self, display: &Display, size: [u32; 2], path: &Path) -> Result<()> {
        let texture = self.texture(size)?;
        let pixels = Readback::texture(
            &self.device,
            &self.queue,
            self.draw(display, &texture),
            &texture,
        )
        .wait(&self.device)?;
        // Never open a user-supplied destination for truncation. A .png may
        // even be a hard link or symlink to the input board.
        let temp = path.with_extension(format!("{}.tmp", std::process::id()));
        let file = std::fs::File::create_new(&temp)?;
        let write = || -> Result<()> {
            use image::ImageEncoder;
            let mut out = std::io::BufWriter::new(file);
            image::codecs::png::PngEncoder::new(&mut out).write_image(
                &pixels,
                size[0],
                size[1],
                image::ExtendedColorType::Rgba8,
            )?;
            drop(out.into_inner()?);
            std::fs::rename(&temp, path)?;
            Ok(())
        };
        let result = write();
        if result.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        result
    }
    fn frame(&self, display: &Display, target: &wgpu::Texture) -> Result<f64> {
        let start = Instant::now();
        self.queue.submit([self.draw(display, target).finish()]);
        self.device.poll(wgpu::PollType::Wait)?;
        Ok(ms(start))
    }
}

fn fit(d: &mut Display, b: Bounds, size: [u32; 2]) {
    d.center = [0, 1].map(|i| (b[i] as f64 + b[i + 2] as f64) * 0.5 / MM);
    let [x, y] = [0, 1].map(|i| size[i] as f64 / ((b[i + 2] - b[i]) as f64 / MM).max(1.));
    d.scale = 0.91 * x.min(y);
}

impl Pcb {
    pub(super) fn open(path: &Path) -> Result<Self> {
        let start = Instant::now();
        let input = std::fs::read(path)?;
        let read_ms = ms(start);
        let start = Instant::now();
        let board = pcb::parse(&input, &AtomicBool::new(false))?;
        Ok(Self {
            path: path.to_owned(),
            board,
            index: None,
            gpu: None,
            bytes: input.len(),
            read_ms,
            parse_ms: ms(start),
        })
    }
    pub(super) fn summary(&self, command: &str) -> Value {
        json!({"ok":true,"command":command,"file":self.path,"format":"kicad_pcb","load_ms":self.read_ms+self.parse_ms,"warnings":self.board.warnings})
    }
    pub(super) fn run(&mut self, command: &str, args: &[String]) -> Result<Value> {
        let mut result = match command {
            "render" | "pick" | "bench-pcb" => self.view(command, args)?,
            "near" | "locate" | "islands" | "compare" => self.inspect(command, args)?,
            _ => query::query(&self.board, command, args)?,
        };
        result["file"] = json!(self.path);
        result["format"] = json!("kicad_pcb");
        result["load_ms"] = json!(self.read_ms + self.parse_ms);
        Ok(result)
    }
    fn view(&mut self, command: &str, args: &[String]) -> Result<Value> {
        let bench = command == "bench-pcb";
        let render = command == "render";
        let mut allowed = vec!["--size"];
        if !bench {
            allowed.extend([
                "--net",
                "--layer",
                "--flip",
                "--zoom",
                "--uuid",
                "--center",
                "--radius",
                "--connectivity",
                "--island",
                "--before",
                if render { "--output" } else { "--at" },
            ]);
        }
        let opts = Options::parse_with(command, args, &allowed, false)?;
        if ["--uuid", "--before", "--connectivity"]
            .iter()
            .filter(|s| opts.has(s))
            .count()
            > 1
        {
            return Err("Choose one of --uuid, --before and --connectivity".into());
        }
        if opts.has("--island") && !opts.has("--connectivity") {
            return Err("--island requires --connectivity".into());
        }
        if opts.has("--uuid") && opts.has("--net") {
            return Err("Choose either --uuid or --net".into());
        }
        if opts.has("--zoom") && (opts.has("--center") || opts.has("--uuid")) {
            return Err("Choose one framing target".into());
        }
        if opts.has("--before") {
            return self.comparison(command, &opts);
        }
        self.view_with(command, &opts, None)
    }
    fn view_with(
        &mut self,
        command: &str,
        opts: &Options,
        marks: Option<review::Marks>,
    ) -> Result<Value> {
        let bench = command == "bench-pcb";
        let render = command == "render";
        let size = opts.size()?;
        let out = Path::new(opts.get("--output").unwrap_or_default());
        if render
            && !out
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("png"))
        {
            return Err("render requires -o OUTPUT.png".into());
        }
        if bench && self.index.is_some() {
            return Err("Run bench-pcb on a fresh board before render or pick".into());
        }
        let b = &self.board;
        let mut d = Display::initial(b);
        d.grid = 0.;
        d.flip = opts.has("--flip");
        if let Some(name) = opts.get("--layer") {
            d.active = query::resolve(
                "layer",
                name,
                b.layers.iter().map(String::as_str).enumerate(),
            )?;
            d.visible.fill(false);
            d.visible[d.active] = true;
        }
        if let Some(name) = opts.get("--net") {
            d.highlight = Some(query::resolve(
                "net",
                name,
                b.nets.iter().map(String::as_str).enumerate().skip(1),
            )?);
        }
        let zoom = opts
            .get("--zoom")
            .map(|name| {
                query::resolve(
                    "component",
                    name,
                    b.components
                        .iter()
                        .map(|c| c.reference.as_str())
                        .enumerate(),
                )
            })
            .transpose()?;
        d.marks = marks;
        let mut framing = None;
        let mut overlay = json!({});
        if opts.has("--uuid") || opts.has("--connectivity") {
            if self.index.is_none() {
                self.index = Some(Index::build(b, &AtomicBool::new(false))?);
            }
            let index = self.index.as_ref().unwrap();
            if let Some(uuid) = opts.get("--uuid") {
                let found = review::locate(b, index, uuid)?;
                framing = Some(found.bounds);
                d.marks = Some(review::focus(b, found.ids));
                overlay = json!({"uuid":uuid});
            } else {
                let groups = inspect::islands(b, index, opts, d.highlight)?;
                overlay = inspect::legend(b, &groups);
                d.marks = Some(groups.marks);
            }
        }
        if d.marks.is_some() && !opts.has("--layer") {
            for (i, &mark) in d.marks.as_ref().unwrap().iter().enumerate() {
                if mark != 0 {
                    for &l in &b.objects[i].layers {
                        if opts.has("--uuid") || b.layers[l].ends_with(".Cu") {
                            d.visible[l] = true;
                        }
                    }
                }
            }
        }
        if opts.has("--center") || opts.has("--radius") {
            let circle = review::Circle::parse(
                opts.get("--center").ok_or("Expected --center X,Y")?,
                opts.get("--radius").ok_or("Expected --radius MM")?,
            )?;
            if circle.radius == 0 {
                return Err("Framing radius must be positive".into());
            }
            framing = Some(circle.bounds());
        }
        let cancel = AtomicBool::new(false);
        let mut prepare_ms = 0.;
        if (render || bench) && self.gpu.is_none() {
            let start = Instant::now();
            let geometry = if self.index.is_none() {
                let (index, geometry) = pcb::prepare(b, &cancel)?;
                self.index = Some(index);
                geometry
            } else {
                Geometry::build(b, &cancel)?
            };
            prepare_ms = ms(start);
            self.gpu = Some(Offscreen::new(b, &geometry)?);
        }
        if self.index.is_none() {
            self.index = Some(Index::build(b, &cancel)?);
        }
        let index = self.index.as_ref().unwrap();
        fit(
            &mut d,
            framing.unwrap_or_else(|| {
                zoom.map_or_else(|| index.bounds(), |id| index.component_bounds(id))
            }),
            size,
        );
        if opts.has("--center") {
            let b = framing.unwrap();
            d.scale = (0.91 * size[0].min(size[1]) as f64 * MM / (b[2] - b[0]) as f64).min(MM);
        }
        let mut warnings = b.warnings.clone();
        if let Some(g) = &self.gpu {
            warnings.extend_from_slice(&g.warnings);
        }
        let mut value = json!({"ok":true,"command":command,"size":size,"center_mm":d.center,"px_per_mm":d.scale,"flip":d.flip,"layer":opts.get("--layer"),"net":d.highlight.map(|i|&b.nets[i]),"warnings":warnings});
        if !overlay.as_object().unwrap().is_empty() {
            value["overlay"] = overlay;
        }
        if render {
            self.gpu.as_ref().unwrap().png(&d, size, out)?;
            value["output"] = json!(out);
        } else if bench {
            value["benchmark"] = self.bench(d, size, prepare_ms)?;
        } else {
            let mut hits = vec![];
            for arg in opts.0.get("--at").ok_or("pick requires --at X,Y")? {
                let (x, y) = arg.split_once(',').ok_or("Expected --at X,Y")?;
                let pixel = [x.parse::<u32>()?, y.parse::<u32>()?];
                if pixel[0] >= size[0] || pixel[1] >= size[1] {
                    return Err("Pixel outside image".into());
                }
                let xy = [0, 1].map(|i| {
                    d.center[i]
                        + (pixel[i] as f64 + 0.5 - size[i] as f64 * 0.5) / d.scale
                            * if i == 0 && d.flip { -1. } else { 1. }
                });
                let obj = index
                    .pick(b, &d, xy.map(|x| (x * MM).round() as i64), 0)
                    .map(|id| {
                        let mut row = query::object(b, index, id);
                        if let Some(m) = &d.marks {
                            if m[id] != 0 {
                                row["highlight_rgb"] = json!(review::rgb(m[id]));
                                if opts.has("--before") {
                                    row["revision"] = if m[id] & review::OLD != 0 {
                                        "before"
                                    } else {
                                        "after"
                                    }
                                    .into();
                                }
                            }
                        }
                        row
                    });
                hits.push(json!({"at":pixel,"xy_mm":xy,"object":obj}));
            }
            value["hits"] = json!(hits);
        }
        Ok(value)
    }

    // Fence each sample, including the first. This measures actual completion
    // rather than an artificially fast command encoding / queue submission.
    fn bench(&self, mut d: Display, size: [u32; 2], prepare_ms: f64) -> Result<Value> {
        let g = self.gpu.as_ref().unwrap();
        let b = &self.board;
        let index = self.index.as_ref().unwrap();
        let target = g.texture(size)?;
        let first = g.frame(&d, &target)?;
        let (base, scale) = (d.center, d.scale);
        let mut nav = vec![];
        let mut layers = vec![];
        let mut nets = vec![];
        let copper: Vec<_> = b
            .layers
            .iter()
            .enumerate()
            .filter_map(|(i, n)| n.ends_with(".Cu").then_some(i))
            .collect();
        for i in 0..60 {
            d.scale = scale * 2f64.powf(i as f64 / 20.);
            d.center[0] = base[0] + size[0] as f64 * 0.2 / scale * (i as f64 * 0.12).sin();
            nav.push(g.frame(&d, &target)?);
        }
        d.center = base;
        d.scale = scale;
        if !copper.is_empty() {
            for i in 0..40 {
                let l = copper[i / 2 % copper.len()];
                d.visible[l] = !d.visible[l];
                layers.push(g.frame(&d, &target)?);
            }
        }
        if b.nets.len() > 1 {
            for i in 0..40 {
                d.highlight = (i % 2 == 0).then_some(1 + (i / 2) % (b.nets.len() - 1));
                nets.push(g.frame(&d, &target)?);
            }
        }
        let mut picks = vec![];
        let mut searches = vec![];
        let bounds = index.bounds();
        for i in 0..1000 {
            let p = [0, 1]
                .map(|j| bounds[j] + (bounds[j + 2] - bounds[j]) * (i * [13, 71][j] % 997) / 997);
            let start = Instant::now();
            std::hint::black_box(index.pick(b, &d, p, (3. * MM / scale) as i64));
            picks.push(ms(start));
            if let Some(c) = b.components.get(i as usize % b.components.len().max(1)) {
                let start = Instant::now();
                std::hint::black_box(index.search(b, &c.reference, 20));
                searches.push(ms(start));
            }
        }
        fn stats(mut v: Vec<f64>) -> Value {
            if v.is_empty() {
                return Value::Null;
            }
            v.sort_unstable_by(f64::total_cmp);
            json!({"n":v.len(),"p50":v[v.len()/2],"p95":v[(v.len()*95).div_ceil(100)-1],"max":v.last()})
        }
        Ok(
            json!({"adapter":g.name,"release":!cfg!(debug_assertions),"file_bytes":self.bytes,"geometry_buffer_bytes":g.buffer_bytes,"objects":b.objects.len(),
            "ms":{"read":self.read_ms,"parse":self.parse_ms,"geometry_and_index":prepare_ms,"device":g.init_ms,"upload_and_pipelines":g.upload_ms,"first_offscreen_frame":first,
            "navigation":stats(nav),"visibility":stats(layers),"net_highlight":stats(nets),"pick":stats(picks),"search":stats(searches)}}),
        )
    }
}
