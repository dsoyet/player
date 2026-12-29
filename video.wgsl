// Two GPU-resident planes. P010 stores the ten bits in the high bits of R16/G16.
struct Conversion {
    levels: vec4f,
    coefficients: vec4f,
}
@group(0) @binding(0) var luma: texture_2d<f32>;
@group(0) @binding(1) var chroma: texture_2d<f32>;
@group(0) @binding(2) var linear: sampler;
@group(0) @binding(3) var<uniform> color: Conversion;

struct Vertex {
    @builtin(position) position: vec4f,
    @location(0) uv: vec2f,
}

@vertex fn vs(@builtin(vertex_index) id: u32) -> Vertex {
    let st = vec2f(f32((id << 1u) & 2u), f32(id & 2u));
    return Vertex(vec4f(st * vec2f(2, -2) + vec2f(-1, 1), 0, 1), st);
}

@fragment fn fs(v: Vertex) -> @location(0) vec4f {
    let y = (textureSample(luma, linear, v.uv).r - color.levels.x) * color.levels.y;
    let cbcr = (textureSample(chroma, linear, v.uv).rg - color.levels.z) * color.levels.w;
    let k = color.coefficients.xy;
    let rb = 2.0 * (vec2f(1) - k) * cbcr.yx;
    let g = -dot(rb, k) / (1.0 - k.x - k.y);
    return vec4f(vec3f(y) + vec3f(rb.x, g, rb.y), 1);
}
