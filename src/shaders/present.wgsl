// Scales the converted RGB frame into its on-screen rectangle and applies
// the look: scaling filter, sharpen, CRT, colour sliders, mirror.

struct Params {
    src_size: vec2f,
    dst_size: vec2f,
    bcs: vec3f,
    mirror: f32,
    // uv = uv * crop.xy + crop.zw, for cover-cropped sources (PiP).
    crop: vec4f,
    mode: u32,
    filter_mode: u32,
    // 1 clips the picture to the circle inscribed in its rectangle.
    round: u32,
    pad1: u32,
}

@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var samp: sampler;
@group(0) @binding(2) var<uniform> p: Params;

struct VsOut {
    @builtin(position) pos: vec4f,
    @location(0) uv: vec2f,
}

@vertex
fn vs(@builtin(vertex_index) i: u32) -> VsOut {
    let x = f32((i << 1u) & 2u);
    let y = f32(i & 2u);
    var out: VsOut;
    out.pos = vec4f(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    out.uv = vec2f(x, y);
    return out;
}

const MODE_SHARPEN: u32 = 1u;
const MODE_CRT: u32 = 2u;
const FILTER_PIXEL: u32 = 1u;

fn to_source(uv_in: vec2f) -> vec2f {
    var uv = uv_in;
    if p.mirror > 0.5 {
        uv.x = 1.0 - uv.x;
    }
    return uv * p.crop.xy + p.crop.zw;
}

// One filtered read of the source at a rect-space uv.
fn tap(uv_rect: vec2f) -> vec3f {
    let uv = to_source(uv_rect);
    // Source texels per output pixel. Above 1 the picture is being shrunk.
    let ratio = p.src_size * p.crop.xy / p.dst_size;
    if p.filter_mode == FILTER_PIXEL && ratio.x < 1.0 {
        // Sharp-bilinear: hard texel edges, with one output pixel of
        // blending at each boundary so non-integer scales stay even.
        let scale = max(floor(1.0 / ratio), vec2f(1.0));
        let tx = uv * p.src_size;
        let i = floor(tx);
        let c = tx - i - 0.5;
        let region = 0.5 - 0.5 / scale;
        let f = (c - clamp(c, -region, region)) * scale + 0.5;
        return textureSampleLevel(src, samp, (i + f) / p.src_size, 0.0).rgb;
    }
    if ratio.x > 1.25 || ratio.y > 1.25 {
        // Shrinking: average four bilinear taps so every source texel under
        // the output pixel contributes instead of aliasing.
        let d = 0.25 * ratio / p.src_size;
        return 0.25 * (
            textureSampleLevel(src, samp, uv + vec2f(-d.x, -d.y), 0.0).rgb +
            textureSampleLevel(src, samp, uv + vec2f(d.x, -d.y), 0.0).rgb +
            textureSampleLevel(src, samp, uv + vec2f(-d.x, d.y), 0.0).rgb +
            textureSampleLevel(src, samp, uv + vec2f(d.x, d.y), 0.0).rgb);
    }
    return textureSampleLevel(src, samp, uv, 0.0).rgb;
}

fn grade(c: vec3f) -> vec3f {
    // Same order as a CSS filter chain: brightness, contrast, saturate.
    var color = c * p.bcs.x;
    color = (color - 0.5) * p.bcs.y + 0.5;
    let lum = dot(color, vec3f(0.299, 0.587, 0.114));
    color = mix(vec3f(lum), color, p.bcs.z);
    return clamp(color, vec3f(0.0), vec3f(1.0));
}

const PI: f32 = 3.14159265;
const CURVATURE: f32 = 0.04;
const SCANLINE_DARK: f32 = 0.72;
const MASK_BRIGHT: f32 = 1.10;
const MASK_DARK: f32 = 0.82;
const VIGNETTE: f32 = 0.45;
const CRT_GAMMA: f32 = 0.95;

fn crt(uv_in: vec2f) -> vec3f {
    // Barrel curvature: corners pull in, bezel is black.
    var uv = uv_in * 2.0 - 1.0;
    let bend = abs(uv.yx) * CURVATURE;
    uv = uv + uv * bend * bend;
    uv = uv * 0.5 + 0.5;
    if uv.x < 0.0 || uv.x > 1.0 || uv.y < 0.0 || uv.y > 1.0 {
        return vec3f(0.0);
    }
    var color = tap(uv);

    // Phosphor triads and scanlines follow the source grid, but never get
    // finer than three output pixels, so a small window shows a coarser
    // pattern rather than moire.
    let triads = min(p.src_size.x / 3.0, p.dst_size.x / 3.0);
    let phase = fract(uv.x * triads) * 3.0;
    var mask = vec3f(MASK_DARK);
    if phase < 1.0 {
        mask.r = MASK_BRIGHT;
    } else if phase < 2.0 {
        mask.g = MASK_BRIGHT;
    } else {
        mask.b = MASK_BRIGHT;
    }
    color *= mask;

    let lines = min(p.src_size.y / 2.0, p.dst_size.y / 3.0);
    let beam = 0.5 + 0.5 * cos(2.0 * PI * uv.y * lines);
    color *= mix(SCANLINE_DARK, 1.0, beam);

    let v = uv_in - 0.5;
    color *= 1.0 - dot(v, v) * VIGNETTE;
    return pow(max(color, vec3f(0.0)), vec3f(CRT_GAMMA));
}

fn sharpen(uv: vec2f) -> vec3f {
    // Five-tap unsharp mask at source texel spacing.
    let d = 1.0 / (p.src_size * p.crop.xy);
    let c = tap(uv);
    let n = tap(uv + vec2f(0.0, -d.y));
    let s = tap(uv + vec2f(0.0, d.y));
    let w = tap(uv + vec2f(-d.x, 0.0));
    let e = tap(uv + vec2f(d.x, 0.0));
    // Clamp to the local range so edges gain contrast without ringing.
    let lo = min(c, min(min(n, s), min(w, e)));
    let hi = max(c, max(max(n, s), max(w, e)));
    return clamp(c * 1.5 - 0.125 * (n + s + w + e), lo, hi);
}

@fragment
fn fs(in: VsOut) -> @location(0) vec4f {
    var color: vec3f;
    if p.mode == MODE_CRT {
        color = crt(in.uv);
    } else if p.mode == MODE_SHARPEN {
        color = sharpen(in.uv);
    } else {
        color = tap(in.uv);
    }
    var alpha = 1.0;
    if p.round == 1u {
        let from_centre = length((in.uv - 0.5) * p.dst_size);
        alpha = clamp(min(p.dst_size.x, p.dst_size.y) * 0.5 - from_centre + 0.5, 0.0, 1.0);
    }
    // Premultiplied, so the circle's edge blends over what is beneath.
    return vec4f(grade(color) * alpha, alpha);
}
