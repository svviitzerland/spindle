// Finding hits with the GPU's own ray tracing hardware. Joined to `pt.wgsl`
// where there is some; `walk.wgsl` does the same job where there is not.
//
// The scene is in three pieces, each with a bit of its own so that a ray
// can be told which to look at: what stands still, what stands still but
// lets light through, and the tonearm, which is placed by a matrix.

@group(0) @binding(1) var world: acceleration_structure;

const SOLID = 1u;
const SHEER = 2u;
const ARM = 4u;

// The first thing a ray runs into, of the room, the tonearm or both.
fn trace(ro: vec3f, rd: vec3f, room: bool, arm: bool) -> Hit {
    let far = 1e9;
    let look_at = select(0u, SOLID | SHEER, room) | select(0u, ARM, arm);
    var q: ray_query;
    rayQueryInitialize(&q, world, RayDesc(RAY_FLAG_FORCE_OPAQUE, look_at, EPS, far, ro, rd));
    rayQueryProceed(&q);
    let c = rayQueryGetCommittedIntersection(&q);
    if c.kind == RAY_QUERY_INTERSECTION_NONE { return Hit(far, 0u, 0.0, 0.0, false); }
    let on_arm = c.instance_index == 1u;
    arm_met = arm_met || on_arm;
    // Each piece says where its triangles start in the one long list.
    return Hit(c.t, c.instance_custom_data + c.primitive_index, c.barycentrics.x, c.barycentrics.y, on_arm);
}

fn meets(ro: vec3f, rd: vec3f, tmax: f32, look_at: u32) -> bool {
    var q: ray_query;
    rayQueryInitialize(&q, world, RayDesc(RAY_FLAG_FORCE_OPAQUE | RAY_FLAG_TERMINATE_ON_FIRST_HIT, look_at, EPS, tmax, ro, rd));
    rayQueryProceed(&q);
    return rayQueryGetCommittedIntersection(&q).kind != RAY_QUERY_INTERSECTION_NONE;
}

fn blocked(ro: vec3f, rd: vec3f, tmax: f32) -> bool {
    shadow_tint = vec3f(1.0);
    if meets(ro, rd, tmax, SOLID) { return true; }
    // Asked about last, so that it counts as met only if it alone was in
    // the way.
    if arm_there && meets(ro, rd, tmax, ARM) { arm_met = true; return true; }
    // Thin cloth and paper tint a shadow rather than cast one. Nothing is
    // ever settled on here, so the ray is shown every sheet in its way.
    if g.counts.w > 0u {
        var thin: ray_query;
        rayQueryInitialize(&thin, world, RayDesc(RAY_FLAG_FORCE_NO_OPAQUE, SHEER, EPS, tmax, ro, rd));
        while rayQueryProceed(&thin) {
            let c = rayQueryGetCandidateIntersection(&thin);
            shadow_tint *= mats[tris[c.instance_custom_data + c.primitive_index].mat].p.xyz;
        }
    }
    return false;
}
