// The quad shader for SDL's GPU API (Vulkan): see quad.vert. scripts/shaders.sh compiles it to
// quad.frag.spv.
#version 450
layout(location = 0) in vec2 v_uv;
layout(location = 1) in vec4 v_col;
layout(location = 2) in vec2 v_local;
layout(location = 3) flat in vec2 v_half;
layout(location = 4) flat in float v_radius;
layout(location = 5) flat in float v_kind;
layout(set = 2, binding = 0) uniform sampler2D atlas;
layout(set = 2, binding = 1) uniform sampler2D pics;
layout(location = 0) out vec4 frag;
void main() {
    float a;
    if (v_kind < -0.5) {
        // A picture (premultiplied), its corners rounded.
        vec2 q = abs(v_local) - v_half + vec2(v_radius);
        float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - v_radius;
        frag = texture(pics, v_uv) * (v_col.a * clamp(0.5 - d, 0.0, 1.0));
        return;
    }
    if (v_kind < 0.5) {
        a = texture(atlas, v_uv).r;
    } else {
        float r = v_radius;
        if ((v_kind > 1.5 && v_kind < 2.5 && v_local.y > 0.0) || (v_kind > 2.5 && v_kind < 3.5 && v_local.y < 0.0)) r = 0.0;
        vec2 q = abs(v_local) - v_half + vec2(r);
        float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
        a = clamp(0.5 - d, 0.0, 1.0);
        // 4 + w: only the outline, w pixels wide.
        if (v_kind > 3.5) a *= clamp(0.5 + d + (v_kind - 4.0), 0.0, 1.0);
    }
    frag = v_col * a;
}
