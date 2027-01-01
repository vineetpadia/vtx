//! Bounded, on-demand snapshot of the assembled triangle mesh. Handles are
//! live: discard a read spanning a change to the scene or explode offsets.
use super::{model::Scene, readback, vec3::P};
use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicBool, Ordering},
};

pub type Triangle = [P; 3];

// Both panels can outlive a tool change. Keep the latest request on the UI
// side until the previous worker (possibly in a GPU wait) has really exited.
// No thread, polling, or retained snapshot when neither tool has work.
static WORKING: AtomicBool = AtomicBool::new(false);

pub(super) struct Worker(());

impl Worker {
    pub(super) fn acquire() -> Option<Self> {
        WORKING
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| Self(()))
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        WORKING.store(false, Ordering::Release);
    }
}

/// A component or an anonymous mesh placement, not necessarily a closed solid.
#[derive(Clone, Debug)]
pub struct Body {
    pub component: Option<usize>,
    pub triangles: Vec<Triangle>,
}

// Bound staging and decoding (count shared OBJ vertices once per run) as well as
// expanded topology. Never sample triangles for a closed-solid test.
pub(super) const MAX_TRIANGLES: usize = 1_000_000;
pub(super) const MAX_PLACEMENTS: usize = 65_536;
const MAX_BYTES: u64 = 128 * 1024 * 1024;
const TOO_LARGE: &str =
    "Too large to verify. Select a smaller part (up to 1M triangles and 128 MiB of mesh data).";

pub struct Snapshot {
    sources: Vec<Source>,
}

struct Source {
    positions: wgpu::Buffer,
    obj: Option<wgpu::Buffer>,
    indices: Option<wgpu::Buffer>,
    instances: Option<wgpu::Buffer>,
    count: usize,
    draws: Vec<Draw>,
}

struct Draw {
    index: usize,
    component: Option<usize>,
    shift: [f32; 3],
    reverse: bool,
}

impl Snapshot {
    /// UI thread: retain buffer handles and placement metadata only. Includes
    /// hidden triangles; no GPU submission, mapping or waiting here.
    pub fn capture(scene: &Scene, selection: Option<usize>) -> Result<Self, String> {
        Self::capture_scope(scene, [selection, None])
    }

    pub fn capture_scope(scene: &Scene, selection: [Option<usize>; 2]) -> Result<Self, String> {
        Self::bounded(scene, selection, MAX_TRIANGLES, MAX_BYTES)
    }

    pub fn for_export(scene: &Scene, gpu: &super::model::Uploader) -> Result<Self, String> {
        // Exports run one at a time, outside the analysis budget. Snapshot mutable
        // transforms before the user can change the explode slider again.
        let mut snapshot = Self::bounded(scene, [None; 2], 8_000_000, 512 * 1024 * 1024)
            .map_err(|e| if e == TOO_LARGE { "Export exceeds 8M triangles or 512 MiB of source buffers".to_string() } else { e })?;
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        for src in &mut snapshot.sources {
            if let Some(buffer) = &mut src.instances {
                let copy = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("Export transforms"), size: buffer.size(),
                    usage: wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                encoder.copy_buffer_to_buffer(buffer, 0, &copy, 0, buffer.size());
                *buffer = copy;
            }
        }
        gpu.queue.submit([encoder.finish()]);
        Ok(snapshot)
    }

    fn bounded(scene: &Scene, selection: [Option<usize>; 2], mut remaining: usize, mut bytes: u64) -> Result<Self, String> {
        let mut sources: Vec<Source> = Vec::new();
        let mut placements = MAX_PLACEMENTS;
        if scene.raster_size.is_some() || scene.triangles == 0 {
            return Err("No triangle mesh to measure.".into());
        }
        for part in &scene.parts {
            if part.lines || part.points || part.count == 0 {
                continue;
            }
            let batch = part.instances.as_ref();
            let n = batch.map_or(1, |b| b.count as usize);
            let mut draws = Vec::new();
            for index in 0..n {
                let component = batch.and_then(|b| b.components.get(index)).copied();
                if selection[0].is_some()
                    && (component.is_none() || !selection.contains(&component))
                {
                    continue;
                }
                placements = placements
                    .checked_sub(1)
                    .ok_or("Too many mesh placements to inspect.")?;
                if part.count % 3 != 0 {
                    return Err("Invalid triangle count".into());
                }
                remaining = remaining
                    .checked_sub(part.count as usize / 3)
                    .ok_or(TOO_LARGE)?;
                let shift = match component.zip(scene.explosion.as_ref()) {
                    Some((id, e)) if e.contains(id) => e.applied_offset(id),
                    Some(_) => return Err("Invalid mesh component".into()),
                    None => [0.; 3],
                };
                // An all-mirrored batch already has reversed primary indices.
                let reverse = batch
                    .is_some_and(|b| b.positive_count != 0 && index >= b.positive_count as usize);
                draws.push(Draw {
                    index,
                    component,
                    shift,
                    reverse,
                });
            }
            if draws.is_empty() {
                continue;
            }
            if sources.len() >= 8192 {
                return Err("Too many mesh buffers. Select a smaller part.".into());
            }
            let instances = batch.map(|b| &b.transforms);
            for buffer in [
                Some(&part.positions),
                part.source_positions.as_ref().filter(|obj| {
                    sources.last().and_then(|s| s.obj.as_ref()) != Some(*obj) || instances.is_some()
                }),
                part.indices.as_ref(),
                instances,
            ]
            .iter()
            .flatten()
            {
                bytes = bytes.checked_sub(buffer.size()).ok_or(TOO_LARGE)?;
            }
            sources.push(Source {
                positions: part.positions.clone(),
                obj: part.source_positions.clone(),
                indices: part.indices.clone(),
                instances: instances.cloned(),
                count: part.count as usize,
                draws,
            });
        }
        if sources.is_empty() {
            return Err("No triangles in this selection.".into());
        }
        Ok(Self { sources })
    }

    /// Compare with `scene.explosion.applied_offset` while the read is pending.
    pub fn offsets(&self) -> BTreeMap<usize, [f32; 3]> {
        self.sources
            .iter()
            .flat_map(|s| &s.draws)
            .filter_map(|d| d.component.map(|id| (id, d.shift)))
            .collect()
    }

    /// Worker thread. Coordinates are assembled world positions in model units.
    /// A blocking GPU read already submitted cannot itself be interrupted.
    pub fn read(
        self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        stop: &AtomicBool,
    ) -> Result<Vec<Body>, String> {
        // Material splits (including OBJ corners) must close together. Separate
        // components may touch or coincide without sharing topology.
        let mut bodies = BTreeMap::<(Option<usize>, usize), Vec<Triangle>>::new();
        let mut serial = 0;
        let mut previous = None;
        for src in self.sources {
            if stop.load(Ordering::Relaxed) {
                return Err("Cancelled".into());
            }
            // Consecutive OBJ material groups use the same vertex table.
            // Only their packed (vertex, UV) corner stream changes.
            let mesh = match previous.take() {
                Some((obj, positions))
                    if src.obj.as_ref() == Some(&obj) && src.instances.is_none() =>
                {
                    let corners = readback::read_buffer(&src.positions, device, queue)?;
                    let indices = corners
                        .chunks_exact(8)
                        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                        .collect();
                    readback::Mesh {
                        positions,
                        indices,
                        instances: Vec::new(),
                    }
                }
                _ => readback::read_mesh(
                    &src.positions,
                    src.obj.as_ref(),
                    src.indices.as_ref(),
                    src.instances.as_ref(),
                    device,
                    queue,
                )?,
            };
            let repeated = src.draws.len() > 1;
            for draw in src.draws {
                // Some formats instance without exposing selectable components.
                let copy = if repeated && draw.component.is_none() {
                    serial += 1;
                    serial
                } else {
                    0
                };
                let faces = bodies.entry((draw.component, copy)).or_default();
                append(
                    &mesh,
                    src.count,
                    &draw,
                    src.instances.is_some(),
                    faces,
                    stop,
                )?;
            }
            if let Some(obj) = src.obj {
                previous = Some((obj, mesh.positions));
            }
        }
        if stop.load(Ordering::Relaxed) {
            return Err("Cancelled".into());
        }
        Ok(bodies
            .into_iter()
            .map(|((component, _), triangles)| Body {
                component,
                triangles,
            })
            .collect())
    }
}

fn append(
    mesh: &readback::Mesh,
    count: usize,
    draw: &Draw,
    instanced: bool,
    faces: &mut Vec<Triangle>,
    stop: &AtomicBool,
) -> Result<(), String> {
    let indices = mesh
        .indices
        .get(..count)
        .filter(|_| count % 3 == 0)
        .ok_or("Invalid triangle count")?;
    let matrix = if instanced {
        let rows = mesh
            .instances
            .get(draw.index)
            .ok_or("Missing mesh placement")?;
        Some(rows.map(|r| r.map(f64::from)))
    } else {
        None
    };
    let point = |id: u32| -> Result<P, String> {
        let p = mesh
            .positions
            .get(id as usize)
            .ok_or("Invalid vertex index")?
            .map(f64::from);
        let world = matrix.map_or(p, |m| {
            [0, 1, 2].map(|i| {
                let [x, y, z, t] = m[i];
                x * p[0] + y * p[1] + z * p[2] + (t - f64::from(draw.shift[i]))
            })
        });
        if !world.iter().all(|x| x.is_finite()) {
            return Err("Non-finite mesh coordinates".into());
        }
        Ok(world)
    };
    if stop.load(Ordering::Relaxed) {
        return Err("Cancelled".into());
    }
    faces.reserve(count / 3);
    for (i, t) in indices.chunks_exact(3).enumerate() {
        if i % 4096 == 0 && stop.load(Ordering::Relaxed) {
            return Err("Cancelled".into());
        }
        let mut face = [point(t[0])?, point(t[1])?, point(t[2])?];
        if draw.reverse {
            face.swap(1, 2);
        }
        faces.push(face);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexed_box_with_mirror_scale_and_explode_offset() {
        let mesh = readback::Mesh {
            positions: (0..8)
                .map(|i| [0, 1, 2].map(|a| ((i >> a) & 1) as f32))
                .collect(),
            indices: vec![
                0, 2, 3, 0, 3, 1, 4, 5, 7, 4, 7, 6, 0, 1, 5, 0, 5, 4, 2, 6, 7, 2, 7, 3, 0, 4, 6, 0,
                6, 2, 1, 3, 7, 1, 7, 5,
            ],
            instances: vec![[[-2., 0., 0., 15.], [0., 3., 0., 0.], [0., 0., 4., 0.]]],
        };
        let draw = Draw {
            index: 0,
            component: Some(2),
            shift: [5., 0., 0.],
            reverse: true,
        };
        let mut faces = Vec::new();
        let stop = AtomicBool::new(false);
        append(&mesh, 36, &draw, true, &mut faces, &stop).unwrap();
        assert_eq!(faces[0], [[10., 0., 0.], [8., 3., 0.], [10., 3., 0.]]);
        use super::super::vec3::{cross, length, sub};
        let area: f64 = faces
            .iter()
            .map(|&[a, b, c]| length(cross(sub(b, a), sub(c, a))) * 0.5)
            .sum();
        assert_eq!(area, 52.);
        let s = super::super::health::solid(&faces, &stop).unwrap();
        assert_eq!(s.volume, 24.);
        assert_eq!(s.centroid, [9., 1.5, 2.]);
    }

    #[test]
    fn malformed_buffers_and_cancellation_never_produce_partial_results() {
        let mut mesh = readback::Mesh {
            positions: vec![[0.; 3], [1.; 3], [f32::NAN; 3]],
            indices: vec![0, 1, 2],
            instances: vec![],
        };
        let draw = Draw {
            index: 0,
            component: None,
            shift: [0.; 3],
            reverse: false,
        };
        let stop = AtomicBool::new(false);
        assert!(append(&mesh, 3, &draw, false, &mut vec![], &stop).is_err());
        mesh.indices[2] = 3;
        assert!(append(&mesh, 3, &draw, false, &mut vec![], &stop).is_err());
        assert!(append(&mesh, 6, &draw, false, &mut vec![], &stop).is_err());
        assert!(append(&mesh, 3, &draw, true, &mut vec![], &stop).is_err());
        mesh.indices[2] = 0;
        stop.store(true, Ordering::Relaxed);
        assert_eq!(
            append(&mesh, 3, &draw, false, &mut vec![], &stop).unwrap_err(),
            "Cancelled"
        );
    }
}
