@group(2) @binding(0) var<uniform> pick_pointer: vec4<f32>;
@group(2) @binding(1) var<uniform> pick_part: u32;

struct PickVertex {
    @builtin(position) clip: vec4<f32>,
    @location(0) eye: vec3<f32>,
    @location(1) color: vec4<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) @interpolate(flat) line_length: f32,
    @location(4) @interpolate(flat) instance: u32,
}

struct PickResult {
    @location(0) position_part: vec4<u32>,
    @location(1) normal_instance: vec4<u32>,
}

fn remap(input: VertexOut, instance: u32) -> PickVertex {
    let xy = (input.clip.xy - pick_pointer.xy * input.clip.w) * pick_pointer.zw;
    return PickVertex(vec4(xy, input.clip.zw), input.eye, input.color, input.uv,
                      input.line_length, instance);
}

@vertex fn pick_vertex(
    @location(0) p: vec3<f32>, @location(1) x: vec4<f32>,
    @location(2) y: vec4<f32>, @location(3) z: vec4<f32>,
    @builtin(vertex_index) i: u32, @builtin(instance_index) instance: u32,
) -> PickVertex {
    return remap(mesh_vertex(p, x, y, z, i), instance);
}

@vertex fn pick_obj(@location(0) c: vec2<u32>) -> PickVertex {
    return remap(mesh_obj_vertex(c), 0u);
}

@vertex fn pick_line(
    @location(0) a: vec3<f32>, @location(4) b: vec3<f32>,
    @location(5) ink: vec4<f32>, @builtin(vertex_index) i: u32,
) -> PickVertex {
    return remap(mesh_line_vertex(a, b, ink, i), 0u);
}

fn pick_result(input: PickVertex, normal: vec3<f32>) -> PickResult {
    return PickResult(vec4(bitcast<vec3<u32>>(world_point(input.eye)), pick_part),
                      vec4(bitcast<vec3<u32>>(normal), input.instance));
}

@fragment fn pick_surface(input: PickVertex) -> PickResult {
    // Differentiate before adding the world origin to retain precision. Screen Y
    // points down, so dy cross dx faces the viewer for either triangle winding.
    let face = cross(dpdy(input.eye), dpdx(input.eye));
    let vertex = VertexOut(input.clip, input.eye, input.color, input.uv, input.line_length);
    if shaded(vertex).a < 0.001 { discard; }
    let q = vec4(-camera.rotation.xyz, camera.rotation.w);
    let world = face + 2.0 * cross(q.xyz, cross(q.xyz, face) + q.w * face);
    if dot(world, world) > 0.0 { return pick_result(input, normalize(world)); }
    return pick_result(input, vec3(0.0));
}

@fragment fn pick_point(input: PickVertex) -> PickResult {
    clip_surface(input.eye);
    return pick_result(input, vec3(0.0));
}

@fragment fn pick_stroke(input: PickVertex) -> PickResult {
    clip_surface(input.eye);
    let cap = max(max(-input.uv.x, input.uv.x - input.line_length), 0.0);
    if length(vec2(cap, input.uv.y)) > 1.0 { discard; }
    return pick_result(input, vec3(0.0));
}
