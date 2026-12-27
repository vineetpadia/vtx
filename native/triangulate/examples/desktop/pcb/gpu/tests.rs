use super::super::Object;
use super::*;

fn item(kind: Kind, layer: usize, shape: Shape) -> Object {
    Object {
        uuid: None,
        contour: 0,
        kind,
        layers: vec![layer],
        net: 0,
        component: None,
        contact: None,
        fill: Default::default(),
        secondary: false,
        width: 0,
        drill: None,
        shapes: vec![shape],
    }
}

fn fixture() -> Board {
    let mm = 1_000_000;
    let mut track = item(Kind::Track, 0, Shape::Stroke([mm, 0], [5 * mm, 0], mm));
    track.net = 1;
    let mut pad = item(
        Kind::Pad,
        1,
        Shape::Rect {
            center: [-3 * mm, 0],
            size: [4 * mm, 3 * mm],
            angle: 0.,
            radius: 750_000,
        },
    );
    pad.layers.push(2);
    pad.drill = Some(([-3_500_000, 0], [-2_500_000, 0], mm));
    let zone = item(
        Kind::Zone,
        0,
        Shape::Polygon(vec![
            [0, 3 * mm],
            [6 * mm, 3 * mm],
            [6 * mm, 6 * mm],
            [0, 6 * mm],
        ]),
    );
    let arc = item(
        Kind::Graphic,
        2,
        Shape::Arc([-2 * mm, -4 * mm], [0, -6 * mm], [2 * mm, -4 * mm], mm),
    );
    let mut label = item(
        Kind::Text,
        1,
        Shape::Text {
            at: [-4 * mm, -4 * mm],
            size: [2 * mm; 2],
            angle: 0.,
            mirror: false,
            style: Default::default(),
            text: "T".into(),
        },
    );
    label.width = 500_000;
    Board {
        layers: vec!["F.Cu".into(), "B.Cu".into(), "Edge.Cuts".into()],
        nets: vec![String::new(), "GND".into()],
        objects: vec![track, pad, zone, arc, label],
        ..Default::default()
    }
}
fn view() -> Display {
    Display {
        center: [0.; 2],
        scale: 4.,
        flip: false,
        visible: vec![true; 3],
        active: 0,
        dim: false,
        opacity: 1.,
        kinds: [true; 7],
        selected: None,
        highlight: None,
        marks: None,
        grid: 0.,
    }
}

#[test]
fn fractured_contour_preserves_holes_in_both_windings() {
    // Two return bridges, including a diagonal, repeated vertices and a
    // repeated first vertex. No filled triangle may bridge either hole.
    let mut path = vec![
        [0, 0],
        [100, 0],
        [100, 20],
        [80, 20],
        [70, 20],
        [70, 40],
        [80, 40],
        [80, 20],
        [100, 20],
        [100, 100],
        [0, 100],
        [20, 80],
        [40, 80],
        [40, 60],
        [20, 60],
        [20, 80],
        [0, 100],
        [0, 100],
        [0, 0],
    ];
    for _ in 0..2 {
        let mut area = 0.;
        let ok = fill::triangulate(&path, &AtomicBool::new(false), |a, b| {
            let y = (a[2] + b[2]) / 2.;
            let left = (a[0] + b[0]) / 2.;
            let right = (a[1] + b[1]) / 2.;
            if (20.0..40.).contains(&y) {
                assert!(right <= 70. || left >= 80.);
            }
            if (60.0..80.).contains(&y) {
                assert!(right <= 20. || left >= 40.);
            }
            area += (right - left) * (b[2] - a[2]);
        })
        .unwrap();
        assert!(ok);
        assert_eq!(area, 9400.);
        path.reverse();
    }
}

#[test]
fn bad_copper_is_reported_and_valid_geometry_survives() {
    let mut board = fixture();
    let out = &mut board.objects[2].shapes;
    out.push(Shape::Polygon(vec![[0, 0], [1, 0], [2, 0]]));
    out.push(Shape::Polygon(vec![[0, 0], [10, 10], [0, 10], [10, 0]]));
    let g = Geometry::build(&board, &AtomicBool::new(false)).unwrap();
    assert!(g.warnings().iter().any(|s| s.contains("missing")));
    assert!(g.warnings().iter().any(|s| s.contains("self-crossing")));
    assert_eq!(g.buckets[2].fills.data.len(), 3);
    let cancelled = Geometry::build(&board, &AtomicBool::new(true));
    assert_eq!(cancelled.err().as_deref(), Some("Cancelled"));
}

#[test]
fn instanced_once_and_spatially_partitioned() {
    let mut board = Board {
        layers: vec!["F.Cu".into(), "B.Cu".into()],
        ..Default::default()
    };
    for i in 0..2 * BLOCK {
        let p = if i % 2 == 0 {
            [1_000_000, 0]
        } else {
            [-1_000_000, 0]
        };
        let mut o = item(Kind::Track, 0, Shape::Stroke(p, p, 1000));
        o.layers.push(1);
        board.objects.push(o);
    }
    let g = Geometry::build(&board, &AtomicBool::new(false)).unwrap();
    assert_eq!(size_of::<Camera>(), 160);
    assert_eq!(size_of::<Rectangle>(), 32);
    assert_eq!(g.bytes(), (24 + 8) * board.objects.len());
    assert_eq!(g.buckets.len(), 1);
    let blocks = &g.buckets[0].lines.blocks;
    assert_eq!(blocks.len(), 2);
    let mut d = view();
    d.center[0] = 1.;
    d.scale = 1e5;
    let (cam, viewport) = Camera::new(g.space, [800, 600], &d, true);
    assert!(!blocks[0].visible(viewport, &cam));
    assert!(blocks[1].visible(viewport, &cam));
}

#[test]
fn text_mirror_follows_local_not_board_axes() {
    let line = |mirror| {
        let mut strokes = Vec::new();
        assert!(font::strokes(
            [100, 200],
            [80; 2],
            90.,
            mirror,
            Default::default(),
            0,
            "L",
            &AtomicBool::new(false),
            |a, b| strokes.push((a, b))
        )
        .unwrap());
        strokes[0]
    };
    // The foot of a letter that reads upwards. Its mirror reads downwards.
    let ((a, b), (c, d)) = (line(false), line(true));
    assert!(a[0] == b[0] && a[0] > 130. && a[1] < b[1]);
    for (p, q) in [(a, c), (b, d)] {
        assert!((p[0] - q[0]).abs() < 1e-9 && (p[1] + q[1] - 400.).abs() < 1e-9);
    }
}

const HOLE: [u8; 3] = [54, 64, 78];
const RIM: [u8; 3] = [186, 197, 211];

// A mounting hole without copper at (6, -5) mm, and a via at (-6, 5) mm
// whose ring was removed on F.Cu.
fn holes(board: &mut Board) {
    let contact = |kind: &str, bare| {
        Some(Arc::new(super::super::Contact {
            kind: kind.into(),
            bare,
            ..Default::default()
        }))
    };
    let mm = 1_000_000;
    for (kind, p, size, bore, contact) in [
        (
            Kind::Pad,
            [6 * mm, -5 * mm],
            2,
            2,
            contact("np_thru_hole", vec![0, 1]),
        ),
        (
            Kind::Via,
            [-6 * mm, 5 * mm],
            4,
            2,
            contact("through", vec![0]),
        ),
    ]
    .iter()
    {
        let mut o = item(*kind, 0, Shape::Stroke(*p, *p, size * mm));
        o.layers.push(1);
        o.drill = Some((*p, *p, bore * mm));
        o.contact.clone_from(contact);
        board.objects.push(o);
    }
}

#[test]
fn holes_keep_their_extent_and_are_grouped_by_missing_rings() {
    let mut board = fixture();
    let before = Geometry::build(&board, &AtomicBool::new(false)).unwrap();
    holes(&mut board);
    let g = Geometry::build(&board, &AtomicBool::new(false)).unwrap();
    assert_eq!(g.buckets.len(), before.buckets.len() + 2);
    let [.., npth, via] = &g.buckets[..] else {
        panic!()
    };
    assert_eq!((&npth.bare[..], &via.bare[..]), (&[0, 1][..], &[0][..]));
    for group in [npth, via] {
        let [l, t, r, b] = group.drills.blocks[0].bounds;
        assert_eq!((r - l, b - t), (2e6, 2e6));
    }
}

#[test]
#[ignore = "requires a native wgpu adapter (including software Vulkan)"]
fn retained_gpu_readback() {
    let adapter =
        pollster::block_on(wgpu::Instance::default().request_adapter(&Default::default())).unwrap();
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_limits: wgpu::Limits::default().using_resolution(adapter.limits()),
        ..Default::default()
    }))
    .unwrap();
    let mut board = fixture();
    holes(&mut board);
    let size = wgpu::Extent3d {
        width: 64,
        height: 64,
        depth_or_array_layers: 1,
    };
    for format in [
        wgpu::TextureFormat::Rgba8UnormSrgb,
        wgpu::TextureFormat::Rgba8Unorm,
    ] {
        let g = Geometry::build(&board, &AtomicBool::new(false)).unwrap();
        assert!(g.warnings().is_empty());
        let gpu = Gpu::new(&device, &queue, format, &board, &g).unwrap();
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let texture_view = target.create_view(&Default::default());
        let output = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 64 * 256,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let draw = |d: &Display| {
            let mut e = device.create_command_encoder(&Default::default());
            gpu.draw(&queue, &mut e, &texture_view, [64; 2], d);
            e.copy_texture_to_buffer(
                target.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &output,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(256),
                        rows_per_image: None,
                    },
                },
                size,
            );
            queue.submit([e.finish()]);
            output
                .slice(..)
                .map_async(wgpu::MapMode::Read, |r| r.unwrap());
            device.poll(wgpu::PollType::Wait).unwrap();
            let data = output.slice(..).get_mapped_range().to_vec();
            output.unmap();
            move |x: usize, y: usize| {
                let i = y * 256 + x * 4;
                [data[i], data[i + 1], data[i + 2]]
            }
        };
        let mut d = view();
        let pixels = draw(&d);
        let background = pixels(0, 0);
        assert_eq!(pixels(44, 32), color("F.Cu"));
        assert_eq!(pixels(20, 32), HOLE); // slot
        assert_ne!(pixels(20, 36), background); // pad
        assert_ne!(pixels(32, 8), background); // arc through mid
        assert_eq!(pixels(32, 24), background);
        assert_ne!(pixels(16, 16), background); // text
        if format.is_srgb() {
            assert_ne!(pixels(40, 48), background);
        }
        // Non-plated holes have a rim at any zoom, rings only their hole.
        let close = |a: [u8; 3], b: [u8; 3]| (0..3).all(|i| a[i].abs_diff(b[i]) < 12);
        for color in [
            review::ADDED,
            review::REMOVED,
            review::CHANGED,
            review::PREVIOUS,
        ] {
            let mut marks = vec![0; board.objects.len()];
            marks[0] = color;
            d.marks = Some(Arc::new(marks));
            let image = draw(&d);
            assert!(close(image(44, 32), review::rgb(color)));
            assert!(image(20, 36)[2] < pixels(20, 36)[2]);
        }
        d.marks = None;
        assert_eq!(draw(&d)(44, 32), color("F.Cu"));
        assert!(pixels(56, 12) == HOLE && close(pixels(59, 12), RIM));
        assert!(pixels(8, 52) == HOLE && pixels(8, 58) != background);
        let only = |l: usize, d: &mut Display| {
            d.visible = (0..3).map(|i| i == l).collect();
            d.active = l;
        };
        only(0, &mut d);
        let front = draw(&d);
        assert_eq!((front(8, 52), front(8, 58)), (HOLE, background));
        assert!(front(56, 12) == HOLE && close(front(59, 12), RIM));
        d.selected = Some(board.objects.len() - 1);
        let lit = draw(&d); // no ring to light up
        assert!(close(lit(11, 52), [95, 255, 247]));
        d.selected = Some(board.objects.len() - 2);
        d.flip = true;
        let front = draw(&d);
        assert!(front(7, 12) == HOLE && close(front(4, 12), [95, 255, 247]));
        d.opacity = 0.;
        assert_eq!(draw(&d)(7, 12), background);
        only(1, &mut d);
        d.opacity = 1.;
        assert_eq!(draw(&d)(55, 58), color("B.Cu"));
        d = view();
        d.dim = true;
        assert!(draw(&d)(20, 36)[2] < pixels(20, 36)[2]);
        d.center = [3., 0.];
        d.scale *= 2.;
        assert_eq!(draw(&d)(32, 32), color("F.Cu"));
        d = view();
        d.highlight = Some(1);
        let highlight = draw(&d);
        assert_eq!(highlight(44, 32), [255, 213, 62]);
        assert!(highlight(20, 36)[2] < pixels(20, 36)[2]);
        d.selected = Some(0);
        d.flip = true;
        assert_eq!(draw(&d)(20, 32), [95, 255, 247]);
        d.kinds[Kind::Track as usize] = false;
        assert_eq!(draw(&d)(20, 32), background);
        d = view();
        d.visible[0] = false;
        d.active = 2;
        let layers = draw(&d);
        assert_eq!(layers(44, 32), background);
        assert_eq!(layers(20, 36), color("Edge.Cuts"));
        d.opacity = 0.;
        assert_eq!(draw(&d)(20, 36), background);
        d.grid = 2.;
        assert_ne!(draw(&d)(32, 32), background);
        board.objects.retain(|o| o.kind != Kind::Zone); // second iteration: no MSAA attachment
    }
}
