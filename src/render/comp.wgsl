// The developing bath.
//
// The path tracer leaves three layers of raw light. This turns them into a
// picture: the album art is laid into its own layer and turned to wherever
// the record has got to, the tonearm is laid over that, and then it is all
// exposed, toned and given a trace of grain. It runs every frame while a
// record plays, over the record and no further, and it is all that runs.
//
// The picture on screen need not be the size the room was baked at. The
// room is soft and stretches; the covers, being looked up here, are as sharp
// as the display is.

struct Comp {
    size: vec4f,     // the bake: width, height; cleaning: tolerance, stride
    out: vec4f,      // the screen: width, height; where in it this target is
    spin: vec4f,     // record angle, exposure, grain, vignette
    look: vec4f,     // contrast, saturation, bloom, how far into a dissolve
    art: vec4f,      // art texture sizes: label, sleeve, last played; how
                     // far the record turns while the shutter is open
    covers: vec4f,   // the part of the bake with album art in it
    rect: vec4f,     // where the arm changes the light: x, y, width, height
    arm: vec4f,      // and where the arm itself is
    tint: vec4f,     // white balance rgb
    record: vec4f,   // the middle of its playing face; w: radius
    lens: array<vec4f, 4>,   // where from, right, up, ahead, as in `arm.wgsl`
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
@group(0) @binding(9) var arm_tex: texture_2d<f32>;
@group(0) @binding(10) var shade_tex: texture_2d<f32>;
@group(0) @binding(11) var ground_tex: texture_2d<f32>;
@group(0) @binding(12) var before_tex: texture_2d<f32>;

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

// Which cover a pixel shows: the label, the sleeve, or the one before.
fn cover(u: vec4f) -> i32 { return i32(floor(u.z / u.w)); }

// The colour of a cover at `d`, counted from its middle, where a pixel of
// the bake takes in two to the power `wide` of its width.
fn art_colour(which: i32, d: vec2f, wide: f32) -> vec3f {
    // The softer a pixel is, the softer a copy of the cover it reads. One of
    // the screen takes in less than one of the bake did.
    let lod = max(wide + log2(c.art[which] * 2.0 * c.size.x / c.out.x), 0.0);
    if which == 0 {
        // A shutter is open for a while, and the label turns in that time.
        let times = select(5, 1, c.art.w == 0.0);
        var sum = vec3f(0);
        for (var i = 0; i < times; i++) {
            let turn = c.spin.x + c.art.w * ((f32(i) + 0.5) / f32(times) - 0.5);
            let cs = cos(turn);
            let sn = sin(turn);
            let turned = vec2f(d.x * cs - d.y * sn, d.x * sn + d.y * cs);
            sum += textureSampleLevel(label_tex, smp, turned + 0.5, lod).rgb;
        }
        return sum / f32(times);
    } else if which == 1 {
        return textureSampleLevel(sleeve_tex, smp, d + 0.5, lod).rgb;
    }
    return textureSampleLevel(last_tex, smp, d + 0.5, lod).rgb;
}

// The album art seen at `at`, a place in the bake, by the light on it.
fn covers(at: vec2f) -> vec3f {
    let p = at - c.covers.xy;
    if any(p < vec2f(0)) || any(p >= c.covers.zw) { return vec3f(0); }
    let light = textureSampleLevel(art_tex, smp, p / c.covers.zw, 0.0).rgb;
    if all(light <= vec3f(0)) { return light; }
    // Where on a cover this is, from the four pixels of the bake round it.
    // Half way from one cover to another is no place on either, so where two
    // meet only the one there is most of has a say.
    let hi = vec2i(c.covers.zw) - 1;
    let low = floor(p - 0.5);
    let f = p - 0.5 - low;
    var near: array<vec4f, 4>;
    var most = 0.0;
    var which = 0;
    for (var i = 0; i < 4; i++) {
        let o = vec2i(i & 1, i >> 1u);
        let share = select(1.0 - f, f, o == vec2i(1));
        near[i] = textureLoad(uv_tex, clamp(vec2i(low) + o, vec2i(0), hi), 0) * share.x * share.y;
        if near[i].w > most {
            most = near[i].w;
            which = cover(near[i]);
        }
    }
    if most < 1e-5 { return vec3f(0); }
    var u = vec4f(0);
    for (var i = 0; i < 4; i++) {
        if near[i].w > 0.0 && cover(near[i]) == which { u += near[i]; }
    }
    return light * art_colour(which, u.xy / u.w, -16.0 * fract(u.z / u.w));
}

// MARK: Cleaning a bake
//
// These run when a pass lands, not when a frame is drawn. `Gpu::resolve`
// says what each is for; here `c.size.zw` is how far a neighbour may differ
// and how far apart neighbours are, `c.rect` is the lens (tangent of half
// the field of view, then where this target sits in the frame), `c.art.xy`
// is the size of the whole frame and `c.art.z` the distance in focus, which
// is what the guide counts distance from.

fn lum(v: vec3f) -> f32 { return dot(v, vec3f(0.2126, 0.7152, 0.0722)); }

// What the first surface in each pixel was: which way it faces and how far
// off it is, from the tracer, and which piece of album art it belongs to.
@fragment
fn fs_guide(in: VsOut) -> @location(0) vec4f {
    let px = vec2i(floor(in.pos.xy));
    let u = textureLoad(uv_tex, px, 0);
    var key = 0.0;
    if u.w > 1e-4 { key = u.w + 2.0 + 2.0 * round(textureLoad(art_tex, px, 0).a / u.w); }
    return vec4f(textureLoad(sleeve_tex, px, 0).xyz, key);
}

// Where album art goes, as `covers` reads it: how far along and down from
// the middle of the cover, which cover, and how much of the pixel it fills.
// The fraction after the cover's number is how much of the cover the pixel
// takes in, as a power of two: from none of it at 1 to all of it at 0.
@fragment
fn fs_where(in: VsOut) -> @location(0) vec4f {
    let px = vec2i(floor(in.pos.xy));
    let u = textureLoad(uv_tex, px, 0);
    if u.w < 1e-4 { return vec4f(0); }
    let which = round(textureLoad(art_tex, px, 0).a / u.w);
    let wide = clamp(log2(max(u.z / u.w / 256.0, 1e-9)) / -32.0, 0.03, 0.97);
    return vec4f(u.xy, (which + wide) * u.w, u.w);
}

// A pixel far brighter than every one of its neighbours is a stray spark,
// not a surface: bounced light has nothing in it that small.
@fragment
fn fs_spark(in: VsOut) -> @location(0) vec4f {
    let px = vec2i(floor(in.pos.xy));
    let hi = vec2i(textureDimensions(bloom_tex)) - 1;
    let v = textureLoad(bloom_tex, px, 0).rgb;
    var most = 0.0;
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            if x == 0 && y == 0 { continue; }
            let q = textureLoad(bloom_tex, clamp(px + vec2i(x, y), vec2i(0), hi), 0).rgb;
            most = max(most, max(q.r, max(q.g, q.b)));
        }
    }
    let own = max(v.r, max(v.g, v.b));
    // Some pixel is always the brightest of its nine. Only one well clear
    // of the rest is trimmed, or every bake would come out a little dark.
    return vec4f(v * min(1.0, (2.5 * most + 1e-4) / max(own, 1e-8)), 1.0);
}

// Where a pixel's surface is, in the camera's own frame: across, up, away.
fn place(px: vec2i, g: vec4f) -> vec3f {
    let q = (vec2f(px) + c.rect.zw + 0.5) / c.art.xy * 2.0 - 1.0;
    return normalize(vec3f(q.x * c.rect.x, -q.y * c.rect.y, 1.0)) * (g.z + c.art.z);
}

fn facing(g: vec4f) -> vec3f {
    return normalize(vec3f(g.xy, -sqrt(max(1.0 - dot(g.xy, g.xy), 0.0)) - 1e-4));
}

// One round of the wide filter over `bloom_tex`, guided by `sleeve_tex`.
// Each round looks twice as far as the last and forgives half as much, so
// the picture is smoothed at every scale and blurred at none: a neighbour
// counts only if it lies on the same surface, faces the same way and is
// lit about as brightly. The fourth channel is how much a pixel is to be
// believed; one with nothing to say takes what its neighbours agree on.
@fragment
fn fs_atrous(in: VsOut) -> @location(0) vec4f {
    let px = vec2i(floor(in.pos.xy));
    let dim = vec2i(textureDimensions(bloom_tex));
    let stride = i32(c.size.w);
    let own = textureLoad(bloom_tex, px, 0);
    let g = textureLoad(sleeve_tex, px, 0);
    let n = facing(g);
    let p = place(px, g);
    let l = lum(own.rgb);
    // A surface seen edge on runs away quickly; allow for it.
    let slack = (g.z + c.art.z) * (0.004 + 0.012 * (1.0 - abs(n.z))) * f32(stride) + 1e-4;
    var sum = vec4f(own.rgb, 1.0) * own.a;
    for (var y = -2; y <= 2; y++) {
        for (var x = -2; x <= 2; x++) {
            if x == 0 && y == 0 { continue; }
            let q = px + vec2i(x, y) * stride;
            if any(q < vec2i(0)) || any(q >= dim) { continue; }
            let gq = textureLoad(sleeve_tex, q, 0);
            let v = textureLoad(bloom_tex, q, 0);
            let kernel = (1.0 - abs(f32(x)) * 0.3) * (1.0 - abs(f32(y)) * 0.3);
            let turn = pow(max(dot(n, facing(gq)), 0.0), 32.0);
            let step = exp(-abs(dot(n, place(q, gq) - p)) / slack);
            let same = exp(-abs(gq.w - g.w) * 12.0);
            let lq = lum(v.rgb);
            let lit = exp(-abs(lq - l) / (c.size.z * (max(l, lq) + 0.002)));
            let w = kernel * turn * step * same * select(1.0, lit, own.a > 0.0) * v.a;
            sum += vec4f(v.rgb, 1.0) * w;
        }
    }
    // The kernel adds up to 10.24, so this is their average say.
    return vec4f(sum.rgb / max(sum.w, 1e-9), max(own.a, sum.w / 10.24));
}

// The light that must stay sharp is speckled too, though far less. Each
// pixel borrows from the neighbours that agree with it: wide and forgiving
// at first, tighter with every pass, and a spark that agrees with nobody
// is simply outvoted.
fn clean(px: vec2i, u: vec4f) -> vec3f {
    let hi = vec2i(textureDimensions(base_tex)) - 1;
    let stride = i32(c.size.w);
    var mb = vec3f(0);
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            mb += textureLoad(base_tex, clamp(px + vec2i(x, y) * stride, vec2i(0), hi), 0).rgb;
        }
    }
    mb /= 9.0;
    let tb = c.size.z * (dot(mb, vec3f(0.33)) + 0.004);
    var sb = vec4f(0);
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
        }
    }
    return select(mb, sb.rgb / sb.w, sb.w > 1e-3);
}

// Put the picture back together: the sharp light, and the bounced light
// with the colour of the surface it fell on.
@fragment
fn fs_fold(in: VsOut) -> @location(0) vec4f {
    let px = vec2i(floor(in.pos.xy));
    var sharp = clean(px, textureLoad(uv_tex, px, 0));
    // A lone pixel twice as bright as anything beside it is a spark. A
    // real glint is softened by the lens and reaches its neighbours.
    let hi = vec2i(textureDimensions(base_tex)) - 1;
    var most = 0.0;
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            if x == 0 && y == 0 { continue; }
            let q = textureLoad(base_tex, clamp(px + vec2i(x, y), vec2i(0), hi), 0).rgb;
            most = max(most, max(q.r, max(q.g, q.b)));
        }
    }
    let own = max(sharp.r, max(sharp.g, sharp.b));
    sharp *= min(1.0, (2.0 * most + 0.01) / max(own, 1e-8));
    let glow = textureLoad(bloom_tex, px, 0).rgb;
    let tone = textureLoad(label_tex, px, 0).rgb;
    return vec4f(sharp + glow * tone, 1.0);
}

// MARK: Making a key of the arm

// The arm's light, less how much of the pixel the arm fills.
@fragment
fn fs_loose(in: VsOut) -> @location(0) vec4f {
    let v = textureLoad(base_tex, vec2i(floor(in.pos.xy)), 0);
    return vec4f(v.rgb / max(v.a, 1e-4), v.a);
}

// Carry it outward, from where there is some to where there is none.
@fragment
fn fs_spread(in: VsOut) -> @location(0) vec4f {
    let px = vec2i(floor(in.pos.xy));
    let own = textureLoad(base_tex, px, 0);
    if own.a > 0.6 { return own; }
    let dim = vec2i(textureDimensions(base_tex));
    var sum = vec4f(own.rgb, 1.0) * own.a;
    for (var y = -2; y <= 2; y++) {
        for (var x = -2; x <= 2; x++) {
            let q = px + vec2i(x, y) * i32(c.size.w);
            if any(q < vec2i(0)) || any(q >= dim) { continue; }
            let v = textureLoad(base_tex, q, 0);
            sum += vec4f(v.rgb, 1.0) * v.a * exp(-f32(x * x + y * y) * 0.4);
        }
    }
    if sum.w <= 0.0 { return vec4f(0); }
    return vec4f(sum.rgb / sum.w, min(sum.w, 0.6));
}

// What the arm does to the light: how much there is with it there, over how
// much with it gone. The more light there was to judge by, the more weight.
@fragment
fn fs_ratio(in: VsOut) -> @location(0) vec4f {
    let px = vec2i(floor(in.pos.xy));
    let there = textureLoad(base_tex, px, 0).rgb;
    let gone = textureLoad(art_tex, px, 0).rgb;
    let l = lum(gone);
    // A colour there is hardly any of says little about shade.
    let some = l * 0.03 + 1e-6;
    return vec4f(min((there + some) / (gone + some), vec3f(8.0)), l);
}

// Shade that is lighter or darker than everything beside it is a stray path
// and not a shadow, however thin: a shadow has neighbours along its length.
@fragment
fn fs_even(in: VsOut) -> @location(0) vec4f {
    let px = vec2i(floor(in.pos.xy));
    let dim = vec2i(textureDimensions(base_tex));
    let own = textureLoad(base_tex, px, 0);
    var lo = vec3f(1e6);
    var hi = vec3f(0);
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            let q = px + vec2i(x, y);
            if (x == 0 && y == 0) || any(q < vec2i(0)) || any(q >= dim) { continue; }
            let v = textureLoad(base_tex, q, 0);
            if v.a <= 0.0 { continue; }
            lo = min(lo, v.rgb);
            hi = max(hi, v.rgb);
        }
    }
    if own.a <= 0.0 || lo.x > hi.x { return own; }
    return vec4f(clamp(own.rgb, lo, hi), own.a);
}

// MARK: A frame

// The light at `at`, a place in the bake, with the record turned to where it
// is now.
//
// A pressing is never quite flat and never quite the same all the way round.
// Its grooves are too fine to see go by, but the light on them sways a
// little with every turn, and that is how one can tell from across a room
// that a record is going round.
fn turning(at: vec2f) -> vec3f {
    let still = textureSampleLevel(base_tex, smp, at / c.size.xy, 0.0).rgb;
    let r = at - c.rect.xy;
    if any(r < vec2f(0)) || any(r >= c.rect.zw) { return still; }
    let q = at / c.size.xy * 2.0 - 1.0;
    let way = normalize(c.lens[3].xyz + c.lens[1].xyz * q.x * c.lens[1].w - c.lens[2].xyz * q.y * c.lens[2].w);
    let far = textureLoad(ground_tex, vec2i(floor(r)), 0).x + c.lens[3].w;
    let p = c.lens[0].xyz + way * far - c.record.xyz;
    let out = length(p.xz) / c.record.w;
    // The grooves only: not the label, the rim, or anything stood on top.
    let on = smoothstep(0.40, 0.44, out) * (1.0 - smoothstep(0.93, 0.965, out)) * (1.0 - smoothstep(0.001, 0.003, abs(p.y)));
    if on <= 0.0 { return still; }
    // Where on the record this is, wherever the record has got to.
    let here = atan2(p.z, p.x) + c.spin.x;
    let sway = (sin(here + 0.6) * 0.6 + sin(here * 2.0 + out * 4.5) * 0.4) * 0.016 * on;
    let cs = cos(sway);
    let sn = sin(sway);
    let d = vec3f(p.x * cs - p.z * sn, p.y, p.x * sn + p.z * cs) + c.record.xyz - c.lens[0].xyz;
    let there = vec2f(dot(d, c.lens[1].xyz) / c.lens[1].w, -dot(d, c.lens[2].xyz) / c.lens[2].w) / dot(d, c.lens[3].xyz);
    let light = textureSampleLevel(base_tex, smp, there * 0.5 + 0.5, 0.0).rgb;
    // Loud passages scatter more light than quiet ones, in long swirls.
    let music = sin(here * 7.0 - out * 41.0) * 0.5 + sin(here * 11.0 + out * 67.0 + 1.3) * 0.3 + sin(here * 17.0 - out * 23.0 + 4.0) * 0.2;
    return light * (1.0 + 0.07 * music * on);
}

@fragment
fn fs(in: VsOut) -> @location(0) vec4f {
    let px = floor(in.pos.xy) + c.out.zw;
    let uv = (px + 0.5) / c.out.xy;
    let at = uv * c.size.xy;
    var hdr = turning(at) + covers(at);

    // The tonearm: first what it does to the light round it, then the arm.
    let r = at - c.rect.xy;
    if all(r >= vec2f(0)) && all(r < c.rect.zw) {
        hdr *= textureSampleLevel(shade_tex, smp, r / c.rect.zw, 0.0).rgb;
    }
    let q = at - c.arm.xy;
    if all(q >= vec2f(0)) && all(q < c.arm.zw) {
        let arm = textureSampleLevel(arm_tex, smp, q / c.arm.zw, 0.0);
        hdr = hdr * (1.0 - arm.a) + arm.rgb;
    }

    hdr += textureSampleLevel(bloom_tex, smp, uv, 0.0).rgb * c.look.z;
    hdr *= c.tint.rgb * c.spin.y;

    // Lenses darken toward the corners. Only a little, or it becomes a filter.
    let d = (uv - 0.5) * vec2f(1.0, c.out.y / c.out.x) * 2.0;
    hdr *= 1.0 / pow(1.0 + dot(d, d) * c.spin.w, 2.0);

    var col = agx(hdr);
    // Grain sits in the mid-tones and leaves the highlights clean. It keeps
    // still, so that only what moves in the room has to be drawn again.
    let n = hash(px) + hash(px * 1.37 + 71.3) - 1.0;
    let luma = lum(col);
    col += n * c.spin.z * (0.35 + 0.65 * sqrt(clamp(luma, 0.0, 1.0))) * (1.0 - luma * 0.6);
    // One picture gives way to the next.
    if c.look.w < 1.0 { col = mix(textureSampleLevel(before_tex, smp, uv, 0.0).rgb, col, c.look.w); }
    return vec4f(max(col, vec3f(0)), 1.0);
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
            sum += textureLoad(base_tex, p, 0).rgb;
            // A cover is about half as bright as the paper it is printed on.
            let q = p - vec2i(c.covers.xy);
            if all(q >= vec2i(0)) && all(q < vec2i(c.covers.zw)) { sum += textureLoad(art_tex, q, 0).rgb * 0.5; }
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
