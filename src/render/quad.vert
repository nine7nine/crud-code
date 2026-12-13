// The quad shader for SDL's GPU API (Vulkan). Its body is the OpenGL one's (gl.rs), word for
// word (a test checks); only the bindings differ: SDL takes a vertex shader's uniforms from set 1
// and a fragment shader's samplers from set 2. scripts/shaders.sh compiles it to quad.vert.spv.
#version 450
layout(location = 0) in vec2 pos;
layout(location = 1) in vec2 uv;
layout(location = 2) in vec4 col;
layout(location = 3) in vec2 local;
layout(location = 4) in vec2 half_size;
layout(location = 5) in float radius;
layout(location = 6) in float kind;
layout(set = 1, binding = 0) uniform Screen { vec2 screen; };
layout(location = 0) out vec2 v_uv;
layout(location = 1) out vec4 v_col;
layout(location = 2) out vec2 v_local;
layout(location = 3) flat out vec2 v_half;
layout(location = 4) flat out float v_radius;
layout(location = 5) flat out float v_kind;
void main() {
    v_uv = uv; v_col = col; v_local = local; v_half = half_size; v_radius = radius; v_kind = kind;
    gl_Position = vec4(pos.x / screen.x * 2.0 - 1.0, 1.0 - pos.y / screen.y * 2.0, 0.0, 1.0);
}
