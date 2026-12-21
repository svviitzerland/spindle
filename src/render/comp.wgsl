// The developing bath.
//
// The path tracer leaves three layers of raw light. This turns them into a
// picture: the album art is laid into its own layer and turned to wherever
// the record has got to, then the whole frame is exposed, toned and given a
// trace of grain. It runs every frame while a record plays, and it is all
// that runs.

struct Comp {
    size: vec4f,     // width, height, held-state rect origin
    spin: vec4f,     // record angle, exposure, grain, vignette
    look: vec4f,     // contrast, saturation, bloom, fade in
    art: vec4f,      // art texture sizes: label, sleeve, last played; arm blend
    rect: vec4f,     // arm region: x, y, width, height in pixels
    tint: vec4f,     // white balance rgb, time for grain
}

@group(0) @binding(0) var<uniform> c: Comp;
@group(0) @binding(1) var base_tex: texture_2d<f32>;
@group(0) @binding(2) var art_tex: texture_2d<f32>;
@group(0) @binding(3) var uv_tex: texture_2d<f32>;
@group(0) @binding(4) var bloom_tex: texture_2d<f32>;
@group(0) @binding(5) var label_tex: texture_2d<f32>;
@group(0) @binding(6) var sleeve_tex: texture_2d<f32>;
@group(0) @binding(7) var last_tex: texture_2d<f32>;
@group(0) @binding(8) var smp: sampler;
@group(0) @binding(9) var arm_base_tex: texture_2d<f32>;
@group(0) @binding(10) var arm_art_tex: texture_2d<f32>;
@group(0) @binding(11) var arm_uv_tex: texture_2d<f32>;

struct VsOut { @builtin(position) pos: vec4f, @location(0) uv: vec2f }

@vertex
fn vs(@builtin(vertex_index) i: u32) -> VsOut {
    var o: VsOut;
    let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    o.pos = vec4f(p * 2.0 - 1.0, 0.0, 1.0);
    o.uv = vec2f(p.x, 1.0 - p.y);
    return o;
}

fn hash(p: vec2f) -> f32 {
    var q = fract(vec3f(p.xyx) * vec3f(0.1031, 0.1030, 0.0973));
    q += dot(q, q.yzx + 33.33);
    return fract((q.x + q.y) * q.z);
}

// AgX, after Troy Sobotka. It rolls highlights off toward white the way
// film does instead of clipping each channel on its own, which is the
// difference between a lit window and a patch of pure yellow.
fn agx(v_in: vec3f) -> vec3f {
    let m = mat3x3f(0.842479062253094, 0.0423282422610123, 0.0423756549057051,
                    0.0784335999999992, 0.878468636469772, 0.0784336,
                    0.0792237451477643, 0.0791661274605434, 0.879142973793104);
    let mi = mat3x3f(1.19687900512017, -0.0528968517574562, -0.0529716355144438,
                     -0.0980208811401368, 1.15190312990417, -0.0980434501171241,
                     -0.0990297440797205, -0.0989611768448433, 1.15107367264116);
    var v = m * max(v_in, vec3f(0));
    v = clamp(log2(max(v, vec3f(1e-10))), vec3f(-12.47393), vec3f(4.026069));
    v = (v + 12.47393) / 16.5;
    let x2 = v * v;
    let x4 = x2 * x2;
    v = 15.5 * x4 * x2 - 40.14 * x4 * v + 31.96 * x4 - 6.868 * x2 * v + 0.4298 * x2 + 0.1191 * v - 0.00232;
    // The look: a little more contrast and colour than the flat base curve.
    let l = dot(v, vec3f(0.2126, 0.7152, 0.0722));
    v = pow(max(v, vec3f(0)), vec3f(c.look.x));
    v = l + (v - l) * c.look.y;
    v = mi * v;
    return pow(clamp(v, vec3f(0), vec3f(1)), vec3f(2.2));
}

fn art_colour(m: vec2f, spread: f32) -> vec3f {
    let slot = i32(floor(m.x * 0.5 + 0.25));
    var uv = vec2f(m.x - f32(slot) * 2.0, m.y);
    if slot == 0 {
        let d = uv - 0.5;
        let cs = cos(c.spin.x);
        let sn = sin(c.spin.x);
        uv = vec2f(d.x * cs - d.y * sn, d.x * sn + d.y * cs) + 0.5;
        let lod = max(log2(sqrt(spread) * c.art.x * 2.0), 0.0);
        return textureSampleLevel(label_tex, smp, uv, lod).rgb;
    } else if slot == 1 {
        let lod = max(log2(sqrt(spread) * c.art.y * 2.0), 0.0);
        return textureSampleLevel(sleeve_tex, smp, uv, lod).rgb;
    }
    let lod = max(log2(sqrt(spread) * c.art.z * 2.0), 0.0);
    return textureSampleLevel(last_tex, smp, uv, lod).rgb;
}

struct Clean { base: vec3f, art: vec3f }

// A bake that is still gathering light is speckled. Until it settles,
// each pixel borrows from the neighbours that agree with it: wide and
// forgiving at first, tighter with every pass, and a spark that agrees
// with nobody is simply outvoted.
fn clean(px: vec2i, u: vec4f) -> Clean {
    let hi = vec2i(textureDimensions(base_tex)) - 1;
    let stride = i32(c.size.w);
    var mb = vec3f(0);
    var ma = vec3f(0);
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            let q = clamp(px + vec2i(x, y) * stride, vec2i(0), hi);
            mb += textureLoad(base_tex, q, 0).rgb;
            ma += textureLoad(art_tex, q, 0).rgb;
        }
    }
    mb /= 9.0;
    ma /= 9.0;
    let tb = c.size.z * (dot(mb, vec3f(0.33)) + 0.004);
    let ta = c.size.z * (dot(ma, vec3f(0.33)) + 0.004);
    var sb = vec4f(0);
    var sa = vec4f(0);
    for (var y = -2; y <= 2; y++) {
        for (var x = -2; x <= 2; x++) {
            let q = clamp(px + vec2i(x, y) * stride, vec2i(0), hi);
            let uq = textureLoad(uv_tex, q, 0);
            // Never across the edge of a cover: the art is laid in sharp.
            let same = exp(-abs(uq.w - u.w) * 12.0);
            let near = exp(-f32(x * x + y * y) * 0.22) * same;
            let b = textureLoad(base_tex, q, 0).rgb;
            let db = b - mb;
            let wb = near * exp(-dot(db, db) / (tb * tb));
            sb += vec4f(b * wb, wb);
            let a = textureLoad(art_tex, q, 0).rgb;
            let da = a - ma;
            let wa = near * exp(-dot(da, da) / (ta * ta));
            sa += vec4f(a * wa, wa);
        }
    }
    var o: Clean;
    o.base = select(mb, sb.rgb / sb.w, sb.w > 1e-3);
    o.art = select(ma, sa.rgb / sa.w, sa.w > 1e-3);
    return o;
}

// The same, done once when a pass lands, so that a turning record does
// not pay for it on every frame.
@fragment
fn fs_clean_base(in: VsOut) -> @location(0) vec4f {
    let px = vec2i(floor(in.pos.xy));
    return vec4f(clean(px, textureLoad(uv_tex, px, 0)).base, 1.0);
}

@fragment
fn fs_clean_art(in: VsOut) -> @location(0) vec4f {
    let px = vec2i(floor(in.pos.xy));
    return vec4f(clean(px, textureLoad(uv_tex, px, 0)).art, 1.0);
}

@fragment
fn fs(in: VsOut) -> @location(0) vec4f {
    let px = vec2i(floor(in.pos.xy));
    var base = textureLoad(base_tex, px, 0).rgb;
    var art = textureLoad(art_tex, px, 0).rgb;
    var u = textureLoad(uv_tex, px, 0);

    if c.size.z > 0.0 {
        let o = clean(px, u);
        base = o.base;
        art = o.art;
    }

    // Where the tonearm is, a second small bake holds the arm in its
    // current place. Feathered at the edges so the patch cannot be seen.
    if c.art.w > 0.0 {
        let q = vec2f(px) - c.rect.xy;
        if q.x >= 0.0 && q.y >= 0.0 && q.x < c.rect.z && q.y < c.rect.w {
            let edge = min(min(q.x, q.y), min(c.rect.z - q.x, c.rect.w - q.y));
            let k = smoothstep(0.0, 24.0, edge) * c.art.w;
            base = mix(base, textureLoad(arm_base_tex, vec2i(q), 0).rgb, k);
            art = mix(art, textureLoad(arm_art_tex, vec2i(q), 0).rgb, k);
            u = mix(u, textureLoad(arm_uv_tex, vec2i(q), 0), k);
        }
    }

    var hdr = base;
    if u.w > 1e-4 {
        hdr += art * art_colour(u.xy / u.w, u.z / u.w);
    }
    hdr += textureSampleLevel(bloom_tex, smp, in.uv, 0.0).rgb * c.look.z;
    hdr *= c.tint.rgb * c.spin.y;

    // Lenses darken toward the corners. Only a little, or it becomes a filter.
    let d = (in.uv - 0.5) * vec2f(1.0, c.size.y / c.size.x) * 2.0;
    hdr *= 1.0 / pow(1.0 + dot(d, d) * c.spin.w, 2.0);

    var col = agx(hdr);
    // Grain sits in the mid-tones and leaves the highlights clean.
    let n = hash(vec2f(px) + c.tint.w) + hash(vec2f(px) * 1.37 + 71.3 + c.tint.w) - 1.0;
    let lum = dot(col, vec3f(0.2126, 0.7152, 0.0722));
    col += n * c.spin.z * (0.35 + 0.65 * sqrt(clamp(lum, 0.0, 1.0))) * (1.0 - lum * 0.6);
    return vec4f(max(col, vec3f(0)) * c.look.w, 1.0);
}

// MARK: Bloom

// The bright parts of the picture, quarter size, ready to be blurred.
@fragment
fn fs_bright(in: VsOut) -> @location(0) vec4f {
    var sum = vec3f(0);
    let dim = vec2f(textureDimensions(base_tex));
    for (var y = -1; y <= 2; y++) {
        for (var x = -1; x <= 2; x++) {
            let p = clamp(vec2i(in.uv * dim) + vec2i(x, y) * 1, vec2i(0), vec2i(dim) - 1);
            var v = textureLoad(base_tex, p, 0).rgb;
            let u = textureLoad(uv_tex, p, 0);
            if u.w > 1e-4 { v += textureLoad(art_tex, p, 0).rgb * 0.5; }
            sum += v;
        }
    }
    sum = sum / 16.0 * c.spin.y;
    let l = max(sum.r, max(sum.g, sum.b));
    let k = max(l - 1.1, 0.0) / max(l, 1e-4);
    return vec4f(min(sum * k, vec3f(40.0)), 1.0);
}

// One direction of a wide gaussian; `c.rect.xy` is the step.
@fragment
fn fs_blur(in: VsOut) -> @location(0) vec4f {
    var sum = vec3f(0);
    var total = 0.0;
    for (var i = -12; i <= 12; i++) {
        let w = exp(-f32(i * i) / 60.0);
        sum += textureSampleLevel(bloom_tex, smp, in.uv + c.rect.xy * f32(i), 0.0).rgb * w;
        total += w;
    }
    return vec4f(sum / total, 1.0);
}

// Lay a finished picture onto the screen, dissolving from the previous one.
@fragment
fn fs_blit(in: VsOut) -> @location(0) vec4f {
    let a = textureSampleLevel(bloom_tex, smp, in.uv, 0.0).rgb;
    let b = textureSampleLevel(label_tex, smp, in.uv, 0.0).rgb;
    return vec4f(mix(a, b, c.look.w), 1.0);
}
