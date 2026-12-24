struct Options {
    mode: u32,
    width: u32,
    fraction_b: f32,
    light_background: u32,
}
@group(0) @binding(0) var image_a: texture_2d<f32>;
@group(0) @binding(1) var image_b: texture_2d<f32>;
@group(0) @binding(2) var<uniform> options: Options;

@vertex fn vertex(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let x = f32((index << 1u) & 2u);
    let y = f32(index & 2u);
    return vec4(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
}

// Compare the finished RGB images, not depth or geometry. Hue indicates
// which image has stronger contrast; magnitude includes color-only changes.
fn difference(a: vec3<f32>, b: vec3<f32>) -> vec3<f32> {
    let light = options.light_background != 0u;
    let luma = vec3(0.2126, 0.7152, 0.0722);
    let gray = dot((a + b) * 0.5, luma);
    let context = select(0.015 + 0.25 * gray, 0.48 + 0.42 * gray, light);
    let delta = abs(a - b);
    let peak = max(delta.r, max(delta.g, delta.b));
    let strength = min(1.0, 1.8 * sqrt(peak));
    // Match cad_style.wgsl: black is darker than the dark canvas, so
    // brightness alone would incorrectly attribute black additions to B.
    let background = select(vec3(0.003, 0.006, 0.012), vec3(1.0), light);
    let contrast = abs(dot(a - background, luma)) - abs(dot(b - background, luma));
    let orange = vec3(1.0, 0.18, 0.015);
    let blue = vec3(0.015, 0.34, 1.0);
    let hue = select(blue, orange, contrast > 0.0);
    let tied = abs(contrast) <= 0.01 * peak;
    return mix(vec3(context), select(hue, vec3(0.56, 0.08, 0.86), tied), strength);
}

@fragment fn composite(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let at = vec2<i32>(position.xy);
    if options.mode == 0u {
        // Exact texel mapping for both panes. The divider fills the spare
        // column on odd widths, or covers the first column of B on even ones.
        let pane = i32(textureDimensions(image_a).x);
        if at.x < pane { return textureLoad(image_a, at, 0); }
        if at.x == pane && options.width > 2u { return vec4(0.18, 0.22, 0.27, 1.0); }
        let right = i32(options.width) - pane;
        return textureLoad(image_b, at - vec2(right, 0), 0);
    }
    let a = textureLoad(image_a, at, 0).rgb;
    let b = textureLoad(image_b, at, 0).rgb;
    if options.mode == 1u { return vec4(mix(a, b, options.fraction_b), 1.0); }
    return vec4(difference(a, b), 1.0);
}
