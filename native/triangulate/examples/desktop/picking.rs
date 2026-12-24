//! On-demand, asynchronous surface picking. No CPU mesh copy or startup index.
use super::{
    model::Scene,
    render::{Renderer, DEPTH, LINE, MESH, OBJ},
    Result,
};
use std::sync::Mutex;

#[derive(Clone, Copy, Debug)]
pub struct Hit {
    pub point: [f32; 3],
    pub component: Option<usize>,
    pub normal: Option<[f32; 3]>,
}

// Two RGBA32Uint pixels: world point + one-based part, world normal + instance.
// Keep IDs integer throughout, including for draws with nonzero firstInstance.
struct PixelPair {
    point: [f32; 3],
    part: u32,
    normal: [f32; 3],
    instance: u32,
}

pub struct Pending(super::readback::Readback);
impl Pending {
    fn poll_pixels(&self, device: &wgpu::Device) -> Result<Option<Option<PixelPair>>> {
        Ok(self.0.try_take(device)?.map(|bytes| {
            let [x, y, z, part, nx, ny, nz, instance]: [u32; 8] = bytemuck::pod_read_unaligned(&bytes);
            let pair = PixelPair {
                point: [x, y, z].map(f32::from_bits),
                part,
                normal: [nx, ny, nz].map(f32::from_bits),
                instance,
            };
            (pair.part != 0 && pair.point.iter().all(|v| v.is_finite())).then_some(pair)
        }))
    }

    #[cfg(any(test, not(feature = "packaged-desktop")))]
    pub fn poll(&self, device: &wgpu::Device) -> Result<Option<Option<[f32; 3]>>> {
        Ok(self.poll_pixels(device)?.map(|hit| hit.map(|p| p.point)))
    }

    /// Like `poll`, consumes the result once ready. Use the scene passed to `begin`.
    pub fn poll_hit(&self, device: &wgpu::Device, scene: &Scene) -> Result<Option<Option<Hit>>> {
        Ok(self.poll_pixels(device)?.map(|hit| {
            hit.map(|p| {
                let component = scene.parts.get((p.part - 1) as usize)
                    .and_then(|part| part.instances.as_ref())
                    .and_then(|instances| instances.components.get(p.instance as usize))
                    .copied();
                let normal = (p.normal != [0.; 3] && p.normal.iter().all(|v| v.is_finite()))
                    .then_some(p.normal);
                Hit { point: p.point, component, normal }
            })
        }))
    }
}
struct PartBindings {
    capacity: usize,
    group: wgpu::BindGroup,
}

pub struct Picker {
    triangles: wgpu::RenderPipeline,
    points: wgpu::RenderPipeline,
    obj: wgpu::RenderPipeline,
    lines: wgpu::RenderPipeline,
    settings: wgpu::BindGroupLayout,
    pointer: wgpu::Buffer,
    stride: u32,
    bindings: Mutex<Option<PartBindings>>,
    targets: [wgpu::Texture; 2],
    views: [wgpu::TextureView; 2],
    image: wgpu::Texture,
    depth: wgpu::TextureView,
}
impl Picker {
    pub fn new(renderer: &Renderer) -> Self {
        let device = &renderer.uploader.device;
        let uniform = |binding, visibility, has_dynamic_offset, size| wgpu::BindGroupLayoutEntry {
            binding,
            visibility,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset,
                min_binding_size: wgpu::BufferSize::new(size),
            },
            count: None,
        };
        let settings = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("VTX pick settings"),
            entries: &[
                uniform(0, wgpu::ShaderStages::VERTEX, false, 16),
                uniform(1, wgpu::ShaderStages::FRAGMENT, true, 4),
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("VTX surface pick"),
            bind_group_layouts: &[
                &renderer.camera_layout,
                &renderer.uploader.layout,
                &settings,
            ],
            push_constant_ranges: &[],
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("VTX pick shader"),
            source: wgpu::ShaderSource::Wgsl(
                format!(
                    "{}\n{}",
                    include_str!("mesh.wgsl"),
                    include_str!("picking.wgsl")
                )
                .into(),
            ),
        });
        let pipeline = |entry, fragment, topology, buffers: &[wgpu::VertexBufferLayout<'_>]| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("VTX pick"),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(entry),
                    compilation_options: wgpu::PipelineCompilationOptions {
                        constants: &[("CLIPPING", 1.), ("PROJECTION", 2.)],
                        ..Default::default()
                    },
                    buffers,
                },
                primitive: wgpu::PrimitiveState {
                    topology,
                    ..Default::default()
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH,
                    depth_write_enabled: true,
                    depth_compare: wgpu::CompareFunction::LessEqual,
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fragment),
                    compilation_options: wgpu::PipelineCompilationOptions {
                        constants: &[("CLIPPING", 1.), ("PROJECTION", 2.)],
                        ..Default::default()
                    },
                    targets: &[0, 1].map(|_| Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rgba32Uint,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })),
                }),
                multiview: None,
                cache: None,
            })
        };
        let triangles = pipeline(
            "pick_vertex",
            "pick_surface",
            wgpu::PrimitiveTopology::TriangleList,
            &MESH,
        );
        let points = pipeline(
            "pick_vertex",
            "pick_point",
            wgpu::PrimitiveTopology::PointList,
            &MESH,
        );
        let obj = pipeline(
            "pick_obj",
            "pick_surface",
            wgpu::PrimitiveTopology::TriangleList,
            &OBJ,
        );
        let lines = pipeline(
            "pick_line",
            "pick_stroke",
            wgpu::PrimitiveTopology::TriangleList,
            &LINE,
        );
        let texture = |width, usage| device.create_texture(&wgpu::TextureDescriptor {
            label: Some("VTX one-pixel surface pick"),
            size: wgpu::Extent3d {
                width,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba32Uint,
            usage: usage | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let targets = [0, 1].map(|_| texture(1, wgpu::TextureUsages::RENDER_ATTACHMENT));
        Self {
            triangles,
            points,
            obj,
            lines,
            settings,
            pointer: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("VTX pick pointer"),
                size: 16,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            stride: 4u32.next_multiple_of(device.limits().min_uniform_buffer_offset_alignment),
            bindings: Mutex::new(None),
            views: targets.each_ref().map(|t| t.create_view(&Default::default())),
            targets,
            image: texture(2, wgpu::TextureUsages::COPY_DST),
            depth: renderer.depth(1, 1),
        }
    }

    // IDs depend only on part order, so a smaller or replacement scene can reuse the prefix.
    fn part_bindings(&self, device: &wgpu::Device, capacity: usize) -> PartBindings {
        let ids = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("VTX pick parts"),
            size: capacity as u64 * u64::from(self.stride),
            usage: wgpu::BufferUsages::UNIFORM,
            mapped_at_creation: true,
        });
        {
            let mut data = ids.slice(..).get_mapped_range_mut();
            for (index, slot) in data.chunks_exact_mut(self.stride as usize).enumerate() {
                slot[..4].copy_from_slice(&(index as u32 + 1).to_ne_bytes());
            }
        }
        ids.unmap();
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("VTX pick settings"),
            layout: &self.settings,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.pointer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &ids,
                        offset: 0,
                        size: wgpu::BufferSize::new(4),
                    }),
                },
            ],
        });
        PartBindings { capacity, group }
    }

    pub fn begin(
        &self,
        renderer: &Renderer,
        scene: &Scene,
        size: [u32; 2],
        at: [u32; 2],
    ) -> Pending {
        let device = &renderer.uploader.device;
        let queue = &renderer.uploader.queue;
        // Keep pointer writes ordered with their submissions even for concurrent callers.
        // Readback::texture submits before returning; pending maps never hold this lock.
        let mut cache = self.bindings.lock().unwrap();
        let count = scene.parts.len().max(1);
        if cache.as_ref().is_none_or(|entry| entry.capacity < count) {
            *cache = Some(self.part_bindings(device, count));
        }
        let group = &cache.as_ref().unwrap().group;
        let position = [
            (at[0] as f32 + 0.5) / size[0] as f32 * 2. - 1.,
            1. - (at[1] as f32 + 0.5) / size[1] as f32 * 2.,
            size[0] as f32,
            size[1] as f32,
        ];
        queue.write_buffer(&self.pointer, 0, bytemuck::bytes_of(&position));
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("VTX surface query"),
                color_attachments: &self.views.each_ref().map(|view| Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })),
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.depth,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.),
                        store: wgpu::StoreOp::Discard,
                    }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            pass.set_bind_group(0, &renderer.camera_group, &[]);
            let review = scene.parts_review.state();
            let frame = renderer.visibility.borrow();
            let visibility = frame.matches(scene).then_some(&*frame);
            for (part_index, part) in scene.parts.iter().enumerate() {
                let batches = visibility.and_then(|v| v.batches(part_index))
                    .or_else(|| review.batches(part_index));
                if batches.is_some_and(<[_]>::is_empty) {
                    continue;
                }
                pass.set_bind_group(1, &part.material, &[]);
                pass.set_bind_group(2, group, &[part_index as u32 * self.stride]);
                pass.set_vertex_buffer(0, part.positions.slice(..));
                pass.set_pipeline(if part.lines {
                    &self.lines
                } else if part.obj_corners {
                    &self.obj
                } else if part.points {
                    &self.points
                } else {
                    &self.triangles
                });
                if part.lines {
                    pass.draw(0..6, 0..part.count);
                    continue;
                }
                if part.obj_corners {
                    pass.draw(0..part.count, 0..1);
                    continue;
                }
                let (transforms, count) = part
                    .instances
                    .as_ref()
                    .map_or((&renderer.identity, 1), |batch| {
                        (&batch.transforms, batch.count)
                    });
                pass.set_vertex_buffer(1, transforms.slice(..));
                if let Some(indices) = &part.indices {
                    pass.set_index_buffer(indices.slice(..), wgpu::IndexFormat::Uint32);
                    for range in super::parts::pick_ranges(batches, count) {
                        pass.draw_indexed(0..part.count, 0, range);
                    }
                } else {
                    for range in super::parts::pick_ranges(batches, count) {
                        pass.draw(0..part.count, range);
                    }
                }
            }
        }
        // Pack both attachments into one row for a single asynchronous map.
        for (x, target) in self.targets.iter().enumerate() {
            let mut dst = self.image.as_image_copy();
            dst.origin.x = x as u32;
            encoder.copy_texture_to_texture(target.as_image_copy(), dst, target.size());
        }
        Pending(super::readback::Readback::texture(device, queue, encoder, &self.image))
    }
}

#[cfg(test)]
mod shader_tests {
    #[test]
    fn inspection_shaders_validate() {
        let picking = format!(
            "{}\n{}",
            include_str!("mesh.wgsl"),
            include_str!("picking.wgsl")
        );
        for source in [
            include_str!("mesh.wgsl"),
            picking.as_str(),
            include_str!("ui_gpu.wgsl"),
        ] {
            let module = wgpu::naga::front::wgsl::parse_str(source).unwrap();
            wgpu::naga::valid::Validator::new(
                wgpu::naga::valid::ValidationFlags::all(),
                wgpu::naga::valid::Capabilities::all(),
            )
            .validate(&module)
            .unwrap();
        }
    }
}
