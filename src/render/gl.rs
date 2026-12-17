//! The OpenGL 3.3 backend: when Vulkan can't start, or the settings ask for it (`graphics`).

use std::collections::HashMap;

use glow::HasContext;

use super::{Frame, QW};
use crate::fonts::ATLAS;

const VS: &str = r#"#version 330 core
#define CORNER gl_VertexID
layout(location = 0) in vec2 mid;
layout(location = 1) in vec2 reach;
layout(location = 2) in vec2 half_size;
layout(location = 3) in float radius;
layout(location = 4) in float kind;
layout(location = 5) in float angle;
layout(location = 6) in vec4 uv;
layout(location = 7) in vec4 col_l;
layout(location = 8) in vec4 col_r;
uniform vec2 screen;
out vec2 v_uv; out vec4 v_col; out vec2 v_local; flat out vec2 v_half; flat out float v_radius; flat out float v_kind;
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
"#;

const FS: &str = r#"#version 330 core
in vec2 v_uv; in vec4 v_col; in vec2 v_local; flat in vec2 v_half; flat in float v_radius; flat in float v_kind;
uniform sampler2D atlas;
uniform sampler2D pics;
out vec4 frag;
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
"#;

pub(super) struct Gl {
    gl: glow::Context,
    prog: glow::Program,
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    tex: glow::Texture,
    u_screen: Option<glow::UniformLocation>,
    pics: HashMap<u64, glow::Texture>,
    /// Drawing offscreen (snapshots): its size.
    offscreen: Option<(u32, u32)>,
}

impl Gl {
    pub(super) fn new(gl: glow::Context) -> Gl {
        // SAFETY: GL calls on the context that is current on this thread (the main thread); the objects are this renderer's own.
        unsafe {
            let prog = link(&gl, VS, FS);
            let vao = gl.create_vertex_array().expect("vao");
            let vbo = gl.create_buffer().expect("vbo");
            gl.bind_vertex_array(Some(vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            for (loc, _, _, _, _) in ATTRS {
                gl.enable_vertex_attrib_array(loc);
                // A quad's words go to all six of its vertices.
                gl.vertex_attrib_divisor(loc, 1);
            }
            point(&gl, 0);
            let tex = gl.create_texture().expect("texture");
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::R8 as i32, ATLAS as i32, ATLAS as i32, 0, glow::RED, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(None));
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::NEAREST as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::NEAREST as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            let u_screen = gl.get_uniform_location(prog, "screen");
            gl.use_program(Some(prog));
            gl.uniform_1_i32(gl.get_uniform_location(prog, "atlas").as_ref(), 0);
            gl.uniform_1_i32(gl.get_uniform_location(prog, "pics").as_ref(), 1);
            Gl { gl, prog, vao, vbo, tex, u_screen, pics: HashMap::new(), offscreen: None }
        }
    }

    /// Upload a picture (premultiplied RGBA, `w`×`h`; checked by the caller) as `key`.
    pub(super) fn add_pic(&mut self, key: u64, w: u32, h: u32, px: &[u8]) -> bool {
        let gl = &self.gl;
        // SAFETY: GL calls on the context that is current on this thread (the main thread); the texture is this renderer's own, and `px` holds w×h RGBA pixels (checked by the caller).
        let tex = unsafe {
            let Ok(tex) = gl.create_texture() else { return false };
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, w as i32, h as i32, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(px)));
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
            gl.active_texture(glow::TEXTURE0);
            tex
        };
        if let Some(old) = self.pics.insert(key, tex) {
            // SAFETY: as above; the texture replaced is this renderer's and no longer drawn.
            unsafe { self.gl.delete_texture(old) };
        }
        true
    }

    pub(super) fn drop_pic(&mut self, key: u64) {
        if let Some(tex) = self.pics.remove(&key) {
            // SAFETY: GL call on the context current on this thread; the texture is ours and no longer drawn.
            unsafe { self.gl.delete_texture(tex) };
        }
    }

    /// Upload what changed in the atlas and draw the frame, cleared to transparent.
    pub(super) fn draw(&mut self, f: &Frame) {
        let gl = &self.gl;
        let (w, h) = f.size;
        // SAFETY: GL calls on the context that is current on this thread (the main thread); the objects are this renderer's own.
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(self.tex));
            if let Some((y0, y1)) = f.dirty {
                let rows = &f.atlas[y0 * ATLAS..y1 * ATLAS];
                gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, y0 as i32, ATLAS as i32, (y1 - y0) as i32, glow::RED, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(rows)));
            }
            gl.viewport(0, 0, w as i32, h as i32);
            gl.clear_color(0.0, 0.0, 0.0, 0.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
            gl.enable(glow::BLEND);
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            gl.use_program(Some(self.prog));
            gl.uniform_2_f32(self.u_screen.as_ref(), w as f32, h as f32);
            gl.bind_vertex_array(Some(self.vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytemuck::cast_slice(f.v), glow::STREAM_DRAW);
            // In runs, each with its clip (a scissor box; GL's y runs up) and picture.
            for &(from, to, clip, pic) in &f.runs {
                match clip {
                    Some([x0, y0, x1, y1]) => {
                        gl.enable(glow::SCISSOR_TEST);
                        gl.scissor(x0, h as i32 - y1, x1 - x0, y1 - y0);
                    }
                    None => gl.disable(glow::SCISSOR_TEST),
                }
                // (No picture of its own: the emoji atlas, for its emoji.)
                if let Some(tex) = self.pics.get(&pic.unwrap_or(super::EMOJI)) {
                    gl.active_texture(glow::TEXTURE1);
                    gl.bind_texture(glow::TEXTURE_2D, Some(*tex));
                    gl.active_texture(glow::TEXTURE0);
                }
                // (OpenGL 3.3 has no first instance to start at: the quads are pointed at from there.)
                point(gl, (from * QW * 4) as i32);
                gl.draw_arrays_instanced(glow::TRIANGLES, 0, 6, (to - from) as i32);
            }
            gl.disable(glow::SCISSOR_TEST);
        }
    }

    /// The last frame's pixels, RGBA top row first (for --snapshot).
    pub(super) fn read_pixels(&self, (w, h): (u32, u32)) -> Vec<u8> {
        let mut px = vec![0u8; (w * h * 4) as usize];
        // SAFETY: GL calls on the context that is current on this thread (the main thread); the objects are this renderer's own. px holds w×h×4 bytes, as RGBA bytes need.
        unsafe {
            self.gl.read_pixels(0, 0, w as i32, h as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut px)));
        }
        let row = (w * 4) as usize;
        let mut flipped = Vec::with_capacity(px.len());
        for y in (0..h as usize).rev() {
            flipped.extend_from_slice(&px[y * row..(y + 1) * row]);
        }
        flipped
    }

    /// Render into an offscreen framebuffer of `w`×`h` from now on (headless snapshots).
    pub(super) fn offscreen(&mut self, w: u32, h: u32) {
        if self.offscreen == Some((w, h)) {
            return;
        }
        self.offscreen = Some((w, h));
        // SAFETY: GL calls on the context that is current on this thread (the main thread); the objects are this renderer's own.
        unsafe {
            let gl = &self.gl;
            let fbo = gl.create_framebuffer().expect("fbo");
            let rb = gl.create_renderbuffer().expect("renderbuffer");
            gl.bind_renderbuffer(glow::RENDERBUFFER, Some(rb));
            gl.renderbuffer_storage(glow::RENDERBUFFER, glow::RGBA8, w as i32, h as i32);
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_renderbuffer(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::RENDERBUFFER, Some(rb));
        }
    }
}

/// A quad's words as the shader takes them: (location, values, type, scaled to 0..1, byte offset).
const ATTRS: [(u32, i32, u32, bool, i32); 9] = [
    (0, 2, glow::FLOAT, false, 0),
    (1, 2, glow::FLOAT, false, 8),
    (2, 2, glow::FLOAT, false, 16),
    (3, 1, glow::FLOAT, false, 24),
    (4, 1, glow::FLOAT, false, 28),
    (5, 1, glow::FLOAT, false, 32),
    (6, 4, glow::UNSIGNED_SHORT, true, 36),
    (7, 4, glow::UNSIGNED_BYTE, true, 44),
    (8, 4, glow::UNSIGNED_BYTE, true, 48),
];

/// Point the shader's inputs at the quads from byte `base` of the bound buffer on.
///
/// # Safety
/// GL is current on this thread, with the renderer's vertex array and buffer bound.
unsafe fn point(gl: &glow::Context, base: i32) {
    for (loc, n, ty, norm, off) in ATTRS {
        // SAFETY: the caller's: GL is current here, our vertex array and buffer bound.
        unsafe { gl.vertex_attrib_pointer_f32(loc, n, ty, norm, (QW * 4) as i32, base + off) };
    }
}

unsafe fn link(gl: &glow::Context, vs: &str, fs: &str) -> glow::Program {
    // SAFETY: the caller's: GL is current on this thread.
    unsafe {
        let prog = gl.create_program().expect("program");
        let mut shaders = Vec::new();
        for (kind, src) in [(glow::VERTEX_SHADER, vs), (glow::FRAGMENT_SHADER, fs)] {
            let s = gl.create_shader(kind).expect("shader");
            gl.shader_source(s, src);
            gl.compile_shader(s);
            assert!(gl.get_shader_compile_status(s), "shader: {}", gl.get_shader_info_log(s));
            gl.attach_shader(prog, s);
            shaders.push(s);
        }
        gl.link_program(prog);
        assert!(gl.get_program_link_status(prog), "link: {}", gl.get_program_info_log(prog));
        for s in shaders {
            gl.detach_shader(prog, s);
            gl.delete_shader(s);
        }
        prog
    }
}

#[cfg(test)]
pub(super) const SHADERS: [&str; 2] = [VS, FS];
