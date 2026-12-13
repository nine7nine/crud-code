//! The OpenGL 3.3 backend: when Vulkan can't start, or the settings ask for it (`graphics`).

use std::collections::HashMap;

use glow::HasContext;

use super::{Frame, VF};
use crate::fonts::ATLAS;

const VS: &str = r#"#version 330 core
layout(location = 0) in vec2 pos;
layout(location = 1) in vec2 uv;
layout(location = 2) in vec4 col;
layout(location = 3) in vec2 local;
layout(location = 4) in vec2 half_size;
layout(location = 5) in float radius;
layout(location = 6) in float kind;
uniform vec2 screen;
out vec2 v_uv; out vec4 v_col; out vec2 v_local; flat out vec2 v_half; flat out float v_radius; flat out float v_kind;
void main() {
    v_uv = uv; v_col = col; v_local = local; v_half = half_size; v_radius = radius; v_kind = kind;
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
    ebo: glow::Buffer,
    tex: glow::Texture,
    u_screen: Option<glow::UniformLocation>,
    idx_quads: usize,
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
            let ebo = gl.create_buffer().expect("ebo");
            gl.bind_vertex_array(Some(vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(ebo));
            let stride = (VF * 4) as i32;
            let mut off = 0;
            for (loc, n) in [(0u32, 2i32), (1, 2), (2, 4), (3, 2), (4, 2), (5, 1), (6, 1)] {
                gl.enable_vertex_attrib_array(loc);
                gl.vertex_attrib_pointer_f32(loc, n, glow::FLOAT, false, stride, off);
                off += n * 4;
            }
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
            Gl { gl, prog, vao, vbo, ebo, tex, u_screen, idx_quads: 0, pics: HashMap::new(), offscreen: None }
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
            if f.quads > self.idx_quads {
                let idx = super::indices(f.quads);
                gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(self.ebo));
                gl.buffer_data_u8_slice(glow::ELEMENT_ARRAY_BUFFER, bytemuck::cast_slice(&idx), glow::STATIC_DRAW);
                self.idx_quads = idx.len() / 6;
            }
            // In runs, each with its clip (a scissor box; GL's y runs up) and picture.
            for &(from, to, clip, pic) in &f.runs {
                match clip {
                    Some([x0, y0, x1, y1]) => {
                        gl.enable(glow::SCISSOR_TEST);
                        gl.scissor(x0, h as i32 - y1, x1 - x0, y1 - y0);
                    }
                    None => gl.disable(glow::SCISSOR_TEST),
                }
                if let Some(tex) = pic.and_then(|k| self.pics.get(&k)) {
                    gl.active_texture(glow::TEXTURE1);
                    gl.bind_texture(glow::TEXTURE_2D, Some(*tex));
                    gl.active_texture(glow::TEXTURE0);
                }
                gl.draw_elements(glow::TRIANGLES, ((to - from) * 6) as i32, glow::UNSIGNED_INT, (from * 6 * 4) as i32);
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
