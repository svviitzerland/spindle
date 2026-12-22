// Finding hits without any help: a bounding volume hierarchy, built by
// `bvh.rs`, walked here a node at a time. Joined to `pt.wgsl` on a GPU that
// has no hardware for it.

struct Node { lo: vec3f, first: u32, hi: vec3f, count: u32 }

@group(0) @binding(1) var<storage, read> nodes: array<Node>;

fn box_t(n: Node, ro: vec3f, inv: vec3f, tmax: f32) -> f32 {
    let a = (n.lo - ro) * inv;
    let b = (n.hi - ro) * inv;
    let lo = min(a, b);
    let hi = max(a, b);
    let near = max(max(lo.x, lo.y), max(lo.z, 0.0));
    let far = min(min(hi.x, hi.y), min(hi.z, tmax));
    return select(1e30, near, near <= far);
}

// Walks one tree. With `any` set it stops at the first thing in the way,
// which is all a shadow ray needs to know.
fn walk(root: u32, ro: vec3f, rd: vec3f, any: bool, h: ptr<function, Hit>) -> bool {
    let inv = 1.0 / rd;
    var stack: array<u32, 28>;
    var sp = 0;
    var node = root;
    var found = false;
    if box_t(nodes[root], ro, inv, (*h).t) >= 1e30 { return false; }
    loop {
        let n = nodes[node];
        if n.count > 0u {
            for (var i = n.first; i < n.first + n.count; i++) {
                let tr = tris[i];
                let pv = cross(rd, tr.e2);
                let det = dot(tr.e1, pv);
                if abs(det) < 1e-12 { continue; }
                let idet = 1.0 / det;
                let tv = ro - tr.p0;
                let u = dot(tv, pv) * idet;
                if u < 0.0 || u > 1.0 { continue; }
                let qv = cross(tv, tr.e1);
                let v = dot(rd, qv) * idet;
                if v < 0.0 || u + v > 1.0 { continue; }
                let t = dot(tr.e2, qv) * idet;
                if t > EPS && t < (*h).t {
                    // Thin cloth and paper tint a shadow rather than cast one.
                    if any && tr.a > 0.5 {
                        shadow_tint *= mats[tr.mat].p.xyz;
                        continue;
                    }
                    (*h).t = t; (*h).tri = i; (*h).u = u; (*h).v = v;
                    found = true;
                    if any { return true; }
                }
            }
            if sp == 0 { break; }
            sp--;
            node = stack[sp];
            continue;
        }
        let tl = box_t(nodes[n.first], ro, inv, (*h).t);
        let tr2 = box_t(nodes[n.first + 1u], ro, inv, (*h).t);
        if tl < 1e30 && tr2 < 1e30 {
            if tl < tr2 { stack[sp] = n.first + 1u; node = n.first; }
            else { stack[sp] = n.first; node = n.first + 1u; }
            sp++;
        } else if tl < 1e30 {
            node = n.first;
        } else if tr2 < 1e30 {
            node = n.first + 1u;
        } else {
            if sp == 0 { break; }
            sp--;
            node = stack[sp];
        }
    }
    return found;
}

// The first thing a ray runs into, of the room, the tonearm or both.
//
// There is one of these and it is told what to look for, rather than one
// for each: `walk` is written out in full wherever it is called, and Metal's
// compiler has been seen to give up on a shader with a dozen of them.
fn trace(ro: vec3f, rd: vec3f, room: bool, arm: bool) -> Hit {
    var h = Hit(1e9, 0u, 0.0, 0.0, false);
    if room { walk(0u, ro, rd, false, &h); }
    if arm {
        let aro = (g.arm_inv * vec4f(ro, 1.0)).xyz;
        let ard = (g.arm_inv * vec4f(rd, 0.0)).xyz;
        h.arm = walk(g.counts.w, aro, ard, false, &h);
        arm_met = arm_met || h.arm;
    }
    return h;
}

fn blocked(ro: vec3f, rd: vec3f, tmax: f32) -> bool {
    shadow_tint = vec3f(1.0);
    var h = Hit(tmax, 0u, 0.0, 0.0, false);
    if walk(0u, ro, rd, true, &h) { return true; }
    if !arm_there { return false; }
    // Asked about last, so that it counts as met only if it alone was in
    // the way.
    let aro = (g.arm_inv * vec4f(ro, 1.0)).xyz;
    let ard = (g.arm_inv * vec4f(rd, 0.0)).xyz;
    if walk(g.counts.w, aro, ard, true, &h) { arm_met = true; return true; }
    return false;
}
