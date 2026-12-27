// Coordinates are in board axes until the final clip transform. The signed
// horizontal clip scale reflects every primitive (including glyphs) together.
struct Camera {
    center: vec2i,
    pan: vec2f,
    clip: vec2f,
    zoom: f32,
    opacity: f32,
    half_screen: vec2f,
    grid_shift: vec2f,
    background: vec4f,
    hole: vec4f,
    rim: vec4f,
    dots: vec4f,
    net_color: vec4f,
    focus_color: vec4f,
    phase: u32,
    kinds: u32,
    net: u32,
    selected: u32,
}
@group(0) @binding(0) var<uniform> cam: Camera;
@group(0) @binding(1) var<storage, read> objects: array<vec2u>;
@group(0) @binding(2) var<storage, read> layers: array<vec4f>;
@group(0) @binding(3) var<storage, read> marks: array<u32>;
const REVIEW = 0xffffffffu;

fn backdrop(p: vec2f) -> vec3f {
    if cam.dots.w <= 0.0 { return cam.background.rgb; }
    let delta = p - cam.half_screen + cam.grid_shift;
    let cell = round(delta / cam.dots.w);
    let major = all(abs(cell * 0.2 - round(cell * 0.2)) < vec2f(0.01));
    let distance = length(delta - cell * cam.dots.w);
    let coverage = clamp(select(1.25, 1.8, major) - distance, 0.0, 1.0);
    return mix(cam.background.rgb, cam.dots.rgb, coverage * select(0.55, 1.0, major));
}
@vertex fn grid_vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4f(p * 2.0 - 1.0, 0.0, 1.0);
}
@fragment fn grid_fs(@builtin(position) p: vec4f) -> @location(0) vec4f {
    return vec4f(backdrop(p.xy), 1.0);
}

// The same immutable stream can be painted in ordinary, net, selection or
// drill order. Only vertices in the current phase generate fragments. No
// object buffer, index list or per-object color is ever rewritten on a click.
fn paint(id: u32) -> vec4f {
    let object = objects[id];
    let layer = layers[object.y >> 3u];
    let kind = object.y & 7u;
    if layer.a == 0.0 || (cam.kinds & (1u << kind)) == 0u || cam.opacity <= 0.0 {
        return vec4f(0.0);
    }
    let picked = id == cam.selected;
    var mark = 0u;
    if cam.net == REVIEW { mark = marks[id]; }
    let old = (mark & 0x01000000u) != 0u;
    let on_net = mark != 0u || (cam.net != 0u && object.x == cam.net);
    if cam.phase == 3u {
        // A removed drill must never punch a hole through new copper.
        if old { return vec4f(0.0); }
        if mark != 0u && !picked { return vec4f(unpack4x8unorm(mark).rgb, cam.opacity); }
        return bore(layer.a, picked, on_net);
    }
    let phase = select(select(select(0u, 1u, on_net), 4u, old), 2u, picked);
    if phase != cam.phase { return vec4f(0.0); }
    let fill = kind == 0u;
    if picked { return vec4f(cam.focus_color.rgb, cam.opacity * select(1.0, 0.78, fill)); }
    if mark != 0u { return vec4f(unpack4x8unorm(mark).rgb, cam.opacity * select(1.0, 0.62, fill)); }
    if on_net { return vec4f(cam.net_color.rgb, cam.opacity * select(1.0, 0.65, fill)); }
    let dim = select(1.0, 0.17, cam.net != 0u);
    return vec4f(layer.rgb, layer.a * cam.opacity * dim * select(1.0, 0.55, fill));
}
// Color of a hole's rim, if it gets one, and how far the hole stands out
// from the canvas. The punch itself is always opaque.
fn bore(alpha: f32, picked: bool, on_net: bool) -> vec4f {
    let rim = select(select(cam.rim, cam.net_color, on_net), cam.focus_color, picked);
    let dim = select(1.0, 0.4, cam.net != 0u && !on_net && !picked);
    let shown = select(min(abs(alpha) + 0.22, 1.0), 1.0, picked || on_net);
    return vec4f(rim.rgb, shown * dim * cam.opacity);
}
fn screen(p: vec2i) -> vec2f {
    return vec2f(p - cam.center) * cam.zoom + cam.pan;
}
fn project(p: vec2f, alpha: f32) -> vec4f {
    return select(vec4f(2.0, 2.0, 0.0, 1.0), vec4f(p * cam.clip, 0.0, 1.0), alpha > 0.0);
}
fn corner(i: u32) -> vec2f {
    return vec2f(f32(i & 1u), f32(i >> 1u)) * 2.0 - 1.0;
}
fn orient(p: vec2f, axis: vec2f) -> vec2f {
    return p.x * axis + p.y * vec2f(-axis.y, axis.x);
}
struct Ink {
    @builtin(position) pos: vec4f,
    @location(0) @interpolate(flat) color: vec4f,
    @location(1) local: vec2f,
    @location(2) @interpolate(flat) dims: vec4f,
}
fn box_vertex(i: u32, mid: vec2f, half_size: vec2f, axis: vec2f, radius: f32, id: u32) -> Ink {
    let color = paint(id);
    let p = corner(i) * (half_size + 1.0);
    return Ink(project(mid + orient(p, axis), color.a), color, p, vec4f(half_size, radius, 0.0));
}
@vertex fn rect_vs(
    @builtin(vertex_index) i: u32,
    @location(0) center: vec2i, @location(1) half_size: vec2f,
    @location(2) axis: vec2f, @location(3) radius: f32, @location(4) id: u32,
) -> Ink {
    return box_vertex(i, screen(center), half_size * cam.zoom, axis, radius * cam.zoom, id);
}
@vertex fn line_vs(
    @builtin(vertex_index) i: u32,
    @location(0) a: vec2i, @location(1) b: vec2i,
    @location(2) radius: f32, @location(3) id: u32,
) -> Ink {
    let d = vec2f(b - a);
    let len = length(d);
    let axis = select(vec2f(1.0, 0.0), d / max(1.0, len), len > 0.0);
    let r = abs(radius);
    let half_size = vec2f(0.5 * len + r, r) * cam.zoom;
    var ink = box_vertex(i, (screen(a) + screen(b)) * 0.5, half_size, axis, r * cam.zoom, id);
    if cam.phase == 3u {
        // Non-plated holes always have a rim. Others have it only in place of
        // a ring that could show the highlight.
        let object = objects[id];
        let lit = id == cam.selected || (cam.net != 0u && object.x == cam.net) || (cam.net == REVIEW && marks[id] != 0u);
        let bare = layers[object.y >> 3u].a < 0.0;
        ink.dims.w = select(0.0, select(1.25, 2.0, lit), radius < 0.0 || (bare && lit));
    }
    return ink;
}
@fragment fn box_fs(v: Ink) -> @location(0) vec4f {
    let d = abs(v.local) - v.dims.xy + v.dims.z;
    let sd = length(max(d, vec2f(0.0))) + min(max(d.x, d.y), 0.0) - v.dims.z;
    let coverage = clamp(0.5 - sd, 0.0, min(1.0, 2.0 * min(v.dims.x, v.dims.y)));
    if cam.phase == 3u {
        let rim = select(0.0, clamp(0.5 + sd + v.dims.w, 0.0, 1.0), v.dims.w > 0.0);
        let ink = mix(cam.hole.rgb, v.color.rgb, rim);
        return vec4f(mix(backdrop(v.pos.xy), ink, v.color.a), coverage);
    }
    return vec4f(v.color.rgb, v.color.a * coverage);
}

// Each analytic arc sector has a tight oriented quad. Work relative to its
// chord, not a distant circle center, including for very shallow arcs.
@vertex fn arc_vs(
    @builtin(vertex_index) i: u32,
    @location(0) a: vec2i, @location(1) b: vec2i,
    @location(2) rise: f32, @location(3) radius: f32, @location(4) id: u32,
    @location(5) caps: u32,
) -> Ink {
    let color = paint(id);
    let d = vec2f(b - a);
    let len = length(d);
    let axis = select(vec2f(1.0, 0.0), d / max(1.0, len), len > 0.0);
    let h = len * cam.zoom * 0.5;
    let s = abs(rise) * cam.zoom;
    let r = radius * cam.zoom;
    let p = corner(i) * (vec2f(h, 0.5 * s) + r + 1.0) + vec2f(0.0, 0.5 * s);
    let offset = orient(vec2f(p.x, -sign(rise) * p.y), axis);
    let center = (screen(a) + screen(b)) * 0.5;
    return Ink(project(center + offset, color.a), color, p, vec4f(h, s, r, f32(caps)));
}
@fragment fn arc_fs(v: Ink) -> @location(0) vec4f {
    let x = abs(v.local.x);
    let y = v.local.y;
    let h = v.dims.x;
    let s = max(v.dims.y, 1e-9);
    let r = (h * h + s * s) / (2.0 * s);
    let c = r - s;
    // Rationalized distance to the circle avoids subtracting two large radii.
    let radial = abs(x * x + y * (y + 2.0 * c) - h * h) / (length(vec2f(x, y + c)) + r);
    let cap = length(vec2f(x - h, y));
    // Internal sector joins are radial cuts. Repainting a rounded cap there
    // would cause bright spots on transparent or dimmed arcs.
    let angular = x * c - h * (y + c);
    let has_cap = (u32(v.dims.w) & select(1u, 2u, v.local.x > 0.0)) != 0u;
    if !has_cap && angular > r * 0.001 { return vec4f(0.0); }
    let dist = select(cap, radial, angular <= 0.0);
    let aa = clamp(0.5 + v.dims.z - dist, 0.0, min(1.0, 2.0 * v.dims.z));
    return vec4f(v.color.rgb, v.color.a * aa);
}

struct Fill {
    @builtin(position) pos: vec4f,
    @location(0) @interpolate(flat) color: vec4f,
}
@vertex fn fill_vs(
    @builtin(vertex_index) i: u32,
    @location(0) top: vec3i, @location(1) bottom: vec3i, @location(2) id: u32,
) -> Fill {
    let row = select(top, bottom, i >= 2u);
    let p = vec2i(select(row.x, row.y, (i & 1u) != 0u), row.z);
    let color = paint(id);
    return Fill(project(screen(p), color.a), color);
}
@fragment fn fill_fs(v: Fill) -> @location(0) vec4f {
    return v.color;
}
