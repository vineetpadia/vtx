use std::{
    collections::BTreeMap,
    sync::{Mutex, OnceLock},
};

use crate::three_mf::Instance;

pub const IDENTITY: [(Instance, bool); 1] = [(
    [[1., 0., 0., 0.], [0., 1., 0., 0.], [0., 0., 1., 0.]],
    false,
)];

pub struct PlacementBatch {
    pub buffer: wgpu::Buffer,
    pub base: Vec<Instance>,
    pub components: Vec<usize>,
}

pub struct Explosion {
    pub count: usize,
    pub(super) batches: Vec<PlacementBatch>,
    /// Per stage, how far each component moves by the end of that stage.
    stages: OnceLock<Vec<Vec<[f32; 3]>>>,
    /// Assembly path of each component, below any level they all share.
    paths: Vec<Vec<String>>,
    legacy_offsets: OnceLock<Vec<[f32; 3]>>,
    components: Vec<Option<[[f32; 3]; 2]>>,
    center: [f32; 3],
    diameter: f32,
    applied: Mutex<(f32, bool)>,
}

impl Explosion {
    pub fn new(
        components: Vec<Option<[[f32; 3]; 2]>>,
        batches: Vec<PlacementBatch>,
        center: [f32; 3],
        diameter: f32,
        labels: &BTreeMap<usize, String>,
    ) -> Option<Self> {
        let count = components.iter().flatten().count();
        if count < 2 {
            return None;
        }
        Some(Self {
            count,
            batches,
            stages: OnceLock::new(),
            paths: paths(&components, labels),
            legacy_offsets: OnceLock::new(),
            components,
            center,
            diameter,
            applied: Mutex::new((0., false)),
        })
    }

    pub fn bounds(&self, mut bounds: [[f32; 3]; 2], amount: f32, legacy: bool) -> [[f32; 3]; 2] {
        if amount == 0. && bounds[0][0].is_finite() {
            return bounds;
        }
        if legacy {
            let mut extent = [0.0f32; 3];
            for offset in self.legacy() {
                for axis in 0..3 {
                    extent[axis] = extent[axis].max(offset[axis].abs());
                }
            }
            for axis in 0..3 {
                bounds[0][axis] -= extent[axis] * amount;
                bounds[1][axis] += extent[axis] * amount;
            }
            return bounds;
        }
        for (id, part) in self.components.iter().enumerate() {
            if let Some([low, high]) = part {
                let offset = self.offset(id, amount, false);
                for axis in 0..3 {
                    bounds[0][axis] = bounds[0][axis].min(low[axis] + offset[axis]);
                    bounds[1][axis] = bounds[1][axis].max(high[axis] + offset[axis]);
                }
            }
        }
        bounds
    }

    /// Assembled bounds of one component.
    pub fn part_bounds(&self, id: usize) -> Option<[[f32; 3]; 2]> {
        *self.components.get(id)?
    }

    pub fn contains(&self, id: usize) -> bool {
        self.components.get(id).is_some_and(Option::is_some)
    }

    pub fn component_ids(&self) -> impl Iterator<Item = usize> + '_ {
        self.components.iter().enumerate().filter_map(|(id, bounds)| bounds.map(|_| id))
    }

    fn legacy(&self) -> &[[f32; 3]] {
        self.legacy_offsets.get_or_init(|| {
                let mut coincident = std::collections::HashMap::<[i64; 3], usize>::new();
                self.components
                    .iter()
                    .map(|bounds| {
                        let Some([low, high]) = bounds else {
                            return [0.; 3];
                        };
                        let relative =
                            AXES.map(|axis| low[axis] * 0.5 + high[axis] * 0.5 - self.center[axis]);
                        let key = relative.map(|v| {
                            (f64::from(v) / f64::from(self.diameter) * 100_000.).round() as i64
                        });
                        let rank = coincident.entry(key).or_default();
                        let mut offset = relative.map(|v| v * 1.15);
                        if *rank > 0 || key == [0; 3] {
                            let angle = (*rank as f32 + 1.) * 2.399_963;
                            let step =
                                self.diameter * (0.12 + 0.04 * (*rank as f32).sqrt()).min(0.5);
                            let direction = [angle.cos(), angle.sin(), (angle * 0.71).sin() * 0.6];
                            for axis in AXES {
                                offset[axis] += direction[axis] * step;
                            }
                        }
                        *rank += 1;
                        offset
                    })
                    .collect()
            })
    }

    /// Whether whole assemblies separate before the parts inside them.
    fn staged(&self) -> bool {
        self.steps().len() > 1
    }

    /// What has fully separated at each equal step of the slider.
    pub fn steps(&self) -> &'static [&'static str] {
        match stage_count(&self.paths) {
            1 => &["Parts"],
            2 => &["Assemblies", "Parts"],
            _ => &["Assemblies", "Subassemblies", "Parts"],
        }
    }

    fn stages(&self) -> &[Vec<[f32; 3]>] {
        self.stages.get_or_init(|| {
            if self.staged() {
                staged(&self.components, &self.paths, self.center, self.diameter)
            } else if self.count >= SPREAD_COUNT {
                // Stacking hundreds of parts along six lanes loses the shape
                // of the assembly. Spread them about its center instead.
                vec![self.legacy().to_vec()]
            } else {
                vec![plan(&self.components, self.center, self.diameter)]
            }
        })
    }

    /// Where a component is, relative to its assembled position.
    pub fn offset(&self, component: usize, amount: f32, legacy: bool) -> [f32; 3] {
        if amount == 0. {
            return [0.; 3];
        }
        if legacy {
            return self.legacy()[component].map(|v| v * amount);
        }
        let stages = self.stages();
        let mut total = [0.; 3];
        for (i, stage) in stages.iter().enumerate() {
            let progress = (amount * stages.len() as f32 - i as f32).clamp(0., 1.);
            for axis in AXES {
                total[axis] += stage[component][axis] * progress;
            }
        }
        total
    }

    /// How far a component moves along `direction`.
    pub fn displacement(&self, component: usize, direction: [f32; 3], amount: f32, legacy: bool) -> f32 {
        if amount == 0. {
            0.
        } else {
            let offset = self.offset(component, amount, legacy);
            AXES.iter().map(|&i| offset[i] * direction[i]).sum::<f32>()
        }
    }

    /// Translation currently written to a component's instance matrices.
    pub fn applied_offset(&self, component: usize) -> [f32; 3] {
        let (amount, legacy) = *self.applied.lock().unwrap();
        if amount == 0. {
            return [0.; 3];
        }
        self.offset(component, amount, legacy)
    }

    pub fn guides(&self, amount: f32, visible: impl Fn(usize) -> bool) -> Vec<([f32; 3], [f32; 3])> {
        // Hundreds of guides hide the parts they are meant to explain.
        if self.count >= SPREAD_COUNT {
            return Vec::new();
        }
        self.components
            .iter()
            .enumerate()
            .filter_map(|(id, bounds)| {
                let [lo, hi] = bounds.as_ref()?;
                let offset = self.offset(id, amount, false);
                if offset == [0.; 3] || !visible(id) {
                    return None;
                }
                let start = AXES.map(|i| lo[i] * 0.5 + hi[i] * 0.5);
                let end = AXES.map(|i| start[i] + offset[i]);
                Some((start, end))
            })
            .collect()
    }

    pub fn apply(&self, queue: &wgpu::Queue, amount: f32, legacy: bool) {
        let mut applied = self.applied.lock().unwrap();
        let state = (amount, legacy && amount != 0.);
        if *applied == state {
            return;
        }
        let offsets: Vec<_> = (0..self.components.len()).map(|id| self.offset(id, amount, legacy)).collect();
        for batch in &self.batches {
            let size = wgpu::BufferSize::new(batch.buffer.size()).unwrap();
            let fill = |matrices: &mut [Instance]| {
                for ((matrix, base), &component) in
                    matrices.iter_mut().zip(&batch.base).zip(&batch.components)
                {
                    *matrix = *base;
                    for (row, offset) in matrix.iter_mut().zip(offsets[component]) {
                        row[3] += offset;
                    }
                }
            };
            if let Some(mut upload) = queue.write_buffer_with(&batch.buffer, 0, size) {
                fill(bytemuck::cast_slice_mut(&mut upload));
            } else {
                let mut matrices = batch.base.clone();
                fill(&mut matrices);
                queue.write_buffer(&batch.buffer, 0, bytemuck::cast_slice(&matrices));
            }
        }
        *applied = state;
    }
}

/// Split labels into levels, dropping leading levels every component shares.
fn paths(components: &[Option<[[f32; 3]; 2]>], labels: &BTreeMap<usize, String>) -> Vec<Vec<String>> {
    let mut paths: Vec<Vec<String>> = (0..components.len())
        .map(|id| {
            let label = labels.get(&id).map_or("", String::as_str);
            label.split('/').filter(|s| !s.trim().is_empty()).map(str::to_owned).collect()
        })
        .collect();
    let used: Vec<_> = (0..components.len()).filter(|&id| components[id].is_some()).collect();
    while let Some(first) = used.first().map(|&id| paths[id].clone()) {
        if used.iter().any(|&id| paths[id].len() < 2 || paths[id][0] != first[0]) {
            break;
        }
        for &id in &used {
            paths[id].remove(0);
        }
    }
    paths
}

/// Two stages of assemblies, then single parts. Shallower models need fewer.
const MAX_STAGES: usize = 3;

fn stage_count(paths: &[Vec<String>]) -> usize {
    paths.iter().map(Vec::len).max().unwrap_or(1).clamp(1, MAX_STAGES)
}

type Box3 = [[f32; 3]; 2];

fn join(a: Box3, b: Box3) -> Box3 {
    [AXES.map(|i| a[0][i].min(b[0][i])), AXES.map(|i| a[1][i].max(b[1][i]))]
}

fn middle([lo, hi]: Box3) -> [f32; 3] {
    AXES.map(|i| lo[i] * 0.5 + hi[i] * 0.5)
}

fn staged(components: &[Option<Box3>], paths: &[Vec<String>], center: [f32; 3], diameter: f32) -> Vec<Vec<[f32; 3]>> {
    let count = stage_count(paths);
    // Everything with the same first `level` names moves as one; a component
    // placed higher up is a group of its own.
    let key = |id: usize, level: usize| -> (&[String], usize) {
        if level < count && paths[id].len() > level { (&paths[id][..level], usize::MAX) } else { (&paths[id][..], id) }
    };
    let mut stages = vec![vec![[0.; 3]; components.len()]; count];
    // Work outward from the parts, so each group is as large as its own
    // contents will become when the groups around it are placed.
    let mut current: Vec<Option<Box3>> = components.to_vec();
    for level in (0..count).rev() {
        let mut parents: BTreeMap<(&[String], usize), BTreeMap<(&[String], usize), Vec<usize>>> = BTreeMap::new();
        for id in (0..components.len()).filter(|&id| components[id].is_some()) {
            let parent = if level == 0 { (&[][..], usize::MAX) } else { key(id, level) };
            parents.entry(parent).or_default().entry(key(id, level + 1)).or_default().push(id);
        }
        for groups in parents.into_values().filter(|groups| groups.len() > 1) {
            let bounds: Vec<Box3> = groups.values()
                .map(|ids| ids.iter().filter_map(|&id| current[id]).reduce(join).unwrap()).collect();
            let whole = bounds.iter().copied().reduce(join).unwrap();
            let span = AXES.map(|i| whole[1][i] - whole[0][i]);
            let size = span.iter().map(|v| v * v).sum::<f32>().sqrt();
            let origin = if level == 0 { center } else { middle(whole) };
            let moves = if groups.len() <= LANES && size > diameter * 1e-6 {
                plan(&bounds.iter().copied().map(Some).collect::<Vec<_>>(), middle(whole), size)
            } else {
                bounds.iter().map(|&b| { let m = middle(b); AXES.map(|i| (m[i] - origin[i]) * 0.8) }).collect()
            };
            for (ids, offset) in groups.values().zip(moves) {
                for &id in ids {
                    stages[level][id] = offset;
                    if let Some(b) = &mut current[id] {
                        *b = b.map(|p| AXES.map(|i| p[i] + offset[i]));
                    }
                }
            }
        }
    }
    stages
}

/// Up to this many siblings are placed clear of each other; more spread out.
const LANES: usize = 24;

type Bounds = [[f64; 3]; 2];
type Motion = [f64; 3];
const AXES: [usize; 3] = [0, 1, 2];
/// Assemblies this large spread proportionally instead of clearing every part.
const SPREAD_COUNT: usize = 160;
const GAP: f64 = 0.085;
const EPSILON: f64 = 1e-6;

#[derive(Clone, Copy)]
struct Component {
    bounds: Bounds,
    size: Motion,
    center: Motion,
    motion: Motion,
    id: usize,
}

impl Component {
    fn area(self) -> f64 {
        let [x, y, z] = self.size;
        (x * y).max(y * z).max(z * x)
    }

    fn overlaps_across(self, other: Self, axis: usize, fraction: f64) -> bool {
        AXES.iter().copied().all(|i| {
            i == axis
                || self.bounds[1][i].min(other.bounds[1][i])
                    - self.bounds[0][i].max(other.bounds[0][i])
                    > EPSILON.max(fraction * self.size[i].min(other.size[i]))
        })
    }

    fn distance_past(self, other: Self, axis: usize, sign: f64) -> f64 {
        if sign > 0. {
            other.bounds[1][axis] - self.bounds[0][axis]
        } else {
            self.bounds[1][axis] - other.bounds[0][axis]
        }
    }

    fn near(self, axis: usize, sign: f64) -> f64 {
        if sign > 0. {
            self.bounds[0][axis]
        } else {
            -self.bounds[1][axis]
        }
    }
}

fn crosses_during_move(part: Component, other: Component, motion: Motion) -> bool {
    let mut enter: f64 = 0.;
    let mut exit: f64 = 1.;
    let mut initially_overlapping = true;
    for axis in AXES {
        let speed = motion[axis] - other.motion[axis];
        let low = other.bounds[0][axis] - part.bounds[1][axis] + EPSILON;
        let high = other.bounds[1][axis] - part.bounds[0][axis] - EPSILON;
        initially_overlapping &= low < 0. && high > 0.;
        if speed.abs() < 1e-8 {
            if low >= 0. || high <= 0. {
                return false;
            }
        } else {
            let a = low / speed;
            let b = high / speed;
            enter = enter.max(a.min(b));
            exit = exit.min(a.max(b));
            if exit <= enter {
                return false;
            }
        }
    }
    !initially_overlapping
}

fn plan(components: &[Option<[[f32; 3]; 2]>], center: [f32; 3], diameter: f32) -> Vec<[f32; 3]> {
    let scale = 2. / f64::from(diameter);
    let mut parts: Vec<_> = components
        .iter()
        .enumerate()
        .filter_map(|(id, bounds)| {
            let bounds = bounds.as_ref()?.map(|point| {
                AXES.map(|axis| (f64::from(point[axis]) - f64::from(center[axis])) * scale)
            });
            Some(Component {
                bounds,
                size: AXES.map(|axis| bounds[1][axis] - bounds[0][axis]),
                center: AXES.map(|axis| (bounds[0][axis] + bounds[1][axis]) * 0.5),
                motion: [0.; 3],
                id,
            })
        })
        .collect();
    let mut offsets = vec![[0.; 3]; components.len()];
    if parts.len() < 2 {
        return offsets;
    }
    let mut anchor_index = 0;
    for index in 1..parts.len() {
        if parts[index].area() > parts[anchor_index].area() {
            anchor_index = index;
        }
    }
    let anchor = parts.remove(anchor_index);
    let mut axes_by_size = AXES;
    axes_by_size.sort_by(|&a, &b| anchor.size[a].total_cmp(&anchor.size[b]));
    let [shortest, middle, longest] = axes_by_size;
    let thin = (anchor.size[shortest] < anchor.size[middle] * 0.46).then_some(shortest);
    let long = (anchor.size[longest] > anchor.size[middle] * 4.).then_some(longest);
    let mut lanes: [Vec<Component>; 6] = std::array::from_fn(|_| Vec::new());
    for part in parts {
        let relative = AXES.map(|axis| part.center[axis] - anchor.center[axis]);
        let (axis, sign) =
            if let Some(axis) = thin.filter(|&axis| part.overlaps_across(anchor, axis, 0.16)) {
                (axis, if relative[axis] < -EPSILON { -1. } else { 1. })
            } else {
                let mut best = (f64::INFINITY, 0, 1.);
                for axis in AXES {
                    for sign in [1., -1.] {
                        let score = part.distance_past(anchor, axis, sign).max(0.)
                            - relative[axis] * sign * 0.25;
                        if score < best.0 {
                            best = (score, axis, sign);
                        }
                    }
                }
                (best.1, best.2)
            };
        lanes[axis * 2 + usize::from(sign < 0.)].push(part);
    }
    let mut ordered = Vec::new();
    for (lane_index, lane) in lanes.iter_mut().enumerate() {
        let axis = lane_index / 2;
        let sign = if lane_index % 2 == 0 { 1. } else { -1. };
        lane.sort_by(|a, b| {
            a.near(axis, sign)
                .total_cmp(&b.near(axis, sign))
                .then(a.id.cmp(&b.id))
        });
        let mut furthest = f64::NEG_INFINITY;
        for index in 0..lane.len() {
            let part = lane[index];
            let mut distance = part.distance_past(anchor, axis, sign).max(0.) + GAP;
            let first = index.saturating_sub(128);
            if let Some(old) = first.checked_sub(1).map(|i| lane[i]) {
                furthest =
                    furthest.max(old.near(axis, sign) + old.size[axis] + sign * old.motion[axis]);
                distance = distance.max(furthest + GAP - part.near(axis, sign));
            }
            for &other in &lane[first..index] {
                if part.overlaps_across(other, axis, 0.) {
                    distance = distance.max(
                        part.distance_past(other, axis, sign) + sign * other.motion[axis] + GAP,
                    );
                }
            }
            lane[index].motion[axis] = distance * sign;
            ordered.push(lane[index]);
        }
    }
    if ordered.len() < SPREAD_COUNT {
        ordered.sort_by(|a, b| {
            let distance =
                |part: &Component| part.motion.iter().map(|value| value * value).sum::<f64>();
            distance(a).total_cmp(&distance(b)).then(a.id.cmp(&b.id))
        });
        let mut placed = vec![anchor];
        let mut intervals = Vec::<[f64; 2]>::with_capacity(ordered.len());
        for part in &mut ordered {
            let relative = AXES.map(|axis| part.center[axis] - anchor.center[axis]);
            let original_axis = AXES
                .iter()
                .copied()
                .find(|&axis| part.motion[axis] != 0.)
                .unwrap();
            let rail = long.filter(|&axis| {
                part.overlaps_across(anchor, axis, 0.4)
                    && relative[axis].abs() < anchor.size[axis] * 0.55
                    && relative[axis].abs() + part.size[axis] * 0.25 > EPSILON
            });
            let preferred = rail.unwrap_or(original_axis);
            let direction = rail.map_or(part.motion[original_axis].signum(), |axis| {
                if relative[axis] < 0. {
                    -1.
                } else {
                    1.
                }
            });
            let mut best = (f64::INFINITY, part.motion);
            for axis in AXES {
                for sign in [1., -1.] {
                    let mut distance = GAP;
                    if part.overlaps_across(anchor, axis, 0.) {
                        distance += part.distance_past(anchor, axis, sign).max(0.);
                    }
                    intervals.clear();
                    for &other in &placed {
                        if !AXES.iter().copied().all(|i| {
                            i == axis
                                || (part.bounds[1][i]
                                    > other.bounds[0][i] + other.motion[i] + EPSILON
                                    && part.bounds[0][i]
                                        < other.bounds[1][i] + other.motion[i] - EPSILON)
                        }) {
                            continue;
                        }
                        let low = sign * other.motion[axis]
                            - other.distance_past(*part, axis, sign)
                            - GAP;
                        let high =
                            sign * other.motion[axis] + part.distance_past(other, axis, sign) + GAP;
                        if high > distance && high > low {
                            intervals.push([low, high]);
                        }
                    }
                    intervals.sort_by(|a, b| a[0].total_cmp(&b[0]));
                    for &[low, high] in &intervals {
                        if low >= distance {
                            break;
                        }
                        distance = distance.max(high);
                    }
                    let mut motion = [0.; 3];
                    motion[axis] = sign * distance;
                    let crossings = placed
                        .iter()
                        .filter(|&&other| crosses_during_move(*part, other, motion))
                        .count();
                    let axis_cost = if axis == preferred {
                        0.
                    } else if rail.is_some() {
                        1.1
                    } else if thin == Some(preferred) {
                        0.38
                    } else {
                        0.09
                    };
                    let side_cost = if axis == preferred && sign != direction {
                        if thin == Some(preferred) {
                            0.55
                        } else {
                            0.14
                        }
                    } else {
                        0.
                    };
                    let score = distance + axis_cost + side_cost + crossings as f64 * 3.;
                    if score < best.0 {
                        best = (score, motion);
                    }
                }
            }
            part.motion = best.1;
            placed.push(*part);
        }
    }
    for part in ordered {
        offsets[part.id] = part.motion.map(|distance| (distance / scale) as f32);
    }
    offsets
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rail_carriage_moves_along_the_rail() {
        let rail = Some([[-0.03, -1., -0.02], [0.03, 1., 0.02]]);
        let carriage = Some([[-0.07, -0.13, -0.02], [0.07, 0.09, 0.04]]);
        let moves = plan(&[rail, carriage], [0.; 3], 2.);
        assert_eq!(moves[0], [0.; 3]);
        assert!(moves[1][1] < -1.09);
        assert_eq!([moves[1][0], moves[1][2]], [0.; 2]);
    }

    #[test]
    fn large_assemblies_keep_their_shape_when_exploded() {
        let components: Vec<_> = (0..216).map(|i| {
            let p = [i % 6, i / 6 % 6, i / 36].map(|v| v as f32 * 2. - 5.);
            Some([p.map(|v| v - 0.5), p.map(|v| v + 0.5)])
        }).collect();
        let explosion = Explosion::new(components, Vec::new(), [0.; 3], 19., &BTreeMap::new()).unwrap();
        let [lo, hi] = explosion.bounds([[-5.5; 3], [5.5; 3]], 1., false);
        let spans = AXES.map(|i| hi[i] - lo[i]);
        assert!(spans.iter().all(|&s| (s - spans[0]).abs() < 1e-3 && s > 20.), "{spans:?}");
    }

    #[test]
    fn assemblies_move_whole_before_their_parts() {
        let unit = |x: f32, y: f32| Some([[x, y, 0.], [x + 1., y + 1., 1.]]);
        let components = vec![unit(0., 0.), unit(1., 0.), unit(0., 1.), unit(1., 1.), None];
        let labels: BTreeMap<_, _> = ["Top/Left/Bolt", "Top/Right/Bolt", "Top/Left/Plate", "Top/Right/Plate"]
            .iter().enumerate().map(|(i, s)| (i, s.to_string())).collect();
        let e = Explosion::new(components.clone(), Vec::new(), [1., 1., 0.5], 3., &labels).unwrap();
        // The shared "Top" level is not a step of its own.
        assert_eq!(e.steps(), ["Assemblies", "Parts"]);
        for amount in [0.2, 0.5] {
            assert_eq!(e.offset(0, amount, false), e.offset(2, amount, false));
            assert_eq!(e.offset(1, amount, false), e.offset(3, amount, false));
            assert_ne!(e.offset(0, amount, false), e.offset(1, amount, false));
        }
        assert_ne!(e.offset(0, 1., false), e.offset(2, 1., false));
        assert_eq!(e.offset(0, 0., false), [0.; 3]);
        // No two parts overlap once everything is apart.
        let moved: Vec<_> = (0..4).map(|id| {
            let o = e.offset(id, 1., false);
            components[id].unwrap().map(|p| AXES.map(|i| p[i] + o[i]))
        }).collect();
        for a in 0..4 {
            for b in 0..a {
                assert!(AXES.iter().any(|&i| moved[a][0][i] >= moved[b][1][i] || moved[b][0][i] >= moved[a][1][i]), "{a} {b}");
            }
        }
    }

    #[test]
    fn stack_clears_a_fixed_base_and_preserves_its_order() {
        let base = Some([[-0.5, -0.5, -0.1], [0.5, 0.5, 0.1]]);
        let inner = Some([[-0.125, -0.125, 0.03], [0.125, 0.125, 0.13]]);
        let outer = Some([[-0.125, -0.125, 0.10], [0.125, 0.125, 0.20]]);
        let moves = plan(&[base, inner, outer], [0.; 3], 1.45);
        assert_eq!(moves[0], [0.; 3]);
        assert!(0.03 + moves[1][2] > 0.10);
        assert!(0.10 + moves[2][2] > 0.13 + moves[1][2]);
    }
}
