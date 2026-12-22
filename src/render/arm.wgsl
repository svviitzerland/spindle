// The tonearm, drawn wherever it happens to be.
//
// It has been traced properly in a few places, the keys. Anywhere else, each
// point of it is asked where it was in the two keys nearest, and takes its
// light from the pictures made there: `fs_arm`. What the arm does to the
// room round it is carried along in the same way: `fs_carry`. Nothing is
// guessed at but the way from one key to the next.

struct Arm {
    cam_pos: vec4f,             // w: lens radius
    cam_right: vec4f,           // w: tan(half horizontal fov)
    cam_up: vec4f,              // w: tan(half vertical fov)
    cam_fwd: vec4f,             // w: distance to the plane in focus
    size: vec4f,                // the whole picture, in pixels
    now: mat4x4f,               // from the arm's own space to the room
    back: mat4x4f,              // and from the room to the arm's own space
    key: array<mat4x4f, 2>,     // the first of those, as it was in each key
    frame: vec4f,               // the part of the picture the arm is in now
    own: array<vec4f, 2>,       // and was in, in each key
    reach: vec4f,               // the part of it the arm can ever affect
    weight: vec4f,              // how much each key counts for
    light: vec4f,               // what throws the sharpest shadow; w: 0 for a direction, 1 for a place
}

@group(0) @binding(0) var<uniform> a: Arm;
@group(0) @binding(1) var smp: sampler;
@group(0) @binding(2) var ground: texture_2d<f32>;    // how far off, from the plane in focus
@group(0) @binding(3) var own_a: texture_2d<f32>;
@group(0) @binding(4) var own_b: texture_2d<f32>;
@group(0) @binding(5) var shade_a: texture_2d<f32>;
@group(0) @binding(6) var shade_b: texture_2d<f32>;
@group(0) @binding(7) var rough: texture_2d<f32>;

// Where a point in the room lands in the picture, in pixels.
fn pixel(p: vec3f) -> vec2f {
    let d = p - a.cam_pos.xyz;
    let z = dot(d, a.cam_fwd.xyz);
    let q = vec2f(dot(d, a.cam_right.xyz) / a.cam_right.w, -dot(d, a.cam_up.xyz) / a.cam_up.w) / z;
    return (q * 0.5 + 0.5) * a.size.xy;
}

// The way out into the room through a point of the picture.
fn view(px: vec2f) -> vec3f {
    let q = px / a.size.xy * 2.0 - 1.0;
    return normalize(a.cam_fwd.xyz + a.cam_right.xyz * q.x * a.cam_right.w - a.cam_up.xyz * q.y * a.cam_up.w);
}

// MARK: The arm itself

struct Drawn { @builtin(position) pos: vec4f, @location(0) local: vec3f }

@vertex
fn vs_arm(@location(0) local: vec3f) -> Drawn {
    let d = (a.now * vec4f(local, 1.0)).xyz - a.cam_pos.xyz;
    let z = dot(d, a.cam_fwd.xyz);
    // Pixels of the picture, times z, then as a fraction of the frame.
    let x = (dot(d, a.cam_right.xyz) / a.cam_right.w * 0.5 + 0.5 * z) * a.size.x - a.frame.x * z;
    let y = (-dot(d, a.cam_up.xyz) / a.cam_up.w * 0.5 + 0.5 * z) * a.size.y - a.frame.y * z;
    var o: Drawn;
    o.pos = vec4f(x / a.frame.z * 2.0 - z, z - y / a.frame.w * 2.0, (z - 0.05) * 1.01, z);
    o.local = local;
    return o;
}

@fragment
fn fs_arm(in: Drawn) -> @location(0) vec4f {
    let p = (a.now * vec4f(in.local, 1.0)).xyz;
    // Something that stands still may be in front of it.
    let there = textureLoad(ground, vec2i(floor(pixel(p) - a.reach.xy)), 0).x;
    if distance(p, a.cam_pos.xyz) - a.cam_fwd.w > there + 0.0012 { discard; }
    let qa = (pixel((a.key[0] * vec4f(in.local, 1.0)).xyz) - a.own[0].xy) / a.own[0].zw;
    let qb = (pixel((a.key[1] * vec4f(in.local, 1.0)).xyz) - a.own[1].xy) / a.own[1].zw;
    let light = textureSampleLevel(own_a, smp, qa, 0.0).rgb * a.weight.x + textureSampleLevel(own_b, smp, qb, 0.0).rgb * a.weight.y;
    return vec4f(light, 1.0);
}

struct VsOut { @builtin(position) pos: vec4f }

@vertex
fn vs(@builtin(vertex_index) i: u32) -> VsOut {
    var o: VsOut;
    o.pos = vec4f(vec2f(f32((i << 1u) & 2u), f32(i & 2u)) * 2.0 - 1.0, 0.0, 1.0);
    return o;
}

// The arm is drawn at twice the size with edges like a paper cutout's. This
// brings it down to size through the same soft pixel the tracer uses, and
// out of focus by as much as the lens would put it.
@fragment
fn fs_soften(in: VsOut) -> @location(0) vec4f {
    let px = floor(in.pos.xy) + 0.5;
    let way = view(px + a.frame.xy);
    // How far off the arm is here, near enough: where the tube lies.
    let start = (a.back * vec4f(a.cam_pos.xyz, 1.0)).xyz;
    let along = (a.back * vec4f(way, 0.0)).xyz;
    let t = clamp(-start.y / min(along.y, -1e-4), 0.3, 4.0);
    let focus = a.cam_fwd.w / dot(way, a.cam_fwd.xyz);
    let blur = a.cam_pos.w * abs(t - focus) / (focus * t) / a.cam_right.w * 0.5 * a.size.x;
    let reach = 0.85 + blur;
    let dim = vec2f(textureDimensions(rough));
    var sum = vec4f(0);
    var total = 0.0;
    for (var i = 0; i < 24; i++) {
        // Points spread evenly over a disc, as seeds are in a sunflower.
        let r = sqrt((f32(i) + 0.5) / 24.0);
        let turn = f32(i) * 2.399963;
        let w = 1.0 - 0.6 * r;
        sum += textureSampleLevel(rough, smp, (px + vec2f(cos(turn), sin(turn)) * r * reach) * 2.0 / dim, 0.0) * w;
        total += w;
    }
    return sum / total;
}

// MARK: What it does to the room

fn shade_at(which: i32, px: vec2f) -> vec3f {
    let q = (px - a.reach.xy) / a.reach.zw;
    if which == 0 { return textureSampleLevel(shade_a, smp, q, 0.0).rgb; }
    return textureSampleLevel(shade_b, smp, q, 0.0).rgb;
}

// The surface seen through a point of the picture, by its place in the room.
fn ground_at(px: vec2f) -> vec3f {
    let far = textureLoad(ground, vec2i(floor(px - a.reach.xy)), 0).x + a.cam_fwd.w;
    return a.cam_pos.xyz + view(px) * far;
}

// Light that would have come to `p` from the way `d` is held up by whatever
// part of the arm is in line with it. That same part was somewhere else in a
// key, and what it held up then fell on another point of the same level.
// The fourth number is how far that is to be believed.
fn carried(which: i32, p: vec3f, d: vec3f) -> vec4f {
    let start = (a.back * vec4f(p, 1.0)).xyz;
    let along = (a.back * vec4f(d, 0.0)).xyz;
    var t = 0.0;
    if along.y > 0.02 { t = clamp(-start.y / along.y, 0.0, 0.5); }
    let then = (a.key[which] * vec4f(start + along * t, 1.0)).xyz;
    let fell = then - d * ((then.y - p.y) / max(d.y, 0.02));
    let there = pixel(fell);
    // Walls and corners are not level, and there the point may turn out to
    // be on something else entirely.
    return vec4f(shade_at(which, there), 1.0 - smoothstep(0.003, 0.009, distance(ground_at(there), fell)));
}

@fragment
fn fs_carry(in: VsOut) -> @location(0) vec4f {
    let at = floor(in.pos.xy);
    let px = at + a.reach.xy + 0.5;
    let p = ground_at(px);
    var d = a.light.xyz;
    if a.light.w > 0.5 { d = normalize(a.light.xyz - p); }
    // A key with nothing to say about this point leaves it to the other. If
    // neither has, what was at `p` stays at `p`.
    let one = carried(0, p, d);
    var sum = vec4f(one.rgb, 1.0) * one.a * a.weight.x;
    var stay = shade_at(0, px) * a.weight.x;
    if a.weight.y > 0.0 {
        let two = carried(1, p, d);
        sum += vec4f(two.rgb, 1.0) * two.a * a.weight.y;
        stay += shade_at(1, px) * a.weight.y;
    }
    let shade = mix(stay, sum.rgb / max(sum.w, 1e-4), smoothstep(0.0, 0.25, sum.w));
    // Beyond its reach the arm changes nothing, and there must be no seam
    // where that begins, except at an edge of the picture itself.
    let far = 1e6;
    let lo = select(at, vec2f(far), a.reach.xy <= vec2f(0));
    let hi = select(a.reach.zw - at, vec2f(far), a.reach.xy + a.reach.zw >= a.size.xy);
    let inside = smoothstep(0.0, 24.0, min(min(lo.x, lo.y), min(hi.x, hi.y)));
    return vec4f(mix(vec3f(1.0), shade, inside), 1.0);
}
