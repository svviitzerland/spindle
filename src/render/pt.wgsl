// The path tracer.
//
// One fragment is one pixel, and it follows `spp` light paths before it
// returns. The picture comes out in parts, so that each can be cleaned the
// way that suits it and the album art can be swapped and turned afterwards
// without tracing again:
//
//   base   what must stay sharp: light straight from a source, and gloss
//   glow   light that has bounced round the room before landing on a matte
//          surface, with that surface's own colour left out. It is the
//          noisy part and also the smooth part, so it can be blurred hard
//   art    the light falling on album art, and `uv` where that art is
//
// A second, much cheaper entry point, `fs_first`, stops at the first
// surface and writes down what it found there: `tone`, the colour that was
// left out of `glow`, and `guide`, how the surface faces and how far off
// it is, so that the blur knows where one surface ends and the next begins.
//
// All of that is the room without its tonearm. The arm moves, so it is
// traced apart, in the few places `arm.rs` calls keys: `fs_own` for what it
// looks like, and `fs_shade` for what it does to everything round it.

struct Light {
    pos: vec4f,    // xyz, kind: 0 sun, 1 rectangle, 2 sphere
    u: vec4f,      // rectangle half-axis, w: radius or angular radius
    v: vec4f,      // rectangle half-axis
    color: vec4f,
}

struct Globals {
    cam_pos: vec4f,    // w: lens radius
    cam_right: vec4f,  // w: tan(half horizontal fov)
    cam_up: vec4f,     // w: tan(half vertical fov)
    cam_fwd: vec4f,    // w: focus distance
    res: vec4f,        // full width, height, then the offset of this target
    counts: vec4u,     // seed, samples this pass, lights, arm root
    opts: vec4f,       // bounces, clamp, blades, samples already taken
    arm_inv: mat4x4f,
    arm_fwd: mat4x4f,
    lights: array<Light, 6>,
}

struct Tri { p0: vec3f, mat: u32, e1: vec3f, a: f32, e2: vec3f, b: f32 }
struct Attr { n0: vec3f, u0: f32, n1: vec3f, v0: f32, n2: vec3f, u1: f32, v1: f32, u2: f32, v2: f32, p: f32 }
struct Mat {
    base: vec3f, kind: u32,
    tint: vec3f, rough: f32,
    p: vec4f,
    q: vec4f,
    metal: f32, trans: f32, spec: f32, emit: f32,
}

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(2) var<storage, read> tris: array<Tri>;
@group(0) @binding(3) var<storage, read> attrs: array<Attr>;
@group(0) @binding(4) var<storage, read> mats: array<Mat>;
@group(0) @binding(5) var atlas: texture_2d<f32>;
@group(0) @binding(6) var atlas_smp: sampler;

const PI = 3.14159265;
const TAU = 6.2831853;
const EPS = 2e-5;

// MARK: Random numbers
//
// Samples are not thrown at random. Each pixel walks a Sobol sequence,
// scrambled and shuffled its own way (Burley, "Practical Hash-based Owen
// Scrambling", 2020), so that however many samples a pixel has had, they
// are spread evenly over the lens, over each light and over each bounce
// instead of clumping. The picture settles sooner for the same work, and
// what noise is left differs from pixel to pixel instead of lining up.

var<private> rng: u32;       // this pixel's own scramble
var<private> sample_n: u32;  // which sample of the pixel this is
var<private> dim: u32;       // which decision along the path is being made

fn pcg(v: u32) -> u32 {
    let s = v * 747796405u + 2891336453u;
    let w = ((s >> ((s >> 28u) + 4u)) ^ s) * 277803737u;
    return (w >> 22u) ^ w;
}

// Owen scrambling of a number whose bits have been reversed.
fn scramble(v: u32, seed: u32) -> u32 {
    var x = v;
    x ^= x * 0x3d20adeau;
    x += seed;
    x *= (seed >> 16u) | 1u;
    x ^= x * 0x05526c56u;
    x ^= x * 0x53a22864u;
    return x;
}

fn unit(v: u32) -> f32 { return f32(v >> 8u) * (1.0 / 16777216.0); }

// Two numbers in [0, 1) for the next decision. Each decision gets the same
// well-spread points in an order of its own, so no two are in step.
fn rnd2() -> vec2f {
    let key = pcg(rng ^ (dim * 0x9e3779b9u));
    dim += 1u;
    // The sequence was built with reversed bits, so stays that way.
    let i = scramble(reverseBits(sample_n), key);
    // First dimension: the index itself. Second: Sobol's, one bit at a time.
    var y = 0u;
    var v = 0x80000000u;
    var n = reverseBits(i);
    while n != 0u {
        if (n & 1u) != 0u { y ^= v; }
        n >>= 1u;
        v ^= v >> 1u;
    }
    let x = reverseBits(scramble(reverseBits(i), pcg(key)));
    y = reverseBits(scramble(reverseBits(y), pcg(key + 1u)));
    return vec2f(unit(x), unit(y));
}
fn rnd() -> f32 {
    let key = pcg(rng ^ (dim * 0x9e3779b9u));
    dim += 1u;
    let i = scramble(reverseBits(sample_n), key);
    return unit(reverseBits(scramble(reverseBits(i), pcg(key))));
}

// MARK: Noise

fn hash2(p: vec2f) -> f32 {
    var q = fract(p * vec2f(0.1031, 0.1030));
    q += dot(q, q.yx + 33.33);
    return fract((q.x + q.y) * q.x);
}
fn hash3(p: vec3f) -> f32 {
    var q = fract(p * vec3f(0.1031, 0.1030, 0.0973));
    q += dot(q, q.yzx + 33.33);
    return fract((q.x + q.y) * q.z);
}
fn noise2(p: vec2f) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    return mix(mix(hash2(i), hash2(i + vec2f(1, 0)), u.x),
               mix(hash2(i + vec2f(0, 1)), hash2(i + vec2f(1, 1)), u.x), u.y);
}
fn noise3(p: vec3f) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    return mix(mix(mix(hash3(i), hash3(i + vec3f(1, 0, 0)), u.x),
                   mix(hash3(i + vec3f(0, 1, 0)), hash3(i + vec3f(1, 1, 0)), u.x), u.y),
               mix(mix(hash3(i + vec3f(0, 0, 1)), hash3(i + vec3f(1, 0, 1)), u.x),
                   mix(hash3(i + vec3f(0, 1, 1)), hash3(i + vec3f(1, 1, 1)), u.x), u.y), u.z);
}
fn fbm2(p: vec2f) -> f32 {
    var a = 0.5; var s = 0.0; var q = p;
    for (var i = 0; i < 4; i++) { s += a * noise2(q); q = q * 2.03 + 17.1; a *= 0.5; }
    return s;
}
fn fbm3(p: vec3f) -> f32 {
    var a = 0.5; var s = 0.0; var q = p;
    for (var i = 0; i < 4; i++) { s += a * noise3(q); q = q * 2.03 + 11.7; a *= 0.5; }
    return s;
}

// MARK: Hits
//
// Finding what a ray runs into is done one of two ways, by `trace` and
// `blocked` in `query.wgsl`, where the GPU has hardware for it, or in
// `walk.wgsl`, where it does not. One of the two is joined to this file
// before it is compiled.

struct Hit { t: f32, tri: u32, u: f32, v: f32, arm: bool }

// What thin cloth and paper in the way of the last shadow ray left of it.
var<private> shadow_tint: vec3f;

// Whether the tonearm is in the room for the path being followed, and
// whether it had any part in it: was hit, or stood in the way of a light.
var<private> arm_there: bool;
var<private> arm_met: bool;
// Whether the arm itself is what is wanted, and not the room round it.
var<private> arm_wanted: bool;

// MARK: Surfaces

struct Surf {
    albedo: vec3f,
    f0: vec3f,
    n: vec3f,
    t: vec3f,       // direction of the fine scratches, if any
    ax: f32,        // roughness along t
    ay: f32,        // roughness across it
    trans: f32,
    trans_tint: vec3f,
    emit: vec3f,
    art: i32,
    art_uv: vec2f,
}

fn bump3(n: vec3f, p: vec3f, freq: f32, amount: f32) -> vec3f {
    let e = 0.35 / freq;
    let h0 = fbm3(p * freq);
    let grad = vec3f(fbm3((p + vec3f(e, 0, 0)) * freq) - h0,
                     fbm3((p + vec3f(0, e, 0)) * freq) - h0,
                     fbm3((p + vec3f(0, 0, e)) * freq) - h0) / e;
    let tangent = grad - n * dot(grad, n);
    return normalize(n - tangent * amount / freq);
}

fn any_tangent(n: vec3f) -> vec3f {
    let a = select(vec3f(1, 0, 0), vec3f(0, 1, 0), abs(n.x) > 0.9);
    return normalize(cross(a, n));
}

fn surface(m: Mat, p: vec3f, uv: vec2f, n_in: vec3f, ng: vec3f, fine: bool) -> Surf {
    var s: Surf;
    s.albedo = m.base;
    s.n = n_in;
    s.t = any_tangent(n_in);
    s.ax = m.rough;
    s.ay = m.rough;
    s.trans = m.trans;
    s.trans_tint = m.tint;
    s.emit = vec3f(0);
    s.art = -1;
    var metal = m.metal;
    var spec = m.spec;

    switch m.kind {
        case 1u: {
            // Timber. Growth rings stretched along the grain, with the fine
            // dark pores that keep it from reading as a brown gradient.
            let q = uv * m.p.x + m.p.z * 7.31;
            let warp = fbm2(vec2f(q.x * 1.5, q.y * 6.0));
            let ring = q.y * 55.0 + warp * 9.0;
            let band = 0.5 + 0.5 * sin(ring * TAU);
            let streak = fbm2(vec2f(q.x * 2.0, q.y * 160.0));
            let fine = noise2(vec2f(q.x * 25.0, q.y * 1400.0));
            let pores = smoothstep(0.55, 0.95, noise2(vec2f(q.x * 90.0, q.y * 2200.0)));
            let t = clamp(band * 0.45 + streak * 0.85 - 0.12, 0.0, 1.0);
            var c = mix(m.base, m.tint, t);
            c *= (0.86 + 0.28 * fine) * (1.0 - pores * 0.30) * (0.92 + 0.16 * fbm2(q * vec2f(0.8, 2.5)));
            s.albedo = c;
            let r = m.rough * (0.85 + 0.4 * streak) + pores * 0.15;
            s.ax = r; s.ay = r;
        }
        case 2u: {
            // Painted plaster: a roller leaves a faint orange-peel, and no
            // wall is one flat value from corner to corner.
            let mottle = fbm3(p * 2.2) * 0.7 + fbm3(p * 9.0) * 0.3;
            s.albedo = m.base * (0.93 + 0.14 * mottle);
            if fine {
                s.n = bump3(n_in, p, 900.0, m.p.x);
                s.n = bump3(s.n, p + 3.7, 60.0, m.p.x * 0.35);
            }
        }
        case 3u: {
            // Vinyl. The groove is far too fine to see, so what remains is
            // its effect on the highlight: tight along the groove, smeared
            // across it. Silent bands between tracks stay glossy.
            let d = p - m.q.xyz;
            let r = length(d.xz);
            let radial = vec3f(d.x, 0.0, d.z) / max(r, 1e-5);
            s.t = cross(vec3f(0, 1, 0), radial);
            var groove = smoothstep(0.0555, 0.0585, r) * (1.0 - smoothstep(0.1445, 0.1462, r));
            let band = fract(r * m.p.y + m.p.z);
            groove *= smoothstep(0.0, 0.035, band) * (1.0 - smoothstep(0.965, 1.0, band));
            let fine = noise2(vec2f(r * 9000.0, 0.0));
            s.ax = mix(0.045, 0.07 + 0.03 * fine, groove);
            s.ay = mix(0.045, 0.34, groove);
            // Grooves hold a little dust, which lifts the black very slightly.
            s.albedo = m.base * mix(1.0, 1.25, groove) + vec3f(0.004) * groove;
            // A shallow ripple so the highlight wanders the way it does on
            // a real pressing, which is never truly flat.
            let ang = atan2(d.z, d.x);
            let warp = sin(ang * 2.0 + r * 30.0) * 0.006 + sin(ang * 5.0 - r * 55.0) * 0.003;
            s.n = normalize(n_in + radial * warp * groove);
        }
        case 4u: {
            s.art = i32(m.p.x);
            if m.p.y > 0.5 {
                let d = p - m.q.xyz;
                s.art_uv = vec2f(d.x, d.z) / (2.0 * m.q.w) + 0.5;
            } else {
                s.art_uv = uv;
            }
            // Paper has tooth. It is the difference between a print and a screen.
            let tooth = noise2(uv * 900.0) * 0.08;
            s.ax = m.rough + tooth; s.ay = s.ax;
        }
        case 5u: {
            // Brushed or turned metal.
            if m.p.x > 0.5 {
                let d = p - m.q.xyz;
                let radial = normalize(vec3f(d.x, 0.0, d.z) + vec3f(1e-6, 0, 0));
                s.t = normalize(cross(vec3f(0, 1, 0), radial) + n_in * 1e-4);
                let r = length(d.xz);
                let lines = noise2(vec2f(r * 6000.0, 1.0));
                s.ax = m.rough * 0.45;
                s.ay = m.rough * (1.6 + 0.8 * lines);
            } else {
                s.t = normalize(m.q.xyz - n_in * dot(m.q.xyz, n_in) + vec3f(1e-5));
                let across = dot(p, cross(n_in, s.t));
                let lines = noise2(vec2f(across * 5000.0, dot(p, s.t) * 12.0));
                s.ax = m.rough * 0.5;
                s.ay = m.rough * (1.5 + 0.9 * lines);
            }
            s.albedo = m.base * (0.96 + 0.08 * fbm3(p * 40.0));
        }
        case 6u: {
            // A leaf: darker along the midrib and veins, lighter and more
            // yellow where light comes through the blade.
            let across = abs(uv.y - 0.5) * 2.0;
            let rib = smoothstep(0.035, 0.0, across);
            let vein_phase = uv.x * m.p.x - across * m.p.y;
            let vein = smoothstep(0.42, 0.5, abs(fract(vein_phase) - 0.5)) * (1.0 - across * 0.6);
            let blotch = fbm2(uv * vec2f(9.0, 5.0) + m.p.z);
            var c = mix(m.base, m.tint, blotch * 0.35);
            c = mix(c, m.tint * 1.15, max(rib, vein * 0.45));
            s.albedo = c * (0.85 + 0.3 * blotch);
            s.trans_tint = mix(m.tint, m.base, 0.3) * 1.2;
            let side = dot(n_in, ng);
            s.ax = m.rough * (1.0 + 0.6 * blotch); s.ay = s.ax;
            s.n = normalize(n_in + s.t * (vein - 0.3) * 0.12 * sign(side));
        }
        case 7u: {
            s.emit = m.base * m.emit;
            s.albedo = vec3f(0);
        }
        case 8u: {
            // Felt and woven cloth: flat, soft, a little uneven.
            let weave = noise2(uv * m.p.x) * 0.5 + noise2(uv * m.p.x * 0.23) * 0.5;
            s.albedo = m.base * (0.82 + 0.36 * weave);
            s.n = normalize(n_in + s.t * (weave - 0.5) * 0.35);
        }
        case 9u: {
            let a = m.p.xy + fract(uv) * m.p.zw;
            s.albedo = textureSampleLevel(atlas, atlas_smp, a, 0.0).rgb * m.base;
            let tooth = noise2(uv * 700.0) * 0.1;
            s.ax = m.rough + tooth; s.ay = s.ax;
        }
        case 10u: {
            // Fired clay and glaze: mottled, with the odd darker fleck.
            let mottle = fbm3(p * m.p.x);
            let fleck = smoothstep(0.78, 0.9, noise3(p * m.p.x * 14.0));
            s.albedo = mix(m.base, m.tint, mottle) * (1.0 - fleck * 0.25);
            if fine { s.n = bump3(n_in, p, m.p.x * 20.0, m.p.y); }
            s.ax = m.rough * (0.8 + 0.5 * mottle); s.ay = s.ax;
        }
        case 11u: {
            // The fore-edge of a book, or a stack of sleeves seen side on.
            let line = noise2(vec2f(uv.y * m.p.x, 3.0));
            s.albedo = m.base * (0.72 + 0.34 * line);
        }
        case 12u: {
            // Smooth lacquer or anodised plate that has been handled: the
            // colour is even, the gloss is not.
            let smudge = fbm3(p * 14.0) * 0.6 + fbm3(p * 55.0) * 0.4;
            s.ax = m.rough * (0.7 + 0.9 * smudge); s.ay = s.ax;
            s.albedo = m.base * (0.97 + 0.06 * fbm3(p * 5.0));
        }
        default: {}
    }

    s.f0 = mix(vec3f(0.04 * spec), s.albedo, metal);
    s.albedo = s.albedo * (1.0 - metal);
    s.ax = clamp(s.ax, 0.02, 1.0);
    s.ay = clamp(s.ay, 0.02, 1.0);
    return s;
}

// MARK: Reflection

fn fresnel(f0: vec3f, c: f32) -> vec3f {
    let k = pow(1.0 - clamp(c, 0.0, 1.0), 5.0);
    return f0 + (vec3f(1.0) - f0) * k;
}

fn lum(c: vec3f) -> f32 { return dot(c, vec3f(0.2126, 0.7152, 0.0722)); }

// Everything below works in a frame where z is the surface normal and x is
// the scratch direction.
fn ggx_d(h: vec3f, ax: f32, ay: f32) -> f32 {
    let d = (h.x * h.x) / (ax * ax) + (h.y * h.y) / (ay * ay) + h.z * h.z;
    return 1.0 / (PI * ax * ay * d * d);
}
fn ggx_lambda(w: vec3f, ax: f32, ay: f32) -> f32 {
    let a = (w.x * w.x * ax * ax + w.y * w.y * ay * ay) / max(w.z * w.z, 1e-8);
    return (sqrt(1.0 + a) - 1.0) * 0.5;
}
fn ggx_g1(w: vec3f, ax: f32, ay: f32) -> f32 { return 1.0 / (1.0 + ggx_lambda(w, ax, ay)); }

// Sample a microfacet normal that the viewer can actually see.
fn ggx_sample(wo: vec3f, ax: f32, ay: f32, u: vec2f) -> vec3f {
    let vh = normalize(vec3f(ax * wo.x, ay * wo.y, wo.z));
    let l2 = vh.x * vh.x + vh.y * vh.y;
    let t1 = select(vec3f(1, 0, 0), vec3f(-vh.y, vh.x, 0.0) / sqrt(max(l2, 1e-12)), l2 > 1e-10);
    let t2 = cross(vh, t1);
    let r = sqrt(u.x);
    let phi = TAU * u.y;
    let a = r * cos(phi);
    var b = r * sin(phi);
    let k = 0.5 * (1.0 + vh.z);
    b = (1.0 - k) * sqrt(max(1.0 - a * a, 0.0)) + k * b;
    let nh = a * t1 + b * t2 + sqrt(max(0.0, 1.0 - a * a - b * b)) * vh;
    return normalize(vec3f(ax * nh.x, ay * nh.y, max(nh.z, 1e-6)));
}

struct Lobes { diff: vec3f, spec: vec3f, pdf_d: f32, pdf_s: f32 }

// What the surface sends toward `wi` given light from `wo`, split so that
// the matte part of album art can be kept apart from its gloss. `diff` here
// leaves the albedo out; the caller multiplies it in.
fn evaluate(s: Surf, wo: vec3f, wi: vec3f) -> Lobes {
    var r: Lobes;
    r.diff = vec3f(0); r.spec = vec3f(0); r.pdf_d = 0.0; r.pdf_s = 0.0;
    if wi.z * wo.z <= 0.0 {
        // Through the sheet: leaves, lampshades, paper.
        if s.trans > 0.0 {
            r.diff = s.trans_tint * s.trans * abs(wi.z) / PI;
            r.pdf_d = s.trans * abs(wi.z) / PI;
        }
        return r;
    }
    let h = normalize(wo + wi);
    let f = fresnel(s.f0, dot(wo, h));
    let d = ggx_d(h, s.ax, s.ay);
    let g1o = ggx_g1(wo, s.ax, s.ay);
    let g2 = 1.0 / (1.0 + ggx_lambda(wo, s.ax, s.ay) + ggx_lambda(wi, s.ax, s.ay));
    r.spec = f * d * g2 / (4.0 * wo.z);
    r.pdf_s = d * g1o / (4.0 * wo.z);
    let keep = vec3f(1.0) - fresnel(s.f0, wo.z);
    r.diff = keep * (1.0 - s.trans) * wi.z / PI;
    r.pdf_d = (1.0 - s.trans) * wi.z / PI;
    return r;
}

fn spec_chance(s: Surf, wo: vec3f) -> f32 {
    let f = lum(fresnel(s.f0, wo.z));
    let d = lum(s.albedo) * (1.0 - f) + lum(s.trans_tint) * s.trans * 0.5;
    if d <= 1e-5 { return 1.0; }
    return clamp(f / (f + d), 0.12, 0.88);
}

fn cosine_dir(u: vec2f) -> vec3f {
    let r = sqrt(u.x);
    let a = TAU * u.y;
    return vec3f(r * cos(a), r * sin(a), sqrt(max(0.0, 1.0 - u.x)));
}

// MARK: Lights

fn hit_lights(ro: vec3f, rd: vec3f, tmax: f32, which: ptr<function, i32>) -> f32 {
    var best = tmax;
    *which = -1;
    for (var i = 0; i < i32(g.counts.z); i++) {
        let l = g.lights[i];
        let kind = u32(l.pos.w);
        if kind == 1u {
            let n = normalize(cross(l.u.xyz, l.v.xyz));
            let dn = dot(rd, n);
            if dn >= -1e-6 { continue; }
            let t = dot(l.pos.xyz - ro, n) / dn;
            if t <= EPS || t >= best { continue; }
            let d = ro + rd * t - l.pos.xyz;
            let a = dot(d, l.u.xyz) / dot(l.u.xyz, l.u.xyz);
            let b = dot(d, l.v.xyz) / dot(l.v.xyz, l.v.xyz);
            if abs(a) <= 1.0 && abs(b) <= 1.0 { best = t; *which = i; }
        } else if kind == 2u {
            let oc = ro - l.pos.xyz;
            let b = dot(oc, rd);
            let c = dot(oc, oc) - l.u.w * l.u.w;
            let disc = b * b - c;
            if disc <= 0.0 { continue; }
            let t = -b - sqrt(disc);
            if t > EPS && t < best { best = t; *which = i; }
        }
    }
    return best;
}

// The chance, per unit solid angle, that sampling light `i` from `p` would
// have picked direction `wi`. Needed to weigh a ray that found the light on
// its own against one that was aimed at it.
fn light_pdf(i: i32, p: vec3f, wi: vec3f, t: f32) -> f32 {
    let l = g.lights[i];
    let kind = u32(l.pos.w);
    if kind == 1u {
        let cr = cross(l.u.xyz, l.v.xyz);
        let area = 4.0 * length(cr);
        let c = abs(dot(wi, normalize(cr)));
        return t * t / max(area * c, 1e-9);
    }
    let d2 = dot(l.pos.xyz - p, l.pos.xyz - p);
    let s2 = clamp(l.u.w * l.u.w / d2, 0.0, 1.0);
    let cmax = sqrt(1.0 - s2);
    return 1.0 / (TAU * max(1.0 - cmax, 1e-7));
}

// Roughly how much light `i` could put on a surface at `p` facing `n`,
// were nothing in the way. Only ever used to decide which light to ask.
fn light_reach(i: i32, p: vec3f, n: vec3f, both_sides: bool) -> f32 {
    let l = g.lights[i];
    let kind = u32(l.pos.w);
    let power = lum(l.color.rgb);
    if kind == 0u {
        let c = dot(l.pos.xyz, n);
        return power * select(max(c, 0.0), abs(c), both_sides);
    }
    let d = l.pos.xyz - p;
    let d2 = dot(d, d);
    let w = d / sqrt(max(d2, 1e-12));
    let c = dot(w, n);
    let facing = select(max(c, 0.0), abs(c), both_sides);
    if kind == 1u {
        let cr = cross(l.u.xyz, l.v.xyz);
        let area = 4.0 * length(cr);
        // From its middle a sheet seen edge on gives nothing, though its
        // near corner may; a little is kept for that.
        let out = max(-dot(w, normalize(cr)), 0.0);
        return power * area * (out * facing + 0.02) / (d2 + area);
    }
    let r2 = l.u.w * l.u.w;
    return power * PI * r2 * (facing + 0.02) / max(d2, r2);
}

struct LightSample { wi: vec3f, dist: f32, radiance: vec3f, pdf: f32, delta: bool }

fn sample_light(i: i32, p: vec3f) -> LightSample {
    var r: LightSample;
    let l = g.lights[i];
    let kind = u32(l.pos.w);
    r.delta = false;
    if kind == 0u {
        // The sun, softened to a small disc so shadows have an edge.
        let u = rnd2();
        let cmax = cos(l.u.w);
        let c = 1.0 - u.x * (1.0 - cmax);
        let sn = sqrt(max(0.0, 1.0 - c * c));
        let a = TAU * u.y;
        let w = l.pos.xyz;
        let t = any_tangent(w);
        let b = cross(w, t);
        r.wi = normalize(t * cos(a) * sn + b * sin(a) * sn + w * c);
        r.dist = 1e4;
        r.radiance = l.color.rgb;
        r.pdf = 1.0;
        r.delta = true;
    } else if kind == 1u {
        let u = rnd2() * 2.0 - 1.0;
        let q = l.pos.xyz + l.u.xyz * u.x + l.v.xyz * u.y;
        let d = q - p;
        let d2 = dot(d, d);
        r.dist = sqrt(d2);
        r.wi = d / r.dist;
        let cr = cross(l.u.xyz, l.v.xyz);
        let c = -dot(r.wi, normalize(cr));
        if c <= 1e-5 { r.pdf = 0.0; return r; }
        r.pdf = d2 / (4.0 * length(cr) * c);
        r.radiance = l.color.rgb;
    } else {
        let d = l.pos.xyz - p;
        let d2 = dot(d, d);
        let s2 = clamp(l.u.w * l.u.w / d2, 0.0, 1.0);
        let cmax = sqrt(1.0 - s2);
        let u = rnd2();
        let c = 1.0 - u.x * (1.0 - cmax);
        let sn = sqrt(max(0.0, 1.0 - c * c));
        let a = TAU * u.y;
        let w = normalize(d);
        let t = any_tangent(w);
        let b = cross(w, t);
        r.wi = normalize(t * cos(a) * sn + b * sin(a) * sn + w * c);
        r.dist = max(sqrt(d2) - l.u.w, 1e-4);
        r.pdf = 1.0 / (TAU * max(1.0 - cmax, 1e-7));
        r.radiance = l.color.rgb;
    }
    return r;
}

// MARK: One path

struct Sample {
    base: vec3f,
    glow: vec3f,
    art: vec3f,
    tone: vec3f,   // the colour left out of `glow`
    slot: i32,
    uv: vec2f,
    wanted: bool,  // whether the path set out from what was asked for
}

// All of a path's light in one, with a plain grey standing in for the art.
fn total(s: Sample) -> vec3f { return s.base + s.glow * s.tone + s.art * 0.5; }

fn sound(s: Sample) -> bool {
    return all(s.base == s.base) && all(s.art == s.art) && all(s.glow == s.glow);
}

fn pow_heur(a: f32, b: f32) -> f32 { return a * a / max(a * a + b * b, 1e-20); }

fn path(ro_in: vec3f, rd_in: vec3f) -> Sample {
    var out: Sample;
    out.base = vec3f(0); out.glow = vec3f(0); out.art = vec3f(0); out.tone = vec3f(0);
    out.slot = -1; out.wanted = true;
    var ro = ro_in;
    var rd = rd_in;
    var thr = vec3f(1.0);
    // At the first surface matte and gloss part company. One path serves
    // both from there on: whatever it finds is shared out, the gloss's
    // share to the picture and the matte's, with the surface's own colour
    // left out, to `side`: the art layer or the bounced-light one.
    var share_base = vec3f(1.0);
    var share_side = vec3f(0.0);
    var side = 0;   // 0 none yet, 1 art, 2 glow
    // The colour left out, kept so that how long the path is worth
    // following is judged by what it will really add.
    var held = vec3f(1.0);
    var last_pdf = -1.0;
    var last_p = ro;
    let bounces = i32(g.opts.x);

    for (var depth = 0; depth <= bounces; depth++) {
        // Every bounce starts at a fixed place in the sequence, so that a
        // decision is always paired with the same one in other samples.
        dim = 4u + u32(depth) * 12u;
        // The arm hides something else in every place it is in, and is
        // hidden by something else. So the eye is shown one or the other,
        // the arm or the room, as if nothing were in front of it.
        let eye = depth == 0;
        let h = trace(ro, rd, !(eye && arm_wanted), select(arm_there, arm_wanted, eye));
        var li: i32;
        let tl = hit_lights(ro, rd, h.t, &li);
        if eye && arm_wanted && (!h.arm || li >= 0) {
            out.wanted = false;
            break;
        }
        if li >= 0 {
            var w = 1.0;
            if last_pdf > 0.0 { w = pow_heur(last_pdf, light_pdf(li, last_p, rd, tl)); }
            let e = thr * g.lights[li].color.rgb * w;
            out.base += share_base * e;
            if side == 1 { out.art += share_side * e; } else if side == 2 { out.glow += share_side * e; }
            break;
        }
        if h.t >= 1e9 { break; }

        let tr = tris[h.tri];
        let at = attrs[h.tri];
        let w0 = 1.0 - h.u - h.v;
        var ns = normalize(at.n0 * w0 + at.n1 * h.u + at.n2 * h.v);
        var ng = normalize(cross(tr.e1, tr.e2));
        if h.arm {
            ns = normalize((g.arm_fwd * vec4f(ns, 0.0)).xyz);
            ng = normalize((g.arm_fwd * vec4f(ng, 0.0)).xyz);
        }
        let uv = vec2f(at.u0, at.v0) * w0 + vec2f(at.u1, at.v1) * h.u + vec2f(at.u2, at.v2) * h.v;
        let p = ro + rd * h.t;
        if dot(ng, rd) > 0.0 { ng = -ng; }
        if dot(ns, ng) < 0.0 { ns = -ns; }

        let m = mats[tr.mat];
        var s = surface(m, p, uv, ns, ng, depth == 0);
        if dot(s.n, ng) < 0.05 { s.n = normalize(s.n + ng * 0.3); }

        if lum(s.emit) > 0.0 {
            let e = thr * s.emit;
            out.base += share_base * e;
            if side == 1 { out.art += share_side * e; } else if side == 2 { out.glow += share_side * e; }
        }

        // Shading frame.
        let tx = normalize(s.t - s.n * dot(s.t, s.n));
        let ty = cross(s.n, tx);
        var wo = vec3f(dot(-rd, tx), dot(-rd, ty), dot(-rd, s.n));
        wo.z = max(wo.z, 1e-4);

        let is_art = depth == 0 && s.art >= 0;
        if is_art { out.slot = s.art; out.uv = s.art_uv; }
        // Art seen second-hand, in a reflection or as bounced colour, has
        // to make do with a stand-in.
        let albedo = s.albedo;
        if depth == 0 { out.tone = albedo; }

        // Light arriving straight from each source.
        // The first surface is lit by every source; after that one stands in
        // for all of them, chosen in proportion to how much it could give
        // this point. A sunlit patch is then almost always asked about the
        // sun, and a corner by the lamp about the lamp.
        let nl = i32(g.counts.z);
        var first_light = 0;
        var last_light = nl;
        var pick = 1.0;
        if depth > 0 && nl > 1 {
            var share: array<f32, 6>;
            var total = 0.0;
            for (var i = 0; i < nl; i++) {
                share[i] = light_reach(i, p, ng, s.trans > 0.0);
                total += share[i];
            }
            // Never quite zero: the guess knows nothing of gloss or of a
            // bumped normal, and a light that is never asked is a bias.
            let floor = 0.1 / f32(nl);
            let u = rnd();
            var acc = 0.0;
            first_light = nl - 1;
            for (var i = 0; i < nl; i++) {
                let chance = select(1.0 / f32(nl), 0.9 * share[i] / total + floor, total > 0.0);
                acc += chance;
                pick = 1.0 / chance;
                if u < acc { first_light = i; break; }
            }
            last_light = first_light + 1;
        }
        for (var i = first_light; i < last_light; i++) {
            var ls = sample_light(i, p);
            if ls.pdf <= 0.0 { continue; }
            ls.radiance *= pick;
            let wi = vec3f(dot(ls.wi, tx), dot(ls.wi, ty), dot(ls.wi, s.n));
            let through = dot(ls.wi, ng) < 0.0;
            if through && s.trans <= 0.0 { continue; }
            // A shade's glow is for the eye. The light it passes on to the
            // room is already carried by shadow rays going straight through.
            if through && depth > 0 && m.kind == 0u && m.p.w > 0.5 { continue; }
            let lobes = evaluate(s, wo, wi);
            if lum(lobes.diff) + lum(lobes.spec) <= 0.0 { continue; }
            let origin = p + ng * select(EPS * 4.0, -EPS * 4.0, through);
            if blocked(origin, ls.wi, ls.dist - EPS * 8.0) { continue; }
            var wd = 1.0;
            var ws = 1.0;
            if !ls.delta {
                let pc = spec_chance(s, wo);
                wd = pow_heur(ls.pdf, pc * lobes.pdf_s + (1.0 - pc) * lobes.pdf_d);
                ws = wd;
            }
            let scale = thr * ls.radiance * shadow_tint / ls.pdf;
            var d = scale * lobes.diff * wd;
            if !through && !is_art { d *= albedo; }
            let sp = scale * lobes.spec * ws;
            if is_art && !through {
                out.art += d;
                out.base += sp;
            } else if depth == 0 {
                out.base += d + sp;
            } else {
                // The limit on a stray spark is on what reaches the
                // picture, so it is measured after the path's shares.
                let worth = share_base + share_side * held;
                let most = g.opts.y / max(max(worth.x, max(worth.y, worth.z)), 1e-4);
                let e = min(d + sp, vec3f(most));
                out.base += share_base * e;
                if side == 1 { out.art += share_side * e; } else if side == 2 { out.glow += share_side * e; }
            }
        }

        if depth == bounces { break; }

        // Choose where the path goes next.
        let pc = spec_chance(s, wo);
        var wi: vec3f;
        if rnd() < pc {
            let hh = ggx_sample(wo, s.ax, s.ay, rnd2());
            wi = reflect(-wo, hh);
            if wi.z <= 0.0 { break; }
        } else {
            wi = cosine_dir(rnd2());
            if rnd() < s.trans { wi.z = -wi.z; }
        }
        let lobes = evaluate(s, wo, wi);
        let pdf = pc * lobes.pdf_s + (1.0 - pc) * lobes.pdf_d;
        if pdf <= 1e-9 { break; }
        let through = wi.z < 0.0;
        if depth == 0 && !through {
            share_base = lobes.spec / pdf;
            share_side = lobes.diff / pdf;
            side = select(2, 1, is_art);
            held = select(albedo, vec3f(0.6), is_art);
        } else {
            let f = lobes.spec + lobes.diff * select(albedo, vec3f(1.0), through);
            thr *= f / pdf;
        }
        last_pdf = pdf;

        let dir = normalize(tx * wi.x + ty * wi.y + s.n * wi.z);
        // A bumped normal can aim a reflection into the surface.
        if dot(dir, ng) * wi.z <= 0.0 { break; }
        last_p = p;
        ro = p + ng * select(EPS * 4.0, -EPS * 4.0, through);
        rd = dir;

        // Paths that have stopped carrying much are ended at random.
        if depth >= 1 {
            let worth = thr * (share_base + share_side * held);
            let q = clamp(max(worth.x, max(worth.y, worth.z)), 0.05, 0.95);
            if rnd() > q { break; }
            thr /= q;
        }
    }
    return out;
}

// MARK: Camera

fn aperture(u: vec2f) -> vec2f {
    let blades = g.opts.z;
    if blades < 3.0 {
        let r = sqrt(u.x);
        return vec2f(r * cos(TAU * u.y), r * sin(TAU * u.y));
    }
    // A polygon, so that out-of-focus highlights have the faint corners a
    // real iris gives them.
    let k = floor(u.x * blades);
    let fx = fract(u.x * blades);
    let a0 = (k + 0.15) / blades * TAU;
    let a1 = (k + 1.15) / blades * TAU;
    var b = vec2f(fx, u.y);
    if b.x + b.y > 1.0 { b = 1.0 - b; }
    return vec2f(cos(a0), sin(a0)) * b.x + vec2f(cos(a1), sin(a1)) * b.y;
}

struct VsOut { @builtin(position) pos: vec4f }

@vertex
fn vs(@builtin(vertex_index) i: u32) -> VsOut {
    var o: VsOut;
    let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    o.pos = vec4f(p * 2.0 - 1.0, 0.0, 1.0);
    return o;
}

struct Ray { ro: vec3f, rd: vec3f }

// Sample `n` of pixel `px`: somewhere within the pixel, through somewhere
// on the lens.
fn lens_ray(px: vec2f, n: u32) -> Ray {
    sample_n = n;
    dim = 0u;
    // A tent a pixel wide on each side: slightly soft, the way film is.
    let j = rnd2();
    let tent = vec2f(
        select(1.0 - sqrt(2.0 - 2.0 * j.x), sqrt(2.0 * j.x) - 1.0, j.x < 0.5),
        select(1.0 - sqrt(2.0 - 2.0 * j.y), sqrt(2.0 * j.y) - 1.0, j.y < 0.5));
    let q = (px + 0.5 + tent * 0.85) / g.res.xy * 2.0 - 1.0;
    let dir = normalize(g.cam_fwd.xyz + g.cam_right.xyz * q.x * g.cam_right.w
                        - g.cam_up.xyz * q.y * g.cam_up.w);
    let focus = g.cam_pos.xyz + dir * (g.cam_fwd.w / dot(dir, g.cam_fwd.xyz));
    let lens = aperture(rnd2()) * g.cam_pos.w;
    let ro = g.cam_pos.xyz + g.cam_right.xyz * lens.x + g.cam_up.xyz * lens.y;
    return Ray(ro, normalize(focus - ro));
}

struct FsOut {
    @location(0) base: vec4f,
    @location(1) art: vec4f,
    @location(2) uv: vec4f,
    @location(3) glow: vec4f,
}

@fragment
fn fs(in: VsOut) -> FsOut {
    let px = floor(in.pos.xy) + g.res.zw;
    rng = pcg(u32(px.x) + pcg(u32(px.y) + pcg(g.counts.x)));
    let spp = i32(g.counts.y);
    let first = u32(g.opts.w);

    var base = vec3f(0);
    var glow = vec3f(0);
    var irr: array<vec3f, 3>;
    var cnt: array<f32, 3>;
    var su: array<vec3f, 3>;
    for (var k = 0; k < 3; k++) { irr[k] = vec3f(0); cnt[k] = 0.0; su[k] = vec3f(0); }

    for (var i = 0; i < spp; i++) {
        let ray = lens_ray(px, first + u32(i));
        let s = path(ray.ro, ray.rd);
        if !sound(s) { continue; }
        base += s.base;
        glow += s.glow;
        if s.slot >= 0 {
            irr[s.slot] += s.art;
            cnt[s.slot] += 1.0;
            su[s.slot] += vec3f(s.uv, dot(s.uv, s.uv));
        }
    }

    // A pixel shows one piece of art. Where two meet, the larger share wins
    // and the other is folded into the picture with a neutral paper tone.
    var k = 0;
    if cnt[1] > cnt[k] { k = 1; }
    if cnt[2] > cnt[k] { k = 2; }
    for (var j = 0; j < 3; j++) {
        if j != k { base += irr[j] * 0.45; }
    }

    let inv = 1.0 / f32(spp);
    var o: FsOut;
    o.base = vec4f(base * inv, 1.0);
    o.glow = vec4f(glow * inv, 1.0);
    let c = cnt[k] * inv;
    o.art = vec4f(irr[k] * inv, f32(k) * c);
    var mean = vec2f(0);
    var spread = 0.0;
    if cnt[k] > 0.0 {
        mean = su[k].xy / cnt[k];
        spread = max(su[k].z / cnt[k] - dot(mean, mean), 0.0);
    }
    // Weighted by coverage so later passes average correctly. Half floats
    // are finest near zero, so a place on a cover is counted from its
    // middle; but they do run out, so the spread is written large.
    o.uv = vec4f((mean - 0.5) * c, spread * 256.0 * c, c);
    return o;
}

// MARK: The first surface

struct FirstOut {
    @location(0) tone: vec4f,
    // Facing across and up the frame, how far off it is, and what it is made
    // of. Distance is from the plane in focus: a half float holds a small
    // number far more finely than a large one.
    @location(1) guide: vec4f,
}

// The same rays as `fs` sends, followed only as far as the first thing
// they meet. No light is gathered, so this costs a small fraction of a pass.
@fragment
fn fs_first(in: VsOut) -> FirstOut {
    let px = floor(in.pos.xy) + g.res.zw;
    rng = pcg(u32(px.x) + pcg(u32(px.y) + pcg(g.counts.x)));
    let spp = i32(g.counts.y);
    var tone = vec3f(0);
    var guide = vec4f(0);
    for (var i = 0; i < spp; i++) {
        let ray = lens_ray(px, u32(i));
        var h = trace(ray.ro, ray.rd, true, false);
        var li: i32;
        let tl = hit_lights(ray.ro, ray.rd, h.t, &li);
        if li >= 0 { guide += vec4f(0.0, 0.0, tl - g.cam_fwd.w, -1.0); continue; }
        if h.t >= 1e9 { continue; }
        let tr = tris[h.tri];
        let at = attrs[h.tri];
        let w0 = 1.0 - h.u - h.v;
        var ns = normalize(at.n0 * w0 + at.n1 * h.u + at.n2 * h.v);
        var ng = normalize(cross(tr.e1, tr.e2));
        let uv = vec2f(at.u0, at.v0) * w0 + vec2f(at.u1, at.v1) * h.u + vec2f(at.u2, at.v2) * h.v;
        if dot(ng, ray.rd) > 0.0 { ng = -ng; }
        if dot(ns, ng) < 0.0 { ns = -ns; }
        let s = surface(mats[tr.mat], ray.ro + ray.rd * h.t, uv, ns, ng, true);
        // Art has no tone of its own here: it is laid in afterwards.
        if s.art < 0 { tone += s.albedo; }
        // The smooth normal, not the bumped one: orange peel on a wall is
        // not an edge.
        guide += vec4f(dot(ns, g.cam_right.xyz), dot(ns, g.cam_up.xyz), h.t - g.cam_fwd.w, f32(tr.mat));
    }
    let inv = 1.0 / f32(spp);
    var o: FirstOut;
    o.tone = vec4f(tone * inv, 1.0);
    o.guide = guide * inv;
    return o;
}

// MARK: The arm

// The arm by itself: the light that comes off it, and how much of the pixel
// it fills.
@fragment
fn fs_own(in: VsOut) -> @location(0) vec4f {
    let px = floor(in.pos.xy) + g.res.zw;
    rng = pcg(u32(px.x) + pcg(u32(px.y) + pcg(g.counts.x)));
    let spp = i32(g.counts.y);
    arm_there = true;
    arm_wanted = true;
    var own = vec4f(0);
    for (var i = 0; i < spp; i++) {
        let ray = lens_ray(px, u32(g.opts.w) + u32(i));
        let s = path(ray.ro, ray.rd);
        if s.wanted && sound(s) { own += vec4f(total(s), 1.0); }
    }
    return own / f32(spp);
}

struct ShadeOut { @location(0) there: vec4f, @location(1) gone: vec4f }

// The room behind the arm, with the arm there and with it gone. The two are
// followed along the same paths, so wherever the arm has no part in things
// they agree exactly, however noisy each may be, and only paths that did
// meet the arm have to be followed twice.
@fragment
fn fs_shade(in: VsOut) -> ShadeOut {
    let px = floor(in.pos.xy) + g.res.zw;
    rng = pcg(u32(px.x) + pcg(u32(px.y) + pcg(g.counts.x)));
    let spp = i32(g.counts.y);
    arm_wanted = false;
    var o: ShadeOut;
    o.there = vec4f(0);
    o.gone = vec4f(0);
    for (var i = 0; i < spp; i++) {
        let ray = lens_ray(px, u32(g.opts.w) + u32(i));
        arm_there = true;
        arm_met = false;
        var there = vec3f(0);
        var gone = vec3f(0);
        var good = true;
        // Twice round at most, and not the same thing written out twice:
        // it makes for half the work for Metal's compiler.
        for (var again = 0; again < 2; again++) {
            let s = path(ray.ro, ray.rd);
            good = good && sound(s);
            gone = total(s);
            if again == 0 { there = gone; }
            if !arm_met { break; }
            arm_there = false;
        }
        if !good { continue; }
        o.there += vec4f(there, 1.0);
        o.gone += vec4f(gone, 1.0);
    }
    o.there /= f32(spp);
    o.gone /= f32(spp);
    return o;
}
