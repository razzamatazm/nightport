// YCbCr -> RGB at source resolution, one output pixel per source pixel.
// Luma is read exactly; chroma is interpolated at its true sample position
// (co-sited left horizontally, centred vertically for 4:2:0).

struct Params {
    r: vec4f,
    g: vec4f,
    b: vec4f,
    pixel_layout: u32,
    pad0: u32,
    pad1: u32,
    pad2: u32,
}

@group(0) @binding(0) var t0: texture_2d<f32>;
@group(0) @binding(1) var t1: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;
@group(0) @binding(3) var<uniform> p: Params;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    let x = f32((i << 1u) & 2u);
    let y = f32(i & 2u);
    return vec4f(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
}

@fragment
fn fs(@builtin(position) pos: vec4f) -> @location(0) vec4f {
    let px = vec2i(pos.xy);
    let fx = f32(px.x);
    let fy = f32(px.y);
    var yuv: vec3f;
    if p.pixel_layout == 0u {
        let y = textureLoad(t0, px, 0).r;
        let cs = vec2f(textureDimensions(t1));
        let cuv = vec2f(fx * 0.5 + 0.5, fy * 0.5 + 0.25) / cs;
        yuv = vec3f(y, textureSampleLevel(t1, samp, cuv, 0.0).rg);
    } else if p.pixel_layout == 3u {
        return vec4f(textureLoad(t0, px, 0).rgb, 1.0);
    } else {
        let t = textureLoad(t0, vec2i(px.x / 2, px.y), 0);
        let ts = vec2f(textureDimensions(t0));
        let cuv = vec2f(fx * 0.5 + 0.5, fy + 0.5) / ts;
        let c = textureSampleLevel(t0, samp, cuv, 0.0);
        let odd = (px.x & 1) == 1;
        if p.pixel_layout == 1u {
            // Cb Y0 Cr Y1
            yuv = vec3f(select(t.g, t.a, odd), c.r, c.b);
        } else {
            // Y0 Cb Y1 Cr
            yuv = vec3f(select(t.r, t.b, odd), c.g, c.a);
        }
    }
    let rgb = vec3f(
        dot(p.r.xyz, yuv) + p.r.w,
        dot(p.g.xyz, yuv) + p.g.w,
        dot(p.b.xyz, yuv) + p.b.w,
    );
    return vec4f(clamp(rgb, vec3f(0.0), vec3f(1.0)), 1.0);
}
