use std::{
    cell::OnceCell,
    collections::HashMap,
    convert::{TryFrom, TryInto},
    fs,
    path::Path,
    sync::mpsc::{self, Receiver, SyncSender},
    time::Instant,
};

use wgpu::util::DeviceExt;

use super::Result;
use crate::{dxf_drawing, fbx_mesh, gltf_mesh, ifc_mesh, obj, ply, solidworks, three_mf};

type Point = [f32; 3];
type Triangle = [u32; 3];
const MATERIAL_COLOR_SAMPLES: usize = 128;

pub const FORMATS: &[&str] = &[
    "stl", "obj", "ply", "glb", "gltf", "fbx", "step", "stp", "p21", "3mf", "sldprt", "sldasm",
    "ifc", "ifczip", "igs", "iges", "dxf", "x_t", "x_b", "xt", "xb", "xmt_txt", "xmt_bin", "brep", "f3d", "slddrw", "kicad_pcb",
];

#[derive(Clone)]
pub struct Uploader {
    pub format: wgpu::TextureFormat,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub layout: wgpu::BindGroupLayout,
    pub empty: wgpu::Buffer,
    pub white: Texture,
}

pub struct UploadTarget {
    ready: OnceCell<(Uploader, f64)>,
    pending: Option<Receiver<Uploader>>,
}

impl UploadTarget {
    pub fn ready(uploader: Uploader) -> Self {
        Self {
            ready: OnceCell::from((uploader, 0.0)),
            pending: None,
        }
    }

    pub fn deferred() -> (SyncSender<Uploader>, Self) {
        let (sender, receiver) = mpsc::sync_channel(1);
        (
            sender,
            Self {
                ready: OnceCell::new(),
                pending: Some(receiver),
            },
        )
    }

    pub(super) fn get(&self) -> Result<&Uploader> {
        if let Some((uploader, _)) = self.ready.get() {
            return Ok(uploader);
        }
        let start = Instant::now();
        let uploader = self
            .pending
            .as_ref()
            .ok_or("Missing GPU upload target")?
            .recv()
            .map_err(|_| "GPU initialization ended before upload")?;
        Ok(&self
            .ready
            .get_or_init(|| (uploader, start.elapsed().as_secs_f64() * 1000.0))
            .0)
    }

    fn wait_ms(&self) -> f64 {
        self.ready.get().map_or(0.0, |(_, wait)| *wait)
    }
}

#[derive(Clone)]
pub struct Texture {
    pub view: wgpu::TextureView,
    pub sampler: wgpu::Sampler,
}

pub struct Part {
    pub step: Option<std::sync::Arc<triangulate::analytic::Placement>>,
    pub source_positions: Option<wgpu::Buffer>,
    pub transparent: bool,
    pub positions: wgpu::Buffer,
    pub indices: Option<wgpu::Buffer>,
    pub material: wgpu::BindGroup,
    pub count: u32,
    pub points: bool,
    pub lines: bool,
    pub obj_corners: bool,
    pub bounds: [Point; 2],
    pub instances: Option<Instances>,
}

pub struct Instances {
    pub transforms: wgpu::Buffer,
    pub count: u32,
    pub positive_count: u32,
    pub mirrored_indices: Option<wgpu::Buffer>,
    pub components: Vec<usize>,
    pub bounds: Vec<[Point; 2]>,
}

pub struct Scene {
    pub explosion: Option<super::explode::Explosion>,
    pub parts_review: super::parts::Parts,
    pub raster_size: Option<[u32;2]>,
    pub curves: Vec<dxf_drawing::Curve>,
    pub meters_per_unit: Option<f64>,
    pub bounds: [Point; 2],
    pub parts: Vec<Part>,
    pub center: [f32; 3],
    pub diameter: f32,
    pub triangles: usize,
    pub points: usize,
    pub lines: usize,
    pub plan_view: bool,
    pub issues: usize,
    pub notice: Option<&'static str>,
    pub retain_saved_preview: bool,
    pub diagnostics: Vec<String>,
    pub upload_ms: f64,
    pub gpu_wait_ms: f64,
}

impl Scene {
    pub fn exploded_bounds(&self, amount: f32, legacy: bool) -> [Point; 2] {
        self.explosion.as_ref().map_or(self.bounds, |explosion| explosion.bounds(self.bounds, amount, legacy))
    }
}

#[derive(Default)]
struct Style<'a> {
    step: Option<std::sync::Arc<triangulate::analytic::Placement>>,
    unlit: bool,
    transparent: bool,
    material: Option<&'a gltf_mesh::Appearance>,
    texture: Option<&'a Texture>,
    texture_uv: Option<&'a [[f32; 2]]>,
    encoded_texture: bool,
    decal: bool,
    colors: Option<&'a [[u8; 4]]>,
    color: Option<[u8; 4]>,
    linear_color: Option<[f32; 4]>,
    instances: &'a [(three_mf::Instance, bool)],
    components: Option<&'a [usize]>,
}

struct Builder<'a> {
    uploader: &'a UploadTarget,
    scene: Scene,
    min: Point,
    max: Point,
    components: Vec<Option<[Point; 2]>>,
    placements: Vec<super::explode::PlacementBatch>,
}

struct UploadedVertices {
    positions: wgpu::Buffer,
    colors: Option<wgpu::Buffer>,
    count: usize,
    bounds: (Point, Point),
}

fn point_bounds(points: &[Point]) -> Result<(Point, Point)> {
    point_bounds_iter(points.iter().copied())
}

fn point_bounds_iter(points: impl Iterator<Item = Point>) -> Result<(Point, Point)> {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for point in points {
        for (axis, &value) in point.iter().enumerate() {
            if !value.is_finite() {
                return Err("Invalid model position".into());
            }
            min[axis] = min[axis].min(value);
            max[axis] = max[axis].max(value);
        }
    }
    Ok((min, max))
}

impl Uploader {
    fn buffer(&self, bytes: &[u8], usage: wgpu::BufferUsages) -> Result<wgpu::Buffer> {
        self.buffer_with(bytes.len(), usage, |mapped| mapped.copy_from_slice(bytes))
    }

    fn bind_material(
        &self,
        style: &Style,
        attributes: [&wgpu::Buffer; 2],
        has_vertex_colors: bool,
        has_uv: bool,
        transform: [f32; 4],
    ) -> Result<wgpu::BindGroup> {
        let texture = style.texture.filter(|_| has_uv).unwrap_or(&self.white);
        let mut uniform = [
            0.33f32, 0.75, 0.95, 1.0, 0.0, 0.0, 0.0, -1.0, 1.0, 1.0, 0.0, 0.0,
            0.0, 0.0, 0.0, 0.0,
        ];
        if let Some(color) = style.color {
            uniform[..4].copy_from_slice(&color.map(|value| f32::from(value) / 255.0));
        }
        if let Some(color) = style.linear_color {
            uniform[..4].copy_from_slice(&color);
        }
        if let Some(material) = style.material {
            uniform[..4].copy_from_slice(&material.color);
            uniform[7] = material.cutoff.unwrap_or(-1.0);
        }
        uniform[4] = if style.unlit { 2. } else { u8::from(style.material.is_some() || style.linear_color.is_some()) as f32 };
        uniform[5] = u8::from(has_vertex_colors) as f32;
        if has_uv {
            uniform[6] = if style.decal {
                3.0
            } else if style.encoded_texture {
                2.0
            } else {
                1.0
            };
        }
        uniform[8..12].copy_from_slice(&transform);
        if let Some(colors) = style.colors.filter(|colors| !colors.is_empty()) {
            let mut sum = [0.; 3];
            let mut count = 0.;
            for color in colors.iter().step_by(colors.len().div_ceil(MATERIAL_COLOR_SAMPLES)) {
                for axis in 0..3 { sum[axis] += f32::from(color[axis]); }
                count += 1.;
            }
            uniform[12..15].copy_from_slice(&sum.map(|channel| channel / (255. * count)));
            uniform[15] = 1.;
        }
        let uniform = self.buffer(bytemuck::cast_slice(&uniform), wgpu::BufferUsages::UNIFORM)?;
        Ok(self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("VTX part material"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: attributes[0].as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: attributes[1].as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(&texture.view),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::Sampler(&texture.sampler),
                },
            ],
        }))
    }

    fn buffer_with(
        &self,
        len: usize,
        usage: wgpu::BufferUsages,
        write: impl FnOnce(&mut [u8]),
    ) -> Result<wgpu::Buffer> {
        let usage = if usage.intersects(
            wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::INDEX | wgpu::BufferUsages::STORAGE,
        ) {
            usage | wgpu::BufferUsages::COPY_SRC
        } else {
            usage
        };
        let limits = self.device.limits();
        let size = (len as u64).next_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT);
        if len == 0
            || size > limits.max_buffer_size
            || (usage.contains(wgpu::BufferUsages::STORAGE)
                && size > u64::from(limits.max_storage_buffer_binding_size))
        {
            return Err("Model buffer exceeds the GPU limit".into());
        }
        // Queue staging avoids zeroing the full allocation before we fill it.
        // Keep the mapped-at-creation path for small buffers.
        if size >= 1024 * 1024 {
            let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("VTX mesh data"),
                size,
                usage: usage | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let mut staging = self
                .queue
                .write_buffer_with(&buffer, 0, wgpu::BufferSize::new(size).unwrap())
                .ok_or("Unable to stage model data for the GPU")?;
            let (data, padding) = staging.as_mut().split_at_mut(len);
            write(data);
            padding.fill(0);
            drop(staging);
            return Ok(buffer);
        }
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("VTX mesh data"),
            size,
            usage,
            mapped_at_creation: true,
        });
        write(&mut buffer.slice(..).get_mapped_range_mut()[..len]);
        buffer.unmap();
        Ok(buffer)
    }

    fn index_buffer<'a>(
        &self,
        count: usize,
        batches: impl IntoIterator<Item = &'a [Triangle]>,
        mirrored: bool,
    ) -> Result<wgpu::Buffer> {
        let size = count * std::mem::size_of::<Triangle>();
        self.buffer_with(size, wgpu::BufferUsages::INDEX, |mut mapped| {
            for triangles in batches {
                let bytes = bytemuck::cast_slice(triangles);
                let (target, remaining) = mapped.split_at_mut(bytes.len());
                if mirrored {
                    for (output, &[a, b, c]) in target.chunks_exact_mut(12).zip(triangles) {
                        output.copy_from_slice(bytemuck::bytes_of(&[a, c, b]));
                    }
                } else {
                    target.copy_from_slice(bytes);
                }
                mapped = remaining;
            }
            debug_assert!(mapped.is_empty());
        })
    }

    fn upload_image(
        &self,
        rgba: &image::RgbaImage,
        format: wgpu::TextureFormat,
    ) -> wgpu::TextureView {
        let texture = self.device.create_texture_with_data(
            &self.queue,
            &wgpu::TextureDescriptor {
                label: Some("VTX base color"),
                size: wgpu::Extent3d {
                    width: rgba.width(),
                    height: rgba.height(),
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            rgba,
        );
        texture.create_view(&Default::default())
    }

    fn fbx_sampler(&self, asset: &ufbx::Texture) -> wgpu::Sampler {
        let address = |wrap| match wrap {
            ufbx::WrapMode::Repeat => wgpu::AddressMode::Repeat,
            ufbx::WrapMode::Clamp => wgpu::AddressMode::ClampToEdge,
        };
        self.linear_sampler(address(asset.wrap_u), address(asset.wrap_v))
    }

    fn linear_sampler(&self, u: wgpu::AddressMode, v: wgpu::AddressMode) -> wgpu::Sampler {
        self.device.create_sampler(&wgpu::SamplerDescriptor {
            address_mode_u: u,
            address_mode_v: v,
            min_filter: wgpu::FilterMode::Linear,
            mag_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        })
    }
}

impl UploadTarget {
    fn decode_image(&self, bytes: &[u8], format: image::ImageFormat) -> Result<image::RgbaImage> {
        use image::{ImageDecoder, ImageReader, Limits};
        let mut reader = ImageReader::with_format(std::io::Cursor::new(bytes), format);
        let mut limits = Limits::default();
        limits.max_alloc = Some(256 * 1024 * 1024);
        if let Some((gpu, _)) = self.ready.get() {
            let max = gpu.device.limits().max_texture_dimension_2d;
            limits.max_image_width = Some(max);
            limits.max_image_height = Some(max);
        }
        reader.limits(limits.clone());
        let mut decoder = reader.into_decoder()?;
        let (width, height) = decoder.dimensions();
        // Decode one image while GPU setup runs, then apply the device's limits.
        let decoded: image::ImageResult<_> = (|| {
            let mut remaining = limits.clone();
            remaining.reserve(decoder.total_bytes())?;
            decoder.set_limits(remaining)?;
            Ok(image::DynamicImage::from_decoder(decoder)?.into_rgba8())
        })();
        let max = self.get()?.device.limits().max_texture_dimension_2d;
        limits.max_image_width = Some(max);
        limits.max_image_height = Some(max);
        limits.check_dimensions(width, height)?;
        Ok(decoded?)
    }

    fn load_texture(&self, texture: &gltf_mesh::Texture) -> Result<Texture> {
        let format = if texture.mime == "image/png" {
            image::ImageFormat::Png
        } else {
            image::ImageFormat::Jpeg
        };
        let rgba = self.decode_image(&texture.bytes, format)?;
        let gpu = self.get()?;
        let address = |value| match value {
            33071 => wgpu::AddressMode::ClampToEdge,
            33648 => wgpu::AddressMode::MirrorRepeat,
            _ => wgpu::AddressMode::Repeat,
        };
        let filter = |nearest| {
            if nearest {
                wgpu::FilterMode::Nearest
            } else {
                wgpu::FilterMode::Linear
            }
        };
        let sampler = gpu.device.create_sampler(&wgpu::SamplerDescriptor {
            address_mode_u: address(texture.wrap_s),
            address_mode_v: address(texture.wrap_t),
            mag_filter: filter(texture.mag == 9728),
            min_filter: filter(matches!(texture.min, 9728 | 9984 | 9986)),
            ..Default::default()
        });
        Ok(Texture {
            view: gpu.upload_image(&rgba, wgpu::TextureFormat::Rgba8UnormSrgb),
            sampler,
        })
    }

    fn load_fbx_image(&self, path: &Path, asset: &ufbx::Texture) -> Result<wgpu::TextureView> {
        let bytes = fbx_mesh::appearance::texture_bytes(path, asset)?;
        self.load_base_image(&bytes)
    }

    fn load_base_image(&self, bytes: &[u8]) -> Result<wgpu::TextureView> {
        let format = image::guess_format(bytes)?;
        if !matches!(format, image::ImageFormat::Png | image::ImageFormat::Jpeg) {
            return Err("Unsupported base-color image format".into());
        }
        let rgba = self.decode_image(bytes, format)?;
        Ok(self
            .get()?
            .upload_image(&rgba, wgpu::TextureFormat::Rgba8UnormSrgb))
    }

    fn load_3mf_textures(
        &self,
        images: Vec<three_mf::Image>,
        surfaces: &[three_mf::SurfaceTexture],
    ) -> Result<Vec<Texture>> {
        let mut views = Vec::with_capacity(images.len());
        let mut decode_ms = 0.0;
        let mut upload = std::time::Duration::ZERO;
        for asset in images {
            let format = match asset.format {
                three_mf::ImageFormat::Png => image::ImageFormat::Png,
                three_mf::ImageFormat::Jpeg => image::ImageFormat::Jpeg,
            };
            let start = Instant::now();
            let waited = self.wait_ms();
            let rgba = self.decode_image(&asset.bytes, format)?;
            decode_ms += start.elapsed().as_secs_f64() * 1000.0 - (self.wait_ms() - waited);
            let start = Instant::now();
            // 3MF interpolates encoded sRGB samples before converting to linear.
            views.push(
                self.get()?
                    .upload_image(&rgba, wgpu::TextureFormat::Rgba8Unorm),
            );
            upload += start.elapsed();
        }
        let mut textures = Vec::with_capacity(surfaces.len());
        for surface in surfaces {
            let [u, v] = surface.tiles.map(|tile| match tile {
                three_mf::Tile::Wrap => wgpu::AddressMode::Repeat,
                three_mf::Tile::Mirror => wgpu::AddressMode::MirrorRepeat,
                three_mf::Tile::Clamp => wgpu::AddressMode::ClampToEdge,
            });
            let filter = if surface.nearest {
                wgpu::FilterMode::Nearest
            } else {
                wgpu::FilterMode::Linear
            };
            let sampler = self.get()?.device.create_sampler(&wgpu::SamplerDescriptor {
                address_mode_u: u,
                address_mode_v: v,
                min_filter: filter,
                mag_filter: filter,
                ..Default::default()
            });
            textures.push(Texture {
                view: views[surface.image].clone(),
                sampler,
            });
        }
        if !views.is_empty() && std::env::var_os("STEPFLASH_PROFILE").is_some() {
            eprintln!(
                "3MF texture GPU phases: decode={:.2} ms, upload={:.2} ms, images={}, samplers={}",
                decode_ms,
                upload.as_secs_f64() * 1000.0,
                views.len(),
                textures.len()
            );
        }
        Ok(textures)
    }
}

impl Builder<'_> {
    fn reserve_components(&mut self, count: usize) -> std::ops::Range<usize> {
        let start = self.components.len();
        self.components.resize(start + count, None);
        start..self.components.len()
    }

    fn add_saved_image(&mut self, path: &Path) -> Result<()> {
        let bytes = super::saved_image::load(path)?;
        let [w,h] = super::saved_image::dimensions(&bytes)?;
        let format = image::guess_format(&bytes)?;
        let rgba = self.uploader.decode_image(&bytes, format)?;
        let gpu = self.uploader.get()?;
        let texture = Texture {
            view: gpu.upload_image(&rgba, wgpu::TextureFormat::Rgba8UnormSrgb),
            sampler: gpu.linear_sampler(wgpu::AddressMode::ClampToEdge, wgpu::AddressMode::ClampToEdge),
        };
        let (x,y) = (w as f32*0.5, h as f32*0.5);
        self.add(&[[-x,-y,0.],[x,-y,0.],[x,y,0.],[-x,y,0.]], &[[0,1,2],[0,2,3]], false,
            Style { unlit: true, transparent: true, linear_color: Some([1.;4]),
                texture: Some(&texture), texture_uv: Some(&[[0.,1.],[1.,1.],[1.,0.],[0.,0.]]),
                ..Default::default() })?;
        self.scene.plan_view = true;
        self.scene.raster_size = Some([w,h]);
        self.scene.notice = Some("saved image only");
        self.scene.diagnostics.push("Saved image preview: pan and zoom are available. Native geometry, measurement and sectioning are unavailable for this document.".into());
        Ok(())
    }

    fn add_gltf(&mut self, path: &Path) -> Result<()> {
        gltf_mesh::with_desktop_scene(path, |mesh| {
            let components = (mesh.node_count() > 1)
                .then(|| self.reserve_components(mesh.node_count()).start);
            let mut textures = HashMap::new();
            for part in mesh.parts() {
                let component = components.map(|start| [start + part.node]);
                let texture =
                    if let Some(id) = part.appearance.and_then(|material| material.texture) {
                        textures
                            .entry(id)
                            .or_insert_with(|| {
                                let start = Instant::now();
                                let waited = self.uploader.wait_ms();
                                let texture = mesh.textures.get(&id)?.as_ref()?;
                                let result = self.uploader.load_texture(texture).ok();
                                self.scene.upload_ms += start.elapsed().as_secs_f64() * 1000.0
                                    - (self.uploader.wait_ms() - waited);
                                if result.is_none() {
                                    self.scene.issues += 1;
                                }
                                result
                            })
                            .as_ref()
                    } else {
                        None
                    };
                self.triangle_part(
                    &part.points,
                    part.triangles,
                    part.mirrored,
                    Style {
                        material: part.appearance,
                        texture,
                        instances: if component.is_some() { &super::explode::IDENTITY } else { &[] },
                        components: component.as_ref().map(|c| c.as_slice()),
                        ..Default::default()
                    },
                )?;
            }
            self.scene.issues += usize::from(mesh.incomplete_appearance);
            Ok(())
        })
    }

    fn add_dxf(&mut self, drawing: dxf_drawing::Scene) -> Result<()> {
        self.scene.meters_per_unit = drawing.meters_per_unit;
        self.scene.plan_view = drawing.plan_view;
        self.scene.notice = drawing.plan_view.then_some("2D drawing");
        self.scene.issues += drawing.issues;
        if !drawing.triangles.is_empty() {
            let colors = drawing.face_colors.iter().any(|c| c[3] != 0).then(|| {
                drawing.face_colors.iter().flat_map(|&c| {
                    // DXF index 7 uses the viewer's default material.
                    [if c[3] == 0 { [84, 191, 242, 255] } else { c }; 3]
                }).collect::<Vec<_>>()
            });
            self.add(drawing.triangles.as_flattened(), &[], false, Style {
                colors: colors.as_deref(),
                ..Default::default()
            })?;
        }
        self.scene.diagnostics = drawing.diagnostics;
        let count = drawing.segments.len();
        if count == 0 {
            return Ok(());
        }
        let mut bytes = Vec::with_capacity(count * 28);
        for segment in &drawing.segments {
            for p in [segment.a, segment.b] {
                self.include_bounds(p, p)?;
                for value in p {
                    bytes.extend(value.to_le_bytes());
                }
            }
            bytes.extend(segment.color);
        }
        let gpu = self.uploader.get()?;
        let start = Instant::now();
        let material = gpu.bind_material(
            &Style::default(),
            [&gpu.empty, &gpu.empty],
            false,
            false,
            [1., 1., 0., 0.],
        )?;
        self.scene.parts.push(Part {
            source_positions: None,
            transparent: false,
            step: None,
            positions: gpu.buffer(&bytes, wgpu::BufferUsages::VERTEX)?,
            indices: None,
            material,
            count: u32::try_from(count)?,
            points: false,
            lines: true,
            obj_corners: false,
            bounds: [self.min, self.max],
            instances: None,
        });
        self.scene.lines = count;
        self.scene.curves = drawing.curves;
        self.scene.upload_ms += start.elapsed().as_secs_f64() * 1000.;
        Ok(())
    }
    fn add_solidworks(
        &mut self,
        mesh: &solidworks::Mesh,
        instances: &[(three_mf::Instance, bool)],
        components: Option<&[usize]>,
    ) -> Result<()> {
        self.scene.retain_saved_preview |= mesh.incomplete_decals;
        if mesh.incomplete_decals
            && !self
                .scene
                .diagnostics
                .iter()
                .any(|s| s.contains("unresolved decals"))
        {
            self.scene.diagnostics.push("SolidWorks has unresolved decals; Explorer retains the saved image to preserve labels.".into());
        }
        let mut groups = std::collections::BTreeMap::<Option<[u8; 4]>, Vec<&[Triangle]>>::new();
        let mut cuts = vec![0, mesh.triangles.len()];
        let colors: std::collections::BTreeMap<_, _> = mesh
            .face_colors
            .iter()
            .map(|(range, color)| {
                cuts.extend([range.start, range.end]);
                (range.start, (range.end, *color))
            })
            .collect();
        for decal in &mesh.decals {
            cuts.extend([decal.range.start, decal.range.end]);
        }
        cuts.sort_unstable();
        cuts.dedup();
        let mut textures = HashMap::new();
        for cut in cuts.windows(2) {
            let range = cut[0]..cut[1];
            if range.is_empty() {
                continue;
            }
            let color = colors
                .range(..=range.start)
                .next_back()
                .filter(|(_, (end, _))| *end >= range.end)
                .map(|(_, (_, color))| *color)
                .or(mesh.color);
            if let Some(decal) = mesh
                .decals
                .iter()
                .find(|d| d.range.start <= range.start && d.range.end >= range.end)
            {
                let key = std::sync::Arc::as_ptr(&decal.image) as usize;
                if !textures.contains_key(&key) {
                    match self.uploader.load_base_image(&decal.image) {
                        Ok(view) => {
                            let gpu = self.uploader.get()?;
                            textures.insert(
                                key,
                                Texture {
                                    view,
                                    sampler: gpu.linear_sampler(
                                        wgpu::AddressMode::ClampToEdge,
                                        wgpu::AddressMode::ClampToEdge,
                                    ),
                                },
                            );
                        }
                        Err(error) => {
                            self.scene.retain_saved_preview = true;
                            self.scene
                                .diagnostics
                                .push(format!("Saved decal image could not be decoded: {error}"));
                        }
                    }
                }
                if let Some(texture) = textures.get(&key) {
                    let uv: Vec<_> = mesh.positions.iter().map(|p| decal.uv(*p)).collect();
                    let color = color.unwrap_or([192, 192, 192, 255]);
                    self.add(
                        &mesh.positions,
                        &mesh.triangles[range],
                        false,
                        Style {
                            color: Some(color),
                            transparent: color[3] < 255,
                            texture: Some(texture),
                            texture_uv: Some(&uv),
                            decal: true,
                            instances,
                            components,
                            ..Default::default()
                        },
                    )?;
                    continue;
                }
            }
            groups
                .entry(color)
                .or_default()
                .push(&mesh.triangles[range]);
        }
        if std::env::var_os("STEPFLASH_PROFILE").is_some() {
            eprintln!(
                "SolidWorks appearance: default={:?}, face_assignments={}, color_groups={}",
                mesh.color,
                mesh.face_colors.len(),
                groups.len()
            );
        }
        for (color, batches) in groups {
            let count = batches.iter().map(|batch| batch.len()).sum();
            if count == 0 {
                continue;
            }
            if color.is_none() {
                let message =
                    "Some SolidWorks faces have no resolved saved appearance; using neutral gray.";
                if !self.scene.diagnostics.iter().any(|d| d == message) {
                    self.scene.diagnostics.push(message.into());
                }
            }
            let color = color.or(Some([192, 192, 192, 255]));
            self.add_batches(
                &mesh.positions,
                count,
                batches,
                false,
                Style {
                    color,
                    transparent: color.is_some_and(|color| color[3] < 255),
                    instances,
                    components,
                    ..Default::default()
                },
            )?;
        }
        Ok(())
    }

    fn include_bounds(&mut self, min: Point, max: Point) -> Result<()> {
        for axis in 0..3 {
            if !min[axis].is_finite() || !max[axis].is_finite() {
                return Err("Model placement exceeds the coordinate range".into());
            }
            self.min[axis] = self.min[axis].min(min[axis]);
            self.max[axis] = self.max[axis].max(max[axis]);
        }
        Ok(())
    }

    fn add(
        &mut self,
        points: &[Point],
        triangles: &[Triangle],
        cloud: bool,
        style: Style,
    ) -> Result<()> {
        self.add_batches(
            points,
            triangles.len(),
            std::iter::once(triangles),
            cloud,
            style,
        )
    }

    fn add_batches<'a>(
        &mut self,
        points: &[Point],
        triangle_count: usize,
        batches: impl IntoIterator<Item = &'a [Triangle]> + Clone,
        cloud: bool,
        style: Style,
    ) -> Result<()> {
        if points.is_empty() || (!cloud && triangle_count == 0 && points.len() % 3 != 0) {
            return Err("Invalid mesh vertex count".into());
        }
        let bounds = Instant::now();
        let (min, max) = point_bounds(points)?;
        self.scene.upload_ms += bounds.elapsed().as_secs_f64() * 1000.0;
        let gpu = self.uploader.get()?;
        let start = Instant::now();
        let positions = gpu.buffer(bytemuck::cast_slice(points), wgpu::BufferUsages::VERTEX)?;
        let colors = style
            .colors
            .map(|rgba| {
                if rgba.len() != points.len() {
                    return Err("Invalid vertex colors".into());
                }
                gpu.buffer(bytemuck::cast_slice(rgba), wgpu::BufferUsages::STORAGE)
            })
            .transpose()?;
        self.scene.upload_ms += start.elapsed().as_secs_f64() * 1000.0;
        self.finish_mesh(
            UploadedVertices { positions, colors, count: points.len(), bounds: (min, max) },
            triangle_count,
            move |mirrored| gpu.index_buffer(triangle_count, batches, mirrored),
            cloud,
            style,
        )
    }

    fn finish_mesh(
        &mut self,
        vertices: UploadedVertices,
        triangle_count: usize,
        index_buffer: impl FnOnce(bool) -> Result<wgpu::Buffer> + Clone,
        cloud: bool,
        style: Style,
    ) -> Result<()> {
        let gpu = self.uploader.get()?;
        let start = Instant::now();
        let UploadedVertices { positions, colors, count: point_count, bounds: (min, max) } = vertices;
        let instances = if style.instances.is_empty() {
            self.include_bounds(min, max)?;
            None
        } else {
            let mut transforms = Vec::with_capacity(style.instances.len());
            let mut components = Vec::new();
            let mut bounds = Vec::with_capacity(style.instances.len());
            for mirrored in [false, true] {
                for (index, &(matrix, flip)) in style.instances.iter().enumerate() {
                    if flip != mirrored {
                        continue;
                    }
                    let (lo, hi) = instance_bounds(matrix, min, max)?;
                    bounds.push([lo, hi]);
                    self.include_bounds(lo, hi)?;
                    transforms.push(matrix);
                    if let Some(ids) = style.components {
                        let id = ids[index];
                        let bounds = self.components[id].get_or_insert([lo, hi]);
                        for axis in 0..3 {
                            bounds[0][axis] = bounds[0][axis].min(lo[axis]);
                            bounds[1][axis] = bounds[1][axis].max(hi[axis]);
                        }
                        components.push(id);
                    }
                }
            }
            let count = u32::try_from(transforms.len())?;
            let positive_count = style
                .instances
                .iter()
                .filter(|(_, mirrored)| !mirrored)
                .count() as u32;
            let mirrored_indices = if positive_count != 0 && positive_count < count {
                Some(index_buffer.clone()(true)?)
            } else {
                None
            };
            let mut usage = wgpu::BufferUsages::VERTEX;
            if !components.is_empty() {
                usage |= wgpu::BufferUsages::COPY_DST;
            }
            let buffer = gpu.buffer(bytemuck::cast_slice(&transforms), usage)?;
            if !components.is_empty() {
                self.placements.push(super::explode::PlacementBatch {
                    buffer: buffer.clone(),
                    base: transforms,
                    components: components.clone(),
                });
            }
            Some(Instances {
                transforms: buffer,
                count,
                positive_count,
                mirrored_indices,
                components,
                bounds,
            })
        };
        let indices = if triangle_count == 0 {
            None
        } else {
            let mirrored = instances
                .as_ref()
                .is_some_and(|batch| batch.positive_count == 0);
            Some(index_buffer(mirrored)?)
        };
        let coordinates = style
            .texture_uv
            .or_else(|| style.material.map(|material| material.uv.as_slice()));
        let uv = match (coordinates, style.texture) {
            (Some(coordinates), Some(_)) if coordinates.len() == point_count => Some(gpu.buffer(
                bytemuck::cast_slice(coordinates),
                wgpu::BufferUsages::STORAGE,
            )?),
            _ => None,
        };
        let material = gpu.bind_material(
            &style,
            [
                colors.as_ref().unwrap_or(&gpu.empty),
                uv.as_ref().unwrap_or(&gpu.empty),
            ],
            colors.is_some(),
            uv.is_some(),
            [1.0, 1.0, 0.0, 0.0],
        )?;
        let count = if indices.is_some() {
            triangle_count * 3
        } else {
            point_count
        };
        let copies = instances.as_ref().map_or(1, |batch| batch.count as usize);
        self.scene.parts.push(Part {
            source_positions: None,
            transparent: style.transparent,
            step: style.step,
            positions,
            indices,
            material,
            count: u32::try_from(count)?,
            points: cloud,
            lines: false,
            obj_corners: false,
            bounds: [min, max],
            instances,
        });
        if cloud {
            self.scene.points += count;
        } else {
            self.scene.triangles += (count / 3) * copies;
        }
        self.scene.upload_ms += start.elapsed().as_secs_f64() * 1000.0;
        Ok(())
    }

    fn triangle_part(
        &mut self,
        points: &[Point],
        triangles: &[Triangle],
        mirrored: bool,
        style: Style,
    ) -> Result<()> {
        if triangles.is_empty() {
            return Ok(());
        }
        if mirrored {
            let flipped: Vec<_> = triangles.iter().map(|&[a, b, c]| [a, c, b]).collect();
            self.add(points, &flipped, false, style)
        } else {
            self.add(points, triangles, false, style)
        }
    }

    fn add_ifc_batch(&mut self, batch: &ifc_mesh::Batch<'_>, anchor: [f64; 3]) -> Result<()> {
        let gpu = self.uploader.get()?;
        let start = Instant::now();
        let mut bounds = Ok(([0.0; 3], [0.0; 3]));
        let positions = gpu.buffer_with(
            batch.vertices * std::mem::size_of::<Point>(),
            wgpu::BufferUsages::VERTEX,
            |mapped| bounds = batch.write_positions(bytemuck::cast_slice_mut(mapped), anchor),
        )?;
        let (min, max) = bounds?;
        self.include_bounds(min, max)?;
        let count = u32::try_from(batch.triangles * 3)?;
        let indices = gpu.buffer_with(
            batch.triangles * std::mem::size_of::<Triangle>(),
            wgpu::BufferUsages::INDEX,
            |mapped| batch.write_indices(bytemuck::cast_slice_mut(mapped)),
        )?;
        let material = gpu.bind_material(
            &Style {
                linear_color: Some(batch.color),
                ..Default::default()
            },
            [&gpu.empty, &gpu.empty],
            false,
            false,
            [1.0, 1.0, 0.0, 0.0],
        )?;
        self.scene.parts.push(Part {
            source_positions: None,
            transparent: false,
            positions,
            step: None,
            indices: Some(indices),
            material,
            count,
            points: false,
            lines: false,
            obj_corners: false,
            bounds: [min, max],
            instances: None,
        });
        self.scene.triangles += batch.triangles;
        self.scene.upload_ms += start.elapsed().as_secs_f64() * 1000.0;
        Ok(())
    }
}

fn instance_bounds(matrix: three_mf::Instance, min: Point, max: Point) -> Result<(Point, Point)> {
    let mut lo = [0.0; 3];
    let mut hi = [0.0; 3];
    for (axis, row) in matrix.iter().enumerate() {
        if !row.iter().all(|value| value.is_finite()) {
            return Err("Invalid 3MF instance transform".into());
        }
        lo[axis] = row[3];
        hi[axis] = row[3];
        for coordinate in 0..3 {
            let a = row[coordinate] * min[coordinate];
            let b = row[coordinate] * max[coordinate];
            lo[axis] += a.min(b);
            hi[axis] += a.max(b);
        }
    }
    Ok((lo, hi))
}

pub fn load(path: &Path, uploader: &UploadTarget) -> Result<Scene> {
    let mut builder = Builder {
        uploader,
        scene: Scene {
            explosion: None,
            parts_review: Default::default(),
            raster_size: None,
            curves: Vec::new(),
            meters_per_unit: None,
            bounds: [[0.0; 3]; 2],
            parts: Vec::new(),
            center: [0.0; 3],
            diameter: 0.0,
            triangles: 0,
            points: 0,
            lines: 0,
            plan_view: false,
            issues: 0,
            notice: None,
            retain_saved_preview: false,
            diagnostics: Vec::new(),
            upload_ms: 0.0,
            gpu_wait_ms: 0.0,
        },
        min: [f32::INFINITY; 3],
        max: [f32::NEG_INFINITY; 3],
        components: Vec::new(),
        placements: Vec::new(),
    };
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "obj" => {
            use obj::appearance::Model;
            match obj::appearance::load(path)? {
                Model::Geometry(mesh, issues) => {
                    builder.scene.issues += issues;
                    builder.add_batches(
                        &mesh.positions,
                        mesh.count,
                        mesh.triangles.iter().map(Vec::as_slice),
                        false,
                        Style::default(),
                    )?;
                }
                Model::Styled {
                    points,
                    uv,
                    parts,
                    materials,
                    issues,
                } => {
                    builder.scene.issues += issues;
                    let bounds = Instant::now();
                    let (min, max) = point_bounds(&points)?;
                    builder.include_bounds(min, max)?;
                    builder.scene.upload_ms += bounds.elapsed().as_secs_f64() * 1000.0;
                    let mut images = HashMap::new();
                    let mut textures = HashMap::new();
                    for part in &parts {
                        let material = &materials[part.material];
                        if let Some(map) = material.texture.as_ref().filter(|_| part.textured) {
                            textures.entry((&map.path, map.clamp)).or_insert_with(|| {
                                let view = images
                                    .entry(&map.path)
                                    .or_insert_with(|| {
                                        let start = Instant::now();
                                        let waited = uploader.wait_ms();
                                        let result = obj::appearance::image_bytes(&map.path)
                                            .and_then(|bytes| uploader.load_base_image(&bytes))
                                            .ok();
                                        builder.scene.upload_ms += start.elapsed().as_secs_f64()
                                            * 1000.0
                                            - (uploader.wait_ms() - waited);
                                        builder.scene.issues += usize::from(result.is_none());
                                        result
                                    })
                                    .as_ref()?;
                                let mode = if map.clamp {
                                    wgpu::AddressMode::ClampToEdge
                                } else {
                                    wgpu::AddressMode::Repeat
                                };
                                Some(Texture {
                                    view: view.clone(),
                                    sampler: uploader.get().ok()?.linear_sampler(mode, mode),
                                })
                            });
                        }
                    }
                    let gpu = uploader.get()?;
                    let start = Instant::now();
                    let positions =
                        gpu.buffer(bytemuck::cast_slice(&points), wgpu::BufferUsages::STORAGE)?;
                    drop(points);
                    let coordinates = if uv.is_empty() {
                        gpu.empty.clone()
                    } else {
                        gpu.buffer(bytemuck::cast_slice(&uv), wgpu::BufferUsages::STORAGE)?
                    };
                    drop(uv);
                    builder.scene.upload_ms += start.elapsed().as_secs_f64() * 1000.0;
                    for part in parts {
                        let material = &materials[part.material];
                        let map = material.texture.as_ref().filter(|_| part.textured);
                        let texture = map
                            .and_then(|map| textures.get(&(&map.path, map.clamp)))
                            .and_then(Option::as_ref);
                        let linear_color = material.color.or_else(|| texture.map(|_| [1.0; 4]));
                        let start = Instant::now();
                        let triangle_count = part.batches.iter().map(Vec::len).sum::<usize>();
                        let count = u32::try_from(triangle_count * 3)?;
                        let corners = gpu.buffer_with(
                            triangle_count * std::mem::size_of::<obj::appearance::CornerTriangle>(),
                            wgpu::BufferUsages::VERTEX,
                            |mut mapped| {
                                for batch in &part.batches {
                                    let bytes = bytemuck::cast_slice(batch);
                                    let (target, remaining) = mapped.split_at_mut(bytes.len());
                                    target.copy_from_slice(bytes);
                                    mapped = remaining;
                                }
                            },
                        )?;
                        let style = Style {
                            linear_color,
                            texture,
                            ..Default::default()
                        };
                        let material = gpu.bind_material(
                            &style,
                            [&positions, &coordinates],
                            false,
                            texture.is_some(),
                            map.map_or([1.0, 1.0, 0.0, 0.0], |map| map.transform),
                        )?;
                        builder.scene.parts.push(Part {
                            source_positions: Some(positions.clone()),
                            step: None,
                            transparent: false,
                            positions: corners,
                            indices: None,
                            material,
                            count,
                            points: false,
                            lines: false,
                            obj_corners: true,
                            bounds: [builder.min, builder.max],
                            instances: None,
                        });
                        builder.scene.triangles += triangle_count;
                        builder.scene.upload_ms += start.elapsed().as_secs_f64() * 1000.0;
                    }
                    if !images.is_empty() && std::env::var_os("STEPFLASH_PROFILE").is_some() {
                        eprintln!(
                            "OBJ GPU textures: images={}, samplers={}",
                            images.len(),
                            textures.len()
                        );
                    }
                }
            }
        }
        "ply" => {
            let mesh = ply::load(path)?;
            builder.add(
                &mesh.positions,
                &mesh.triangles,
                mesh.triangles.is_empty(),
                Style {
                    colors: mesh.colors.as_deref(),
                    ..Default::default()
                },
            )?;
        }
        "3mf" => {
            let model = three_mf::load(path)?;
            let component_count = model.meshes.iter()
                .map(|mesh| mesh.component_start + mesh.instances.len().max(1))
                .max().unwrap_or(0);
            let first_component = (component_count > 1)
                .then(|| builder.reserve_components(component_count).start);
            let start = Instant::now();
            let waited = uploader.wait_ms();
            let textures = uploader.load_3mf_textures(model.images, &model.textures)?;
            builder.scene.upload_ms +=
                start.elapsed().as_secs_f64() * 1000.0 - (uploader.wait_ms() - waited);
            for mesh in &model.meshes {
                let instances = if component_count > 1 && mesh.instances.is_empty() {
                    &super::explode::IDENTITY[..]
                } else {
                    &mesh.instances
                };
                let components: Vec<_> = first_component.map_or_else(Vec::new, |first| {
                    let start = first + mesh.component_start;
                    (start..start + instances.len()).collect()
                });
                let (texture, texture_uv) =
                    mesh.texture.as_ref().map_or((None, None), |(id, uv)| {
                        (Some(&textures[*id]), Some(uv.as_slice()))
                    });
                builder.add(
                    &mesh.points,
                    &mesh.triangles,
                    false,
                    Style {
                        color: mesh.color,
                        colors: mesh.colors.as_deref(),
                        texture,
                        texture_uv,
                        encoded_texture: true,
                        instances,
                        components: (!components.is_empty()).then_some(&components),
                        ..Default::default()
                    },
                )?;
            }
            builder.scene.issues = model.issues;
        }
        "gltf" | "glb" | "gltfpack" => builder.add_gltf(path)?,
        "fbx" => {
            let mut images = HashMap::new();
            let mut textures = HashMap::new();
            let (issues, meters) = fbx_mesh::appearance::with_surfaces(path, |surface| {
                let texture = if let Some(asset) = surface.texture {
                    let id = asset.element.typed_id;
                    textures
                        .entry(id)
                        .or_insert_with(|| {
                            let key = (
                                asset.has_file,
                                if asset.has_file { asset.file_index } else { id },
                            );
                            let view = images
                                .entry(key)
                                .or_insert_with(|| {
                                    let start = Instant::now();
                                    let waited = uploader.wait_ms();
                                    let result = uploader.load_fbx_image(path, asset).ok();
                                    builder.scene.upload_ms += start.elapsed().as_secs_f64()
                                        * 1000.0
                                        - (uploader.wait_ms() - waited);
                                    builder.scene.issues += usize::from(result.is_none());
                                    result
                                })
                                .as_ref()?;
                            Some(Texture {
                                view: view.clone(),
                                sampler: uploader.get().ok()?.fbx_sampler(asset),
                            })
                        })
                        .as_ref()
                } else {
                    None
                };
                builder.add(
                    &surface.points,
                    &surface.triangles,
                    false,
                    Style {
                        linear_color: surface.color,
                        texture,
                        texture_uv: surface.uv.as_deref(),
                        instances: &surface.instances,
                        ..Default::default()
                    },
                )
            })?;
            builder.scene.meters_per_unit = (meters > 0. && meters.is_finite()).then_some(meters);
            builder.scene.issues += issues;
        }
        "igs" | "iges" | "x_t" | "x_b" | "xt" | "xb" | "xmt_txt" | "xmt_bin" | "brep" => {
            let converted = super::cad_import::load(path)?;
            builder.add_gltf(&converted.path)?;
            builder.scene.meters_per_unit = converted.report.meters_per_unit;
            builder.scene.diagnostics.push(converted.report.notice);
            if std::env::var_os("STEPFLASH_PROFILE").is_some() {
                eprintln!("CAD cache_hit={} helper_reused={}", converted.cached, converted.helper_reused);
            }
        }
        "f3d" | "slddrw" => builder.add_saved_image(path)?,
        "ifc" | "ifczip" => {
            let (model, expected) = ifc_mesh::load(path)?;
            builder.scene.issues += ifc_mesh::issues(&model);
            let plan = ifc_mesh::draw_plan(&model)?;
            for batch in &plan.flat {
                builder.add_ifc_batch(batch, plan.anchor)?;
            }
            for batch in &plan.instanced {
                builder.add(
                    batch.geometry.points,
                    batch.geometry.triangles,
                    false,
                    Style {
                        linear_color: Some(batch.color),
                        instances: &batch.placements,
                        ..Default::default()
                    },
                )?;
            }
            if let Some(count) = expected.filter(|&n| n != builder.scene.triangles) {
                builder.scene.issues += 1;
                builder.scene.notice = Some("IFC triangle count changed");
                builder.scene.diagnostics.push(format!(
                    "IFC reader loaded {} triangles; the export contained {count}. Small facets may be missing.",
                    builder.scene.triangles
                ));
            }
            if std::env::var_os("STEPFLASH_PROFILE").is_some() {
                eprintln!(
                    "IFC GPU draws: flat={}, instanced={}, triangles={}",
                    plan.flat.len(),
                    plan.instanced.len(),
                    builder.scene.triangles
                );
            }
        }
        "dxf" => builder.add_dxf(dxf_drawing::load(path)?)?,
        "sldprt" => {
            let mesh = solidworks::load_part(path)?;
            builder.add_solidworks(&mesh, &[], None)?;
            builder.scene.diagnostics.push("SolidWorks saved appearances and supported projection decals; unresolved mappings retain the saved Explorer image.".into());
        }
        "sldasm" => {
            let scene = solidworks::load_assembly(path)?;
            builder.scene.notice = if scene.snapshot {
                Some("saved assembly snapshot")
            } else if scene.issues != 0 {
                Some("partial assembly")
            } else {
                None
            };
            builder.scene.issues += scene.issues;
            builder.scene.diagnostics = scene.diagnostics;
            builder.scene.diagnostics.push("SolidWorks saved appearances and supported projection decals; unresolved mappings retain the saved Explorer image.".into());
            let count = scene.meshes.iter().map(|part| part.instances.len()).sum::<usize>();
            for part in scene.meshes {
                let ids: Vec<_> = if count > 1 {
                    builder.reserve_components(part.instances.len()).collect()
                } else {
                    Vec::new()
                };
                builder.scene.parts_review.labels.extend(ids.iter().copied().zip(part.instance_names));
                builder.add_solidworks(&part.mesh, &part.instances, (!ids.is_empty()).then_some(&ids))?;
            }
        }
        "stp" | "step" | "p21" => {
            let (mut model, cache) = super::step_cache::load(fs::read(path)?);
            builder.scene.meters_per_unit = model.meters_per_unit;
            builder.scene.issues = model.stats.num_errors + model.stats.num_panics;
            if builder.scene.issues > 0 {
                builder.scene.diagnostics.push(format!(
                    "STEP faces that could not be converted and are missing from this view: {}",
                    builder.scene.issues
                ));
            }
            let mesh = &mut model.mesh;
            // Stream each original range straight into staging, including single-body files.
            let (verts, faces, has_colors) = (&mesh.verts, &mesh.triangles, mesh.has_colors);
            let upload = |builder: &mut Builder<'_>,
                          vertices: std::ops::Range<usize>,
                          triangles: std::ops::Range<usize>,
                          style: Style<'_>| -> Result<()> {
                let faces = &faces[triangles];
                if faces.is_empty() {
                    return Ok(());
                }
                let base = u32::try_from(vertices.start)?;
                let verts = &verts[vertices];
                if verts.is_empty() {
                    return Err("Invalid mesh vertex count".into());
                }
                let gpu = builder.uploader.get()?;
                let start = Instant::now();
                // Trimming can leave construction points that no triangle uses.
                // They are never drawn, so they must not stretch the bounds.
                let mut used = vec![false; verts.len()];
                for face in faces {
                    for &index in &face.verts {
                        used[(index - base) as usize] = true;
                    }
                }
                let mut bounds = Ok(([0.; 3], [0.; 3]));
                let positions = gpu.buffer_with(
                    verts.len() * std::mem::size_of::<Point>(),
                    wgpu::BufferUsages::VERTEX,
                    |mapped| {
                        let out: &mut [Point] = bytemuck::cast_slice_mut(mapped);
                        bounds = point_bounds_iter(out.iter_mut().zip(verts).zip(&used).filter_map(|((dst, vertex), &used)| {
                            let p = &vertex.pos;
                            let point = [p.x as f32, p.y as f32, p.z as f32];
                            *dst = point;
                            used.then_some(point)
                        }));
                    },
                )?;
                let bounds = bounds?;
                // bind_material only needs its usual evenly spaced samples; the storage
                // buffer still receives every source color, in original vertex order.
                let mut samples = [[0u8; 4]; MATERIAL_COLOR_SAMPLES];
                let mut sample_count = 0;
                let colors = if has_colors {
                    let stride = verts.len().div_ceil(samples.len());
                    Some(gpu.buffer_with(
                        verts.len() * 4,
                        wgpu::BufferUsages::STORAGE,
                        |mapped| {
                            let out: &mut [[u8; 4]] = bytemuck::cast_slice_mut(mapped);
                            let rgba = |i: usize| {
                                let c = &verts[i].color;
                                let [r, g, b] = [c.x, c.y, c.z].map(|v| (v * 255.0).round() as u8);
                                [r, g, b, 255]
                            };
                            for i in (0..verts.len()).step_by(stride) {
                                samples[sample_count] = rgba(i);
                                sample_count += 1;
                            }
                            for (i, dst) in out.iter_mut().enumerate() {
                                *dst = rgba(i);
                            }
                        },
                    )?)
                } else {
                    None
                };
                builder.scene.upload_ms += start.elapsed().as_secs_f64() * 1000.0;
                builder.finish_mesh(
                    UploadedVertices { positions, colors, count: verts.len(), bounds },
                    faces.len(),
                    |mirrored| {
                        debug_assert!(!mirrored); // STEP placements are already baked into the mesh.
                        gpu.buffer_with(
                            faces.len() * std::mem::size_of::<Triangle>(),
                            wgpu::BufferUsages::INDEX,
                            |mapped| {
                                let out: &mut [Triangle] = bytemuck::cast_slice_mut(mapped);
                                for (dst, face) in out.iter_mut().zip(faces) {
                                    let v = &face.verts;
                                    *dst = [v.x - base, v.y - base, v.z - base];
                                }
                            },
                        )
                    },
                    false,
                    Style {
                        colors: has_colors.then_some(&samples[..sample_count]),
                        ..style
                    },
                )
            };
            if mesh.bodies.len() > 1 {
                mesh.bodies.sort_unstable_by_key(|body| (body.entity, body.placement));
                let components = builder.reserve_components(mesh.bodies.len());
                for (body, id) in mesh.bodies.iter().zip(components) {
                    if !body.name.trim().is_empty() {
                        builder.scene.parts_review.labels.insert(id, body.name.clone());
                    }
                    upload(
                        &mut builder,
                        body.vertices.clone(),
                        body.triangles.clone(),
                        Style {
                            step: body.analytic.clone(),
                            instances: &super::explode::IDENTITY,
                            components: Some(&[id]),
                            ..Default::default()
                        },
                    )?;
                }
            } else {
                upload(
                    &mut builder,
                    0..verts.len(),
                    0..faces.len(),
                    Style {
                        step: mesh.bodies.first().and_then(|b| b.analytic.clone()),
                        ..Default::default()
                    },
                )?;
            }
            if let Some(cache) = cache {
                cache.save_async(model);
            }
        }
        "stl" => builder.add(&read_stl(&fs::read(path)?)?, &[], false, Style::default())?,
        _ => return Err("Unsupported desktop model format".into()),
    }
    if builder.scene.parts.is_empty() {
        return Err("The model contains no drawable geometry".into());
    }
    builder.scene.meters_per_unit = match path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        // The SolidWorks reader converts saved SI coordinates to millimeters.
        "sldprt" | "sldasm" | "3mf" => Some(0.001),
        "glb" | "gltf" | "ifc" | "ifczip" => Some(1.),
        _ => builder.scene.meters_per_unit,
    };
    let spans = [0, 1, 2].map(|i| f64::from(builder.max[i]) - f64::from(builder.min[i]));
    builder.scene.center = [0, 1, 2].map(|i| builder.min[i] * 0.5 + builder.max[i] * 0.5);
    builder.scene.bounds = [builder.min, builder.max];
    builder.scene.diameter = spans
        .iter()
        .map(|span| span * span)
        .sum::<f64>()
        .sqrt()
        .clamp(1e-7, f32::MAX as f64) as f32;
    builder.scene.gpu_wait_ms = uploader.wait_ms();
    builder.scene.explosion = super::explode::Explosion::new(
        builder.components,
        builder.placements,
        builder.scene.center,
        builder.scene.diameter,
        &builder.scene.parts_review.labels,
    );
    Ok(builder.scene)
}

fn read_stl(bytes: &[u8]) -> Result<Vec<Point>> {
    if let Some(header) = bytes.get(..84) {
        let count = u32::from_le_bytes(header[80..84].try_into()?) as usize;
        let records = count.checked_mul(50)
            .and_then(|size| bytes.get(84..84usize.checked_add(size)?));
        if let Some(records) = records.filter(|records| !records.is_empty()) {
            let mut points = Vec::with_capacity(count * 3);
            for record in records.chunks_exact(50) {
                for vertex in record[12..48].chunks_exact(12) {
                    let coordinate = |i| f32::from_le_bytes(vertex[i..i + 4].try_into().unwrap());
                    points.push([coordinate(0), coordinate(4), coordinate(8)]);
                }
            }
            return Ok(points);
        }
    }
    read_ascii_stl(std::str::from_utf8(bytes)?.trim_start_matches('\u{feff}'))
}

#[cfg(test)]
#[test]
fn binary_stl_uses_the_declared_records_and_ignores_trailing_bytes() {
    let mut bytes = vec![0; 84 + 50];
    bytes[..5].copy_from_slice(b"solid");
    bytes[80..84].copy_from_slice(&1u32.to_le_bytes());
    bytes[108..112].copy_from_slice(&1f32.to_le_bytes());
    bytes[124..128].copy_from_slice(&1f32.to_le_bytes());
    let expected = vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]];
    assert!(read_stl(&bytes[..bytes.len() - 1]).is_err());
    assert_eq!(read_stl(&bytes).unwrap(), expected);
    bytes.extend([0xff; 50]);
    assert_eq!(read_stl(&bytes).unwrap(), expected);
}

fn read_ascii_stl(mut input: &str) -> Result<Vec<Point>> {
    fn word<'a>(input: &mut &'a str) -> &'a str {
        let remaining = input.trim_start();
        let end = remaining
            .find(char::is_whitespace)
            .unwrap_or(remaining.len());
        let (token, tail) = remaining.split_at(end);
        *input = tail;
        token
    }

    fn expect(input: &mut &str, expected: &str) -> Result<()> {
        if word(input) != expected {
            return Err(format!("Malformed ASCII STL: expected {}", expected).into());
        }
        Ok(())
    }

    fn coordinates(input: &mut &str) -> Result<Point> {
        let mut point = [0.0f32; 3];
        for value in &mut point {
            *value = fast_float::parse(word(input))?;
            if !value.is_finite() {
                return Err("Invalid ASCII STL coordinate".into());
            }
        }
        Ok(point)
    }

    let after_name = |text: &str| text.find('\n').map_or(text.len(), |end| end + 1);
    let mut points = Vec::new();
    while !input.trim_start().is_empty() {
        expect(&mut input, "solid")?;
        input = &input[after_name(input)..];
        loop {
            match word(&mut input) {
                "endsolid" => break,
                "facet" => {
                    expect(&mut input, "normal")?;
                    coordinates(&mut input)?;
                    expect(&mut input, "outer")?;
                    expect(&mut input, "loop")?;
                    for _ in 0..3 {
                        expect(&mut input, "vertex")?;
                        points.push(coordinates(&mut input)?);
                    }
                    expect(&mut input, "endloop")?;
                    expect(&mut input, "endfacet")?;
                }
                _ => return Err("Malformed ASCII STL: expected facet or endsolid".into()),
            }
        }
        input = &input[after_name(input)..];
    }
    if points.is_empty() {
        return Err("Invalid ASCII STL geometry".into());
    }
    Ok(points)
}
