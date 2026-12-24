//! Instanced screen-space analysis dots. No resources until the first nonempty upload.
use std::cell::Cell;

const SHADER: &str = concat!(
    include_str!("mesh.wgsl"),
    "\n",
    include_str!("heatmap.wgsl")
);
const LIMIT: usize = 4096;
const STRIDE: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Marker {
    pub point: [f32; 3],
    pub color: [u8; 3],
}

// Pack explicitly: Marker itself may have uninitialized padding.
fn pack(markers: &[Marker]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(markers.len().min(LIMIT) * STRIDE);
    for marker in markers.iter().take(LIMIT) {
        if marker.point.iter().all(|v| v.is_finite()) {
            bytes.extend_from_slice(bytemuck::cast_slice(&marker.point));
            bytes.extend_from_slice(&marker.color);
            bytes.push(255);
        }
    }
    bytes
}

pub(super) struct Overlay {
    pipeline: wgpu::RenderPipeline,
    instances: wgpu::Buffer,
    count: Cell<u32>,
}

impl Overlay {
    pub(super) fn new(
        device: &wgpu::Device,
        camera: &wgpu::BindGroupLayout,
        format: wgpu::TextureFormat,
    ) -> Self {
        let label = Some("VTX analysis markers");
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label,
            bind_group_layouts: &[camera],
            push_constant_ranges: &[],
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label,
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let options = || wgpu::PipelineCompilationOptions {
            constants: &[("PROJECTION", 2.), ("CLIPPING", 1.)],
            ..Default::default()
        };
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label,
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("dot_vertex"),
                compilation_options: options(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: STRIDE as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Unorm8x4],
                }],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: super::render::DEPTH,
                depth_write_enabled: false,
                depth_compare: wgpu::CompareFunction::LessEqual,
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("dot_surface"),
                compilation_options: options(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview: None,
            cache: None,
        });
        let instances = device.create_buffer(&wgpu::BufferDescriptor {
            label,
            size: (LIMIT * STRIDE) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            pipeline,
            instances,
            count: Cell::new(0),
        }
    }

    pub(super) fn upload(&self, queue: &wgpu::Queue, markers: &[Marker]) {
        let bytes = pack(markers);
        if !bytes.is_empty() {
            queue.write_buffer(&self.instances, 0, &bytes);
        }
        self.count.set((bytes.len() / STRIDE) as u32);
    }

    pub(super) fn draw(&self, pass: &mut wgpu::RenderPass<'_>, camera: &wgpu::BindGroup) {
        if self.count.get() != 0 {
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, camera, &[]);
            pass.set_vertex_buffer(0, self.instances.slice(..));
            pass.draw(0..4, 0..self.count.get());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_shader_validates_with_mesh_helpers() {
        use wgpu::naga::{front::wgsl, valid};
        let module = wgsl::parse_str(SHADER).unwrap();
        valid::Validator::new(valid::ValidationFlags::all(), valid::Capabilities::all())
            .validate(&module)
            .unwrap();
    }

    #[test]
    fn bounded_instances_match_vertex_layout() {
        let sample = Marker {
            point: [2., -3., 4.],
            color: [10, 20, 255],
        };
        let bad = Marker {
            point: [f32::NAN; 3],
            ..sample
        };
        let bytes = pack(&[bad, sample]);
        assert_eq!(&bytes[..12], bytemuck::bytes_of(&sample.point));
        assert_eq!(&bytes[12..], &[10, 20, 255, 255]);
        assert!(pack(&[]).is_empty());
        assert_eq!(pack(&vec![sample; LIMIT + 1]).len(), LIMIT * STRIDE);
    }
}
