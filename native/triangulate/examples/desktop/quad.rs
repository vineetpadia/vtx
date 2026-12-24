//! Four linked views in one window: Top and 3D above Front and Right. The three
//! orthographic views share one scale and target, so they line up like a drawing.
use super::{
    camera::{aspect, Camera},
    model::Scene,
    parts,
    render::Renderer,
};

/// Row by row. The 3D pane uses the document's own camera.
pub const PANES: [&str; 4] = ["Top", "3D", "Front", "Right"];
pub const FREE: usize = 1;
const GAP: u32 = 2;

/// Pane rectangles `[x, y, width, height]` in the pixels of `canvas`.
pub fn panes([x, y, w, h]: [u32; 4]) -> [[u32; 4]; 4] {
    let (pw, ph) = ((w.saturating_sub(GAP) / 2).max(1), (h.saturating_sub(GAP) / 2).max(1));
    std::array::from_fn(|i| {
        let (column, row) = (i as u32 % 2, i as u32 / 2);
        [x + column * (pw + GAP), y + row * (ph + GAP), pw, ph]
    })
}

pub fn pane_camera(pane: usize, main: &Camera, pan: [f32; 3], zoom: f32) -> Camera {
    match main.view(PANES[pane]) {
        Some(rotation) if pane != FREE => Camera { rotation, orthographic: true, pan, zoom, ..main.clone() },
        _ => main.clone(),
    }
}

/// The largest shared framing at which `bounds` fits all three drawing views.
pub fn fit(scene: &Scene, main: &Camera, bounds: [[f32; 3]; 2], aspect: f32) -> ([f32; 3], f32) {
    let framings = [0, 2, 3].map(|pane| {
        let mut camera = pane_camera(pane, main, [0.; 3], 1.);
        camera.fit_bounds(scene, bounds, aspect);
        (camera.pan, camera.zoom)
    });
    IntoIterator::into_iter(framings)
        .reduce(|a, b| if b.1 < a.1 { b } else { a })
        .unwrap()
}

fn seen(main: &Camera) -> ([f32; 3], f32, [f32; 4]) {
    (main.pan, main.zoom, main.base.coords.into())
}

struct Targets {
    size: [u32; 2],
    pane: [u32; 2],
    atlas: wgpu::Texture,
    color: wgpu::Texture,
    depth: wgpu::TextureView,
    group: wgpu::BindGroup,
}

pub struct Quad {
    pipeline: wgpu::RenderPipeline,
    targets: Option<Targets>,
    canvas: [u32; 4],
    pan: [f32; 3],
    zoom: f32,
    /// The document framing last seen; a change made elsewhere (Fit, Zoom to
    /// selection, Undo) also reframes the drawing views.
    seen: Option<([f32; 3], f32, [f32; 4])>,
    stale: [bool; 4],
    /// The pane a drag started in keeps it, even across a divider.
    pub active: usize,
}

impl Quad {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("VTX four views"),
            source: wgpu::ShaderSource::Wgsl(
                "@group(0) @binding(0) var image: texture_2d<f32>;
                @vertex fn vertex(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
                    return vec4(f32((index << 1u) & 2u) * 2.0 - 1.0, 1.0 - f32(index & 2u) * 2.0, 0.0, 1.0);
                }
                @fragment fn fragment(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
                    return textureLoad(image, vec2<i32>(at.xy), 0);
                }"
                .into(),
            ),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("VTX four views"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vertex"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fragment"),
                targets: &[Some(format.into())],
                compilation_options: Default::default(),
            }),
            multiview: None,
            cache: None,
        });
        Self { pipeline, targets: None, canvas: [0, 0, 1, 1], pan: [0.; 3], zoom: 1., seen: None, stale: [true; 4], active: FREE }
    }

    /// Returns whether the canvas changed, which redraws every pane.
    pub fn set_canvas(&mut self, canvas: [u32; 4]) -> bool {
        let changed = self.canvas != canvas;
        if changed {
            self.canvas = canvas;
            self.invalidate();
        }
        changed
    }

    pub fn pane_size(&self) -> [u32; 2] {
        let [_, _, w, h] = panes(self.canvas)[0];
        [w, h]
    }

    pub fn invalidate(&mut self) {
        self.stale = [true; 4];
    }

    /// A new model: forget the framing of the previous one.
    pub fn reset(&mut self) {
        self.seen = None;
        self.invalidate();
    }

    /// The pane under a surface pixel, and the position inside it.
    pub fn at(&self, [x, y]: [f32; 2]) -> Option<(usize, [f32; 2])> {
        panes(self.canvas).iter().enumerate().find_map(|(i, &[px, py, w, h])| {
            let local = [x - px as f32, y - py as f32];
            (local[0] >= 0. && local[1] >= 0. && local[0] < w as f32 && local[1] < h as f32).then_some((i, local))
        })
    }

    pub fn camera(&self, pane: usize, main: &Camera) -> Camera {
        pane_camera(pane, main, self.pan, self.zoom)
    }

    /// Take back a camera moved in one pane, and redraw only what it affects.
    pub fn moved(&mut self, pane: usize, camera: Camera, main: &mut Camera) {
        if pane == FREE {
            self.seen = Some(seen(&camera));
            *main = camera;
            self.stale[FREE] = true;
        } else {
            (self.pan, self.zoom) = (camera.pan, camera.zoom);
            for pane in [0, 2, 3] {
                self.stale[pane] = true;
            }
        }
    }

    fn reframe(&mut self, scene: &Scene, main: &Camera) {
        if self.seen == Some(seen(main)) {
            return;
        }
        let selected = scene.parts_review.state().selected();
        // The first framing always shows the whole model.
        let bounds = selected
            .filter(|_| self.seen.is_some())
            .and_then(|id| parts::component_bounds(scene, id, main))
            .unwrap_or_else(|| scene.exploded_bounds(main.explode, main.legacy_explode));
        (self.pan, self.zoom) = fit(scene, main, bounds, aspect(self.pane_size()));
        self.seen = Some(seen(main));
        self.invalidate();
    }

    fn allocate(&mut self, renderer: &Renderer, size: [u32; 2], light: bool) {
        let pane = self.pane_size();
        if self.targets.as_ref().is_some_and(|t| t.size == size && t.pane == pane) {
            return;
        }
        self.targets = None;
        self.invalidate();
        let device = &renderer.uploader.device;
        let format = renderer.format();
        let texture = |label, [width, height]: [u32; 2], usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | usage,
                view_formats: &[],
            })
        };
        let atlas = texture("VTX four views", size, wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST);
        let view = atlas.create_view(&Default::default());
        // Clearing paints the dividers; panes are copied over the rest.
        let mut encoder = device.create_command_encoder(&Default::default());
        let line = if light { 0.72 } else { 0.08 };
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("VTX four view dividers"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color { r: line, g: line, b: line, a: 1. }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        renderer.uploader.queue.submit([encoder.finish()]);
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("VTX four views"),
            layout: &self.pipeline.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) }],
        });
        self.targets = Some(Targets {
            size,
            pane,
            atlas,
            color: texture("VTX view pane", pane, wgpu::TextureUsages::COPY_SRC),
            depth: renderer.depth(pane[0], pane[1]),
            group,
        });
    }

    /// Leaves this pane's camera on the GPU, ready for a surface pick.
    pub fn render(&self, renderer: &Renderer, scene: &Scene, main: &Camera, pane: usize, keep: bool) {
        let Some(t) = &self.targets else { return };
        let mut encoder = renderer.uploader.device.create_command_encoder(&Default::default());
        let view = t.color.create_view(&Default::default());
        renderer.draw(&mut encoder, &view, &t.depth, Some(scene), &self.camera(pane, main), aspect(t.pane), t.pane);
        let [x, y, width, height] = panes(self.canvas)[pane];
        if keep && x + width <= t.size[0] && y + height <= t.size[1] {
            encoder.copy_texture_to_texture(
                t.color.as_image_copy(),
                wgpu::TexelCopyTextureInfo { origin: wgpu::Origin3d { x, y, z: 0 }, ..t.atlas.as_image_copy() },
                wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            );
        }
        // Each draw rewrites the shared camera buffer, so submit one at a time.
        renderer.uploader.queue.submit([encoder.finish()]);
    }

    /// Redraw stale panes, then place all four on `target`.
    pub fn draw(
        &mut self,
        renderer: &Renderer,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        size: [u32; 2],
        scene: &Scene,
        main: &Camera,
    ) {
        self.reframe(scene, main);
        self.allocate(renderer, size, main.light_background);
        for pane in 0..4 {
            if std::mem::take(&mut self.stale[pane]) {
                self.render(renderer, scene, main, pane, true);
            }
        }
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("VTX four views"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
            })],
            ..Default::default()
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.targets.as_ref().unwrap().group, &[]);
        pass.draw(0..3, 0..1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panes_tile_the_canvas_without_overlap() {
        for canvas in [[0, 0, 1001, 701], [298, 48, 800, 600], [0, 0, 1, 1]] {
            let [a, b, c, d] = panes(canvas);
            assert_eq!([a[2], a[3]], [d[2], d[3]]);
            assert!(a[0] + a[2] < b[0] && a[1] + a[3] < c[1]);
            assert_eq!([b[0], c[1]], [d[0], d[1]]);
            if canvas[2] > 4 {
                assert!(d[0] + d[2] <= canvas[0] + canvas[2] && d[1] + d[3] <= canvas[1] + canvas[3]);
            }
        }
    }

    #[test]
    fn drawing_views_look_along_their_own_axis() {
        let main = Camera::default();
        for (pane, toward) in [(0, [0., 1., 0.]), (2, [0., 0., 1.]), (3, [1., 0., 0.])] {
            let camera = pane_camera(pane, &main, [0.; 3], 1.);
            let eye = camera.to_world(nalgebra_glm::vec3(0., 0., 1.));
            assert!(camera.orthographic);
            assert!((0..3).all(|i| (eye[i] - toward[i] as f32).abs() < 1e-5), "{} {eye:?}", PANES[pane]);
        }
        assert_eq!(pane_camera(FREE, &main, [9.; 3], 9.).zoom, main.zoom);
    }
}
