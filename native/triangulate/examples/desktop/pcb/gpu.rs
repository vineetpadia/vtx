//! Retained PCB renderer. The loader builds immutable instance streams; the
//! render thread uploads each page once. Frames only change a camera, filter
//! IDs and a color per distinct (layer set, kind), never per object or point.
use super::{color, review, Board, Display, Kind, Pt, Shape, MM};
use bytemuck::{Pod, Zeroable};
use std::{
    mem::size_of,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};
use wgpu::util::DeviceExt;

mod fill;
pub(super) mod font;
mod geometry;
#[cfg(test)]
mod tests;
pub use geometry::Geometry;
use geometry::{Aabb, Block, Rectangle, Sector, Space, Stream, Strip, Stroke, BLOCK, PAGE};

fn check(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err("Cancelled".into())
    } else {
        Ok(())
    }
}

const PHASES: usize = 5; // ordinary, highlights, selected object, drills, previous revision
const REVIEW: u32 = u32::MAX; // never a net ID
const STRIDE: usize = 256;
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Camera {
    center: [i32; 2],
    pan: [f32; 2],
    clip: [f32; 2],
    zoom: f32,
    opacity: f32,
    half_screen: [f32; 2],
    grid_shift: [f32; 2],
    background: [f32; 4],
    hole: [f32; 4],
    rim: [f32; 4],
    dots: [f32; 4],
    net_color: [f32; 4],
    focus_color: [f32; 4],
    phase: u32,
    kinds: u32,
    net: u32,
    selected: u32,
}

fn rgba(rgb: [u8; 3], srgb: bool) -> [f32; 4] {
    // The palette is sRGB. Decode only when the attachment will encode it.
    let [r, g, b] = rgb.map(|v| {
        let c = v as f32 / 255.;
        if !srgb {
            c
        } else if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    });
    [r, g, b, 1.]
}

impl Camera {
    fn new(space: Space, size: [u32; 2], d: &Display, srgb: bool) -> (Self, Aabb) {
        let zoom = d.scale * space.unit / MM;
        let flip = if d.flip { -1. } else { 1. };
        let half_screen = size.map(|n| n as f32 * 0.5);
        let world = [0, 1].map(|j| (d.center[j] * MM - space.origin[j]) / space.unit);
        let center = world.map(|v| v.round().clamp(-1e9, 1e9) as i32);
        let pan = [0, 1].map(|j| ((center[j] as f64 - world[j]) * zoom) as f32);
        let mut viewport = [0.; 4];
        for j in 0..2 {
            // Include AA fringes and the outward rounding of f32 block bounds.
            let extent = (half_screen[j] as f64 + 2.) / zoom + 256.;
            viewport[j] = (world[j] - extent) as f32;
            viewport[j + 2] = (world[j] + extent) as f32;
        }
        let mut grid_shift = [0.; 2];
        let mut dots = rgba([88, 107, 128], srgb);
        dots[3] = 0.;
        if d.grid > 0. && d.grid.is_finite() {
            // Hide subdivisions (never invent intermediate snap spacing) as
            // they get too small. Reduce the phase in double precision on CPU.
            let mut spacing = d.grid;
            while spacing * d.scale < 8. {
                spacing *= 5.;
            }
            dots[3] = (spacing * d.scale) as f32;
            grid_shift = d
                .center
                .map(|c| ((c - (c / (spacing * 5.)).round() * spacing * 5.) * d.scale) as f32);
            grid_shift[0] *= flip;
        }
        let kinds = d
            .kinds
            .iter()
            .enumerate()
            .fold(0, |bits, (i, &on)| bits | ((on as u32) << i));
        let camera = Self {
            center,
            pan,
            clip: [flip / half_screen[0], -1. / half_screen[1]],
            zoom: zoom as f32,
            opacity: d.opacity.clamp(0., 1.),
            half_screen,
            grid_shift,
            background: rgba([18, 23, 31], srgb),
            // Holes are not board, but not empty canvas either.
            hole: rgba([54, 64, 78], srgb),
            rim: rgba([186, 197, 211], srgb),
            dots,
            net_color: rgba([255, 213, 62], srgb),
            focus_color: rgba([95, 255, 247], srgb),
            phase: 0,
            kinds,
            net: if d.marks.is_some() {
                REVIEW
            } else {
                d.highlight.unwrap_or(0) as u32
            },
            selected: d.selected.map_or(u32::MAX, |v| v as u32),
        };
        (camera, viewport)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Draw {
    Fill,
    Rect,
    Line,
    Arc,
    Drill,
}
struct Page {
    draw: Draw,
    buffer: wgpu::Buffer,
    count: u32,
    blocks: Vec<Block>,
}
struct Group {
    kind: Kind,
    layers: Vec<usize>,
    bare: Vec<usize>,
    pages: Vec<Page>,
}
impl Group {
    fn upload<T: Pod>(&mut self, device: &wgpu::Device, draw: Draw, stream: &Stream<T>) {
        for (data, blocks) in stream
            .data
            .chunks(PAGE)
            .zip(stream.blocks.chunks(PAGE / BLOCK))
        {
            let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("PCB retained instances"),
                contents: bytemuck::cast_slice(data),
                usage: wgpu::BufferUsages::VERTEX,
            });
            self.pages.push(Page {
                draw,
                buffer,
                count: data.len() as u32,
                blocks: blocks.to_vec(),
            });
        }
    }

    // Same single-layer choice as Display::layer, evaluated once per group,
    // including through pads with many copper/mask memberships.
    fn layer(&self, d: &Display) -> Option<usize> {
        d.pick(&self.layers, &self.bare)
    }

    fn priority(&self) -> u8 {
        match self.kind {
            Kind::Zone => 0,
            // Within the copper group, paint the active layer last so an
            // inactive pad cannot cover a foreground trace on another layer.
            Kind::Track | Kind::Pad | Kind::Via => 1,
            Kind::Graphic | Kind::Footprint => 2,
            Kind::Text => 3,
        }
    }
}

impl Block {
    fn visible(&self, view: Aabb, camera: &Camera) -> bool {
        let b = self.bounds;
        b[0] <= view[2]
            && b[2] >= view[0]
            && b[1] <= view[3]
            && b[3] >= view[1]
            && match camera.phase {
                1 => camera.net == REVIEW || self.nets & (1u64 << (camera.net & 63)) != 0,
                2 => self.ids[0] <= camera.selected && camera.selected <= self.ids[1],
                _ => true,
            }
    }
}
impl Page {
    fn paint(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        pipeline: &wgpu::RenderPipeline,
        view: Aabb,
        camera: &Camera,
    ) {
        let mut bound = false;
        let mut i = 0;
        // Coalesce adjacent visible blocks. At fit zoom this is just one draw
        // per stream, not thousands of draw calls or an object visibility list.
        while i < self.blocks.len() {
            if !self.blocks[i].visible(view, camera) {
                i += 1;
                continue;
            }
            if !bound {
                pass.set_pipeline(pipeline);
                pass.set_vertex_buffer(0, self.buffer.slice(..));
                bound = true;
            }
            let start = i;
            i += 1;
            while i < self.blocks.len() && self.blocks[i].visible(view, camera) {
                i += 1;
            }
            pass.draw(
                0..4,
                (start * BLOCK) as u32..self.count.min((i * BLOCK) as u32),
            );
        }
    }
}

pub struct Gpu {
    space: Space,
    palette: Vec<[f32; 4]>,
    groups: Vec<Group>,
    records: Arc<Vec<[u32; 2]>>,
    camera: wgpu::Buffer,
    colors: wgpu::Buffer,
    marks: wgpu::Buffer,
    last_marks: Mutex<Option<(review::Marks, bool)>>,
    bindings: wgpu::BindGroup,
    grid: wgpu::RenderPipeline,
    fill: wgpu::RenderPipeline,
    rect: wgpu::RenderPipeline,
    line: wgpu::RenderPipeline,
    arc: wgpu::RenderPipeline,
    format: wgpu::TextureFormat,
    device: wgpu::Device,
    samples: u32,
    multisample: Mutex<Option<([u32; 2], wgpu::TextureView)>>,
}
impl Gpu {
    pub fn new(
        device: &wgpu::Device,
        _queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
        board: &Board,
        geometry: &Geometry,
    ) -> Result<Self, String> {
        Self::upload(device, format, board, geometry)
    }

    pub(super) fn comparison(&self, board: &Board, geometry: &Geometry) -> Result<Self, String> {
        Self::upload(&self.device, self.format, board, geometry)
    }

    fn upload(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        board: &Board,
        geometry: &Geometry,
    ) -> Result<Self, String> {
        let limits = device.limits();
        let record_bytes = geometry.records.len().max(1) * 8;
        let color_bytes = geometry.buckets.len().max(1) * 16;
        if record_bytes.max(color_bytes) > limits.max_storage_buffer_binding_size as usize
            || PAGE * size_of::<Rectangle>() > limits.max_buffer_size as usize
            || STRIDE % limits.min_uniform_buffer_offset_alignment as usize != 0
        {
            return Err("PCB exceeds GPU buffer limits; no partial geometry uploaded".into());
        }
        if geometry.records.len() != board.objects.len() {
            return Err("PCB geometry does not belong to this board".into());
        }
        let flags = format.guaranteed_format_features(device.features()).flags;
        if !flags.contains(wgpu::TextureFormatFeatureFlags::BLENDABLE) {
            return Err(format!("PCB target {:?} is not blendable", format));
        }
        // Strokes/rectangles/arcs have analytic AA. Use multisampling as well
        // for hard polygon boundaries; resolve into the single-sampled view.
        let samples = if geometry.buckets.iter().any(|g| !g.fills.data.is_empty())
            && flags.sample_count_supported(4)
            && flags.contains(wgpu::TextureFormatFeatureFlags::MULTISAMPLE_RESOLVE)
        {
            4
        } else {
            1
        };
        let records = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("PCB object metadata"),
            contents: if geometry.records.is_empty() {
                &[0; 8]
            } else {
                bytemuck::cast_slice(&geometry.records)
            },
            usage: wgpu::BufferUsages::STORAGE,
        });
        let marks = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("PCB inspection overlay"),
            size: (record_bytes / 2) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let colors = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("PCB layer filters"),
            size: color_bytes as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let camera = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("PCB camera"),
            size: (PHASES * STRIDE) as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: if binding == 0 {
                wgpu::ShaderStages::VERTEX_FRAGMENT
            } else {
                wgpu::ShaderStages::VERTEX
            },
            ty: wgpu::BindingType::Buffer {
                ty: if binding == 0 {
                    wgpu::BufferBindingType::Uniform
                } else {
                    wgpu::BufferBindingType::Storage { read_only: true }
                },
                has_dynamic_offset: binding == 0,
                min_binding_size: None,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("PCB bindings"),
            entries: &[entry(0), entry(1), entry(2), entry(3)],
        });
        let bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("PCB retained state"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &camera,
                        offset: 0,
                        size: wgpu::BufferSize::new(size_of::<Camera>() as u64),
                    }),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: records.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: colors.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: marks.as_entire_binding(),
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("PCB pipeline layout"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("PCB"),
            source: wgpu::ShaderSource::Wgsl(include_str!("gpu/board.wgsl").into()),
        });
        let pipeline = |vs: &str, fs: &str, stride: usize, attrs: &[wgpu::VertexAttribute]| {
            let buffers = [wgpu::VertexBufferLayout {
                array_stride: stride as u64,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: attrs,
            }];
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(vs),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(vs),
                    compilation_options: Default::default(),
                    buffers: if stride == 0 { &[] } else { &buffers },
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: wgpu::MultisampleState {
                    count: samples,
                    ..Default::default()
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fs),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview: None,
                cache: None,
            })
        };
        let grid = pipeline("grid_vs", "grid_fs", 0, &[]);
        let fill = pipeline(
            "fill_vs",
            "fill_fs",
            size_of::<Strip>(),
            &wgpu::vertex_attr_array![0=>Sint32x3,1=>Sint32x3,2=>Uint32],
        );
        let rect = pipeline(
            "rect_vs",
            "box_fs",
            size_of::<Rectangle>(),
            &wgpu::vertex_attr_array![0=>Sint32x2,1=>Float32x2,2=>Float32x2,3=>Float32,4=>Uint32],
        );
        let line = pipeline(
            "line_vs",
            "box_fs",
            size_of::<Stroke>(),
            &wgpu::vertex_attr_array![0=>Sint32x2,1=>Sint32x2,2=>Float32,3=>Uint32],
        );
        let arc = pipeline(
            "arc_vs",
            "arc_fs",
            size_of::<Sector>(),
            &wgpu::vertex_attr_array![0=>Sint32x2,1=>Sint32x2,2=>Float32,3=>Float32,4=>Uint32,5=>Uint32],
        );
        let mut groups = Vec::with_capacity(geometry.buckets.len());
        for b in &geometry.buckets {
            let mut group = Group {
                kind: b.kind,
                layers: b.layers.clone(),
                bare: b.bare.clone(),
                pages: Vec::new(),
            };
            group.upload(device, Draw::Fill, &b.fills);
            group.upload(device, Draw::Rect, &b.rects);
            group.upload(device, Draw::Line, &b.lines);
            group.upload(device, Draw::Arc, &b.arcs);
            group.upload(device, Draw::Drill, &b.drills);
            groups.push(group);
        }
        let palette = board
            .layers
            .iter()
            .map(|name| rgba(color(name), format.is_srgb()))
            .collect();
        Ok(Self {
            space: geometry.space,
            groups,
            records: geometry.records.clone(),
            palette,
            camera,
            colors,
            marks,
            last_marks: Mutex::new(None),
            bindings,
            grid,
            fill,
            rect,
            line,
            arc,
            format,
            device: device.clone(),
            samples,
            multisample: Mutex::new(None),
        })
    }

    fn attachment(&self, size: [u32; 2]) -> Option<wgpu::TextureView> {
        if self.samples == 1 {
            return None;
        }
        let mut cache = self.multisample.lock().unwrap();
        if let Some((old, view)) = cache.as_ref() {
            if *old == size {
                return Some(view.clone());
            }
        }
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("PCB AA resolve"),
            size: wgpu::Extent3d {
                width: size[0],
                height: size[1],
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: self.samples,
            dimension: wgpu::TextureDimension::D2,
            format: self.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        *cache = Some((size, view.clone()));
        Some(view)
    }

    // Only upload the separate annotation stream when the selection set
    // changes. Cached tabs can share this GPU but have independent overlays.
    fn review(&self, queue: &wgpu::Queue, d: &Display) -> bool {
        let Some(marks) = &d.marks else { return false };
        let mut last = self.last_marks.lock().unwrap();
        if let Some((prev, old)) = &*last {
            if Arc::ptr_eq(prev, marks) {
                return *old;
            }
        }
        assert_eq!(marks.len(), self.records.len());
        let mut old = false;
        let colors: Vec<u32> = marks
            .iter()
            .map(|&m| {
                if m == 0 {
                    return 0;
                }
                old |= m & review::OLD != 0;
                let [r, g, b, _] =
                    rgba(review::rgb(m), self.format.is_srgb()).map(|v| (v * 255.).round() as u8);
                u32::from_le_bytes([r, g, b, (m >> 24) as u8])
            })
            .collect();
        if !colors.is_empty() {
            queue.write_buffer(&self.marks, 0, bytemuck::cast_slice(&colors));
        }
        *last = Some((marks.clone(), old));
        old
    }

    pub fn draw(
        &self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        size: [u32; 2],
        display: &Display,
    ) {
        if size.contains(&0) || !display.scale.is_finite() || display.scale <= 0. {
            return;
        }
        let ghosts = self.review(queue, display);
        let (mut camera, view) = Camera::new(self.space, size, display, self.format.is_srgb());
        let mut uniforms = [0u8; PHASES * STRIDE];
        for (i, dst) in uniforms.chunks_exact_mut(STRIDE).enumerate() {
            camera.phase = i as u32;
            dst[..size_of::<Camera>()].copy_from_slice(bytemuck::bytes_of(&camera));
        }
        queue.write_buffer(&self.camera, 0, &uniforms);
        let mut colors = vec![[0.; 4]; self.groups.len()];
        let mut order = Vec::with_capacity(self.groups.len());
        for (id, group) in self.groups.iter().enumerate() {
            let Some(layer) = group.layer(display) else {
                continue;
            };
            let active = layer == display.active;
            let mut c = self.palette[layer];
            if !active {
                c[3] = if display.dim { 0.18 } else { 0.78 };
            }
            // Removed rings: only the drill pass applies, with a negative
            // alpha to outline holes that have no copper to highlight.
            let bare = group.bare.contains(&layer);
            if bare {
                c[3] = -c[3];
            }
            colors[id] = c;
            if display.kinds[group.kind as usize] {
                order.push((
                    group.priority(),
                    active,
                    std::cmp::Reverse(layer),
                    group.kind as u32,
                    id,
                    bare,
                ));
            }
        }
        if !colors.is_empty() {
            queue.write_buffer(&self.colors, 0, bytemuck::cast_slice(&colors));
        }
        order.sort_unstable();
        let selected_group = self
            .records
            .get(camera.selected as usize)
            .map(|r| (r[1] >> 3) as usize);
        let aa = self.attachment(size);
        let [r, g, b, a] = camera.background.map(f64::from);
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("PCB"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: aa.as_ref().unwrap_or(target),
                depth_slice: None,
                resolve_target: aa.as_ref().map(|_| target),
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color { r, g, b, a }),
                    store: if aa.is_some() {
                        wgpu::StoreOp::Discard
                    } else {
                        wgpu::StoreOp::Store
                    },
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        for phase in [0, 4, 1, 2, 3] {
            if (phase == 4 && !ghosts)
                || (phase == 1 && camera.net == 0)
                || (phase == 2 && selected_group.is_none())
            {
                continue;
            }
            camera.phase = phase;
            pass.set_bind_group(0, &self.bindings, &[phase * STRIDE as u32]);
            if phase == 0 && camera.dots[3] > 0. {
                pass.set_pipeline(&self.grid);
                pass.draw(0..3, 0..1);
            }
            for &(_, _, _, _, id, bare) in &order {
                if (phase == 2 && selected_group != Some(id)) || (phase != 3 && bare) {
                    continue;
                }
                for page in &self.groups[id].pages {
                    if (phase == 3) != (page.draw == Draw::Drill) {
                        continue;
                    }
                    let pipeline = match page.draw {
                        Draw::Fill => &self.fill,
                        Draw::Rect => &self.rect,
                        Draw::Line | Draw::Drill => &self.line,
                        Draw::Arc => &self.arc,
                    };
                    page.paint(&mut pass, pipeline, view, &camera);
                }
            }
        }
    }
}
