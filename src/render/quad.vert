// The quad shader for SDL's GPU API (Vulkan). Its body is the OpenGL one's (gl.rs), word for
// word (a test checks); only the bindings differ: SDL takes a vertex shader's uniforms from set 1
// and a fragment shader's samplers from set 2. scripts/shaders.sh compiles it to quad.vert.spv.
//
// A quad is an instance (render.rs' QW); the six vertices of its two triangles are made here.
#version 450
#define CORNER gl_VertexIndex
layout(location = 0) in vec2 mid;
layout(location = 1) in vec2 reach;
layout(location = 2) in vec2 half_size;
layout(location = 3) in float radius;
layout(location = 4) in float kind;
layout(location = 5) in float angle;
layout(location = 6) in vec4 uv;
layout(location = 7) in vec4 col_l;
layout(location = 8) in vec4 col_r;
layout(set = 1, binding = 0) uniform Screen { vec2 screen; };
layout(location = 0) out vec2 v_uv;
layout(location = 1) out vec4 v_col;
layout(location = 2) out vec2 v_local;
layout(location = 3) flat out vec2 v_half;
layout(location = 4) flat out float v_radius;
layout(location = 5) flat out float v_kind;
void main() {
    // Two triangles a quad: its corners 0 1 2, then 0 2 3 (0 top left, then clockwise); which
    // this is, -1 or 1 each way from the middle.
    const int corners[6] = int[6](0, 1, 2, 0, 2, 3);
    int c = corners[CORNER % 6];
    vec2 s = vec2((c == 1 || c == 2) ? 1.0 : -1.0, c >= 2 ? 1.0 : -1.0);
    vec2 l = s * reach;
    float cs = cos(angle);
    float sn = sin(angle);
    vec2 pos = mid + vec2(l.x * cs - l.y * sn, l.x * sn + l.y * cs);
    v_uv = vec2(s.x < 0.0 ? uv.x : uv.z, s.y < 0.0 ? uv.y : uv.w);
    v_col = s.x < 0.0 ? col_l : col_r;
    v_local = l; v_half = half_size; v_radius = radius; v_kind = kind;
    gl_Position = vec4(pos.x / screen.x * 2.0 - 1.0, 1.0 - pos.y / screen.y * 2.0, 0.0, 1.0);
}
