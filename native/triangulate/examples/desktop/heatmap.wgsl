// Appended to mesh.wgsl so projection and section clipping match the model.
struct Dot {
    @builtin(position) clip: vec4<f32>,
    @location(0) offset: vec2<f32>,
    @location(1) @interpolate(flat) eye: vec3<f32>,
    @location(2) @interpolate(flat) ink: vec3<f32>,
}

@vertex fn dot_vertex(@location(0) world: vec3<f32>, @location(1) ink: vec4<f32>,
                      @builtin(vertex_index) i: u32) -> Dot {
    let center = project(world);
    let corner = vec2(f32(i & 1u), f32(i >> 1u));
    let offset = corner * 8.0 - 4.0;
    let xy = center.clip.xy + offset * 2.0 * center.clip.w / camera.viewport.xy;
    // A small pull toward the eye handles surface rounding. Orthographic depth
    // changes faster than perspective depth at the model center.
    let bias = select(0.000002, 0.000006, camera.viewport.z > 0.5);
    let z = center.clip.z - bias * center.clip.w;
    return Dot(vec4(xy, z, center.clip.w), offset, center.eye, linear(ink.rgb));
}

@fragment fn dot_surface(input: Dot) -> @location(0) vec4<f32> {
    clip_surface(input.eye);
    let radius = length(input.offset);
    // Keep the data color unlit, with a narrow contrasting rim on bright faces.
    let rgb = mix(input.ink, vec3(0.012), smoothstep(2.4, 3.2, radius));
    return vec4(rgb, 1.0 - smoothstep(3.1, 4.0, radius));
}
