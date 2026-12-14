//! Two ordinary viewport renders followed by an image-space comparison.
use super::{
    camera::{Camera, SectionVolume},
    model::Scene,
    render::Renderer,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Mode {
    SideBySide = 0,
    Overlay = 1,
    Difference = 2,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Options {
    pub mode: Mode,
    /// Fraction of B in the overlay (0 = A, 1 = B).
    pub mix: f32,
    pub align_centers: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            mode: Mode::SideBySide,
            mix: 0.5,
            align_centers: false,
        }
    }
}

impl Options {
    pub fn show(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.;
            ui.selectable_value(&mut self.mode, Mode::SideBySide, "Side by side");
            ui.selectable_value(&mut self.mode, Mode::Overlay, "Overlay");
            ui.selectable_value(&mut self.mode, Mode::Difference, "Difference")
                .on_hover_text(
                    "Image differences, not geometry. Stronger contrast in A is orange, \
                     in B is blue. Equal-contrast color changes are purple. Matches are gray.",
                );
            ui.checkbox(&mut self.align_centers, "Align centers")
                .on_hover_text(
                    "Align bounding-box centers instead of model origins. Keeps the same scale.",
                );
            if self.mode == Mode::Overlay {
                ui.spacing_mut().slider_width = 96.;
                ui.label("Mix");
                ui.add(egui::Slider::new(&mut self.mix, 0.0..=1.0).fixed_decimals(2))
                    .on_hover_text("0 = A only, 1 = B only");
            }
        });
    }

    /// Physical size for rendering and camera navigation. The right pane
    /// starts at surface_width - view_width, including on odd-width surfaces.
    pub fn view_size(&self, [width, height]: [u32; 2]) -> [u32; 2] {
        match self.mode {
            Mode::SideBySide => [(width / 2).max(1), height],
            _ => [width, height],
        }
    }
}

fn camera_for_b(camera: &Camera, a: &Scene, b: &Scene, align_centers: bool) -> Camera {
    // B units per A unit. If either file lacks units, assume equal units.
    let units = match (a.meters_per_unit, b.meters_per_unit) {
        (Some(x), Some(y)) if x > 0. && y > 0. && (x / y).is_normal() => x / y,
        _ => 1.,
    };
    // Renderer subtracts (scene.center + pan) and scales by zoom / diameter.
    // Undo B's independent framing rather than fitting away size differences.
    let mut other = camera.clone();
    other.zoom =
        (f64::from(camera.zoom) * f64::from(b.diameter) / (f64::from(a.diameter) * units)) as f32;
    let shift = [0, 1, 2].map(|i| f64::from(b.center[i]) - f64::from(a.center[i]) * units);
    other.pan = [0, 1, 2].map(|i| {
        let pan = f64::from(camera.pan[i]) * units;
        (if align_centers { pan } else { pan - shift[i] }) as f32
    });
    let translation = if align_centers { shift } else { [0.; 3] };
    transform_section(&mut other, units, translation);
    other
}

// World points map to units * p + translation. Pan moves the eye, not the cut.
fn transform_section(camera: &mut Camera, units: f64, translation: [f64; 3]) {
    let mut offset = f64::from(camera.clip[3]) * units;
    for (axis, shift) in translation.iter().copied().enumerate() {
        offset += f64::from(camera.clip[axis]) * shift;
    }
    camera.clip[3] = offset as f32;
    match &mut camera.section_volume {
        SectionVolume::Plane => (),
        SectionVolume::Slab { thickness } => *thickness = (f64::from(*thickness) * units) as f32,
        SectionVolume::Box { min, max } => {
            for corner in [min, max] {
                for i in 0..3 {
                    corner[i] = (f64::from(corner[i]) * units + translation[i]) as f32;
                }
            }
        }
    }
}

pub struct Comparison {
    format: wgpu::TextureFormat,
    pipeline: wgpu::RenderPipeline,
    params: wgpu::Buffer,
    targets: Option<Targets>,
}

struct Targets {
    size: [u32; 2],
    a: wgpu::TextureView,
    b: wgpu::TextureView,
    depth: wgpu::TextureView,
    group: wgpu::BindGroup,
    align_centers: bool,
    light_background: bool,
}

impl Comparison {
    /// Use the same device and color format as the existing renderer.
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("VTX comparison"),
            source: wgpu::ShaderSource::Wgsl(include_str!("comparison.wgsl").into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("VTX comparison"),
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
                entry_point: Some("composite"),
                targets: &[Some(format.into())],
                compilation_options: Default::default(),
            }),
            multiview: None,
            cache: None,
        });
        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("VTX comparison options"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            format,
            pipeline,
            params,
            targets: None,
        }
    }

    fn allocate(&self, renderer: &Renderer, size: [u32; 2]) -> Targets {
        let [width, height] = size;
        let device = &renderer.uploader.device;
        let color = |label| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: self.format,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        };
        let a = color("VTX comparison A");
        let b = color("VTX comparison B");
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("VTX comparison inputs"),
            layout: &self.pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&a),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&b),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: self.params.as_entire_binding(),
                },
            ],
        });
        Targets {
            size,
            a,
            b,
            group,
            depth: renderer.depth(width, height),
            align_centers: false,
            light_background: false,
        }
    }

    /// Redraw both scenes. Renderer::present_cached now holds B, not the
    /// active document: force a normal scene redraw on leaving comparison.
    pub fn draw(
        &mut self,
        renderer: &Renderer,
        target: &wgpu::TextureView,
        size: [u32; 2],
        a: &Scene,
        b: &Scene,
        camera: &Camera,
        options: &Options,
    ) {
        if size.contains(&0) {
            return;
        }
        let pane = options.view_size(size);
        if self.targets.as_ref().is_none_or(|t| t.size != pane) {
            // Release both old color views, their bind group and depth before resizing.
            self.targets = None;
            self.targets = Some(self.allocate(renderer, pane));
        }
        let t = self.targets.as_mut().unwrap();
        t.align_centers = options.align_centers;
        t.light_background = camera.light_background;
        let aspect = super::camera::aspect(pane);
        let device = &renderer.uploader.device;
        let queue = &renderer.uploader.queue;
        let mut first = device.create_command_encoder(&Default::default());
        renderer.draw(&mut first, &t.a, &t.depth, Some(a), camera, aspect, pane);
        // draw writes shared camera buffers via Queue::write_buffer. Submit A
        // before writing B; queue ordering also lets both reuse one depth view.
        queue.submit([first.finish()]);

        let other = camera_for_b(camera, a, b, options.align_centers);
        let mut second = device.create_command_encoder(&Default::default());
        renderer.draw(&mut second, &t.b, &t.depth, Some(b), &other, aspect, pane);
        self.present_cached(queue, &mut second, target, size, options);
        queue.submit([second.finish()]);
    }

    /// Optional fast path for UI-only repaints, mixing, and overlay/difference
    /// switches. Submit the encoder before another comparison writes params.
    /// Call draw instead on false or if
    /// either scene (including part state) or the active camera has changed.
    pub fn present_cached(
        &self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        size: [u32; 2],
        options: &Options,
    ) -> bool {
        let Some(t) = &self.targets else { return false };
        if size.contains(&0)
            || t.size != options.view_size(size)
            || t.align_centers != options.align_centers
        {
            return false;
        }
        let params = [
            options.mode as u32,
            size[0],
            options.mix.clamp(0., 1.).to_bits(),
            u32::from(t.light_background),
        ];
        queue.write_buffer(&self.params, 0, bytemuck::cast_slice(&params));
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("VTX image comparison"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &t.group, &[]);
        pass.draw(0..3, 0..1);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn section_membership_survives_unit_conversion_and_alignment() {
        for section_volume in [
            SectionVolume::Plane,
            SectionVolume::Slab { thickness: 2. },
            SectionVolume::Box {
                min: [-1., 1., -3.],
                max: [3., 6., 2.],
            },
        ] {
            let a = Camera {
                clip: [0., -1., 0., -2.],
                section_volume,
                ..Camera::default()
            };
            for shift in [[0.; 3], [10., -20., 30.]] {
                let mut b = a.clone();
                transform_section(&mut b, 0.5, shift);
                for p in [
                    [0., 1., 0.],
                    [-1., 2., -3.],
                    [3., 4., 2.],
                    [0., 5., 0.],
                    [4., 3., 0.],
                    [0., 3., -4.],
                ] {
                    let q = [0, 1, 2].map(|i| p[i] * 0.5 + shift[i]);
                    assert_eq!(
                        a.clipped(p),
                        b.clipped(q),
                        "{section_volume:?} {p:?} {shift:?}"
                    );
                }
            }
        }
    }
}
