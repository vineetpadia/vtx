//! GPU to CPU copies: one copy, map and wait path for buffers and textures.
use super::Result;
use std::convert::TryInto;
use std::sync::mpsc;

/// A copy submitted to the GPU whose mapping may still be in flight.
pub struct Readback {
    buffer: wgpu::Buffer,
    receive: mpsc::Receiver<std::result::Result<(), wgpu::BufferAsyncError>>,
    /// Padded and tight bytes per row, for texture copies.
    rows: Option<(usize, usize)>,
}

impl Readback {
    /// Record a copy of the whole texture after the commands already in
    /// `encoder`, submit them, and start mapping.
    pub fn texture(device: &wgpu::Device, queue: &wgpu::Queue, mut encoder: wgpu::CommandEncoder, texture: &wgpu::Texture) -> Self {
        let tight = texture.width() * texture.format().block_copy_size(None).unwrap_or(4);
        let padded = tight.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = staging(device, u64::from(padded * texture.height()));
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: None },
            },
            texture.size(),
        );
        Self::submit(queue, encoder, buffer, Some((padded as usize, tight as usize)))
    }

    /// Copy a whole buffer, which needs COPY_SRC usage and a non-zero size.
    pub fn buffer(device: &wgpu::Device, queue: &wgpu::Queue, source: &wgpu::Buffer) -> Self {
        let buffer = staging(device, source.size());
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_buffer_to_buffer(source, 0, &buffer, 0, source.size());
        Self::submit(queue, encoder, buffer, None)
    }

    fn submit(queue: &wgpu::Queue, encoder: wgpu::CommandEncoder, buffer: wgpu::Buffer, rows: Option<(usize, usize)>) -> Self {
        queue.submit([encoder.finish()]);
        let (send, receive) = mpsc::sync_channel(1);
        buffer.slice(..).map_async(wgpu::MapMode::Read, move |status| {
            let _ = send.send(status);
        });
        Self { buffer, receive, rows }
    }

    /// The bytes once the copy has finished, without blocking.
    pub fn try_take(&self, device: &wgpu::Device) -> Result<Option<Vec<u8>>> {
        device.poll(wgpu::PollType::Poll)?;
        match self.receive.try_recv() {
            Ok(status) => {
                status?;
                Ok(Some(self.take()))
            }
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub fn wait(self, device: &wgpu::Device) -> Result<Vec<u8>> {
        device.poll(wgpu::PollType::Wait)?;
        self.receive.recv()??;
        Ok(self.take())
    }

    fn take(&self) -> Vec<u8> {
        let mapped = self.buffer.slice(..).get_mapped_range();
        let bytes = match self.rows {
            Some((padded, tight)) if padded != tight => {
                mapped.chunks_exact(padded).flat_map(|row| &row[..tight]).copied().collect()
            }
            _ => mapped.to_vec(),
        };
        drop(mapped);
        self.buffer.unmap();
        bytes
    }
}

fn staging(device: &wgpu::Device, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("VTX readback"),
        size,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    })
}

/// Blocking copy of a geometry buffer, bounded to keep the copy in memory.
pub fn read_buffer(buffer: &wgpu::Buffer, device: &wgpu::Device, queue: &wgpu::Queue) -> std::result::Result<Vec<u8>, String> {
    if buffer.size() == 0 {
        return Ok(Vec::new());
    }
    if buffer.size() > 384 * 1024 * 1024 {
        return Err("Geometry buffer exceeds the 384 MiB readback limit".into());
    }
    if !buffer.usage().contains(wgpu::BufferUsages::COPY_SRC) {
        return Err("Geometry buffer is not readable".into());
    }
    Readback::buffer(device, queue, buffer).wait(device).map_err(|e| e.to_string())
}

/// Triangle mesh decoded from the GPU vertex layouts.
pub struct Mesh {
    pub positions: Vec<[f32; 3]>,
    /// Three per triangle, indexing `positions`.
    pub indices: Vec<u32>,
    /// Row-major 3x4 placements, one per instance.
    pub instances: Vec<[[f32; 4]; 3]>,
}

/// Read a mesh drawn from `positions`. OBJ parts draw packed corners from
/// `positions` and keep their vertices in `obj`; other meshes have
/// `indices`, or none when every three positions form a triangle.
pub fn read_mesh(
    positions: &wgpu::Buffer,
    obj: Option<&wgpu::Buffer>,
    indices: Option<&wgpu::Buffer>,
    instances: Option<&wgpu::Buffer>,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
) -> std::result::Result<Mesh, String> {
    let words = |bytes: Vec<u8>| -> Vec<u32> {
        bytes.chunks_exact(4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).collect()
    };
    let floats = |bytes: Vec<u8>| -> Vec<f32> { words(bytes).into_iter().map(f32::from_bits).collect() };
    let drawn = read_buffer(positions, device, queue)?;
    let (vertices, indices) = if let Some(obj) = obj {
        // Corners pair a vertex index with a texture coordinate index.
        let corners = words(drawn).chunks_exact(2).map(|corner| corner[0]).collect();
        (floats(read_buffer(obj, device, queue)?), corners)
    } else if let Some(indices) = indices {
        (floats(drawn), words(read_buffer(indices, device, queue)?))
    } else {
        let vertices = floats(drawn);
        let count = vertices.len() as u32 / 3;
        (vertices, (0..count).collect())
    };
    let instances = match instances {
        Some(buffer) => floats(read_buffer(buffer, device, queue)?)
            .chunks_exact(12)
            .map(|m| [0, 1, 2].map(|r| [m[r * 4], m[r * 4 + 1], m[r * 4 + 2], m[r * 4 + 3]]))
            .collect(),
        None => Vec::new(),
    };
    Ok(Mesh {
        positions: vertices.chunks_exact(3).map(|p| [p[0], p[1], p[2]]).collect(),
        indices,
        instances,
    })
}
