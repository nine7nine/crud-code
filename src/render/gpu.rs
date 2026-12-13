//! The backend on SDL's GPU API: Vulkan (the shaders are SPIR-V, which only Vulkan takes).
//!
//! The same quads as OpenGL's, in one command buffer a frame: a copy pass uploads what changed
//! (the vertices, the atlas' new rows, more indices when there are more quads), then one render
//! pass draws them in runs, each with its clip and picture. SDL keeps the GPU's copies apart
//! from what it's still drawing ("cycling"), so a frame never waits for the last to finish.
//!
//! The `sdl3` crate's safe wrappers do most of it. Three things go to SDL directly: mapping a
//! transfer buffer (the wrapper's doesn't check that SDL could), and downloading a texture
//! (snapshots; the wrapper has none).

use std::collections::HashMap;

use sdl3::gpu::{BlendFactor, BlendOp};
use sdl3::gpu::{
    Buffer, BufferBinding, BufferRegion, BufferUsageFlags, ColorTargetBlendState, ColorTargetDescription, ColorTargetInfo, CullMode, Device, FillMode, Filter, GraphicsPipeline,
    GraphicsPipelineTargetInfo, IndexElementSize, LoadOp, PrimitiveType, RasterizerState, Sampler, SamplerAddressMode, SamplerCreateInfo, SamplerMipmapMode, Shader, ShaderFormat, ShaderStage,
    StoreOp, Texture, TextureCreateInfo, TextureFormat, TextureRegion, TextureSamplerBinding, TextureTransferInfo, TextureType, TextureUsage, TransferBuffer, TransferBufferLocation,
    TransferBufferUsage, VertexAttribute, VertexBufferDescription, VertexElementFormat, VertexInputRate, VertexInputState,
};

use super::{Frame, VF};
use crate::fonts::ATLAS;

const VERT: &[u8] = include_bytes!("quad.vert.spv");
const FRAG: &[u8] = include_bytes!("quad.frag.spv");

/// What snapshots draw into: RGBA bytes, as PNGs want them.
const OFFSCREEN: TextureFormat = TextureFormat::R8g8b8a8Unorm;

pub(super) struct Gpu {
    dev: Device,
    /// The window drawn into (none for snapshots, which draw offscreen).
    window: Option<sdl3::video::Window>,
    vert: Shader,
    frag: Shader,
    /// A pipeline for each format drawn into (the window's, the snapshots').
    pipes: Vec<(TextureFormat, GraphicsPipeline)>,
    atlas: Texture<'static>,
    /// Whether the whole atlas has been uploaded once (then only the rows that change).
    atlas_whole: bool,
    nearest: Sampler,
    linear: Sampler,
    /// Bound for pictures in runs without one (the shader samples it only for pictures).
    blank: Texture<'static>,
    /// The vertices, and the transfer buffer they go up through (the same size).
    verts: Option<(Buffer, TransferBuffer)>,
    idx: Option<Buffer>,
    idx_quads: usize,
    pics: HashMap<u64, Texture<'static>>,
    offscreen: Option<Texture<'static>>,
}

/// A GPU device that takes our shaders, or why there isn't one.
pub(super) fn device() -> Result<Device, String> {
    let debug = std::env::var_os("CRUD_GPU_DEBUG").is_some_and(|v| v == "1");
    let dev = Device::new(ShaderFormat::SPIRV, debug).map_err(|e| e.to_string())?;
    Ok(dev)
}

fn err(e: sdl3::Error) -> String {
    e.to_string()
}

impl Gpu {
    /// Draw into `window` with `dev` (None: offscreen, for snapshots).
    pub(super) fn new(dev: Device, window: Option<&sdl3::video::Window>) -> Result<Gpu, String> {
        let dev = match window {
            Some(w) => dev.with_window(w).map_err(err)?,
            None => dev,
        };
        let vert = dev.create_shader().with_code(ShaderFormat::SPIRV, VERT, ShaderStage::Vertex).with_uniform_buffers(1).with_entrypoint(c"main").build().map_err(err)?;
        let frag = dev.create_shader().with_code(ShaderFormat::SPIRV, FRAG, ShaderStage::Fragment).with_samplers(2).with_entrypoint(c"main").build().map_err(err)?;
        let texture = |format, w, h, usage| {
            dev.create_texture(TextureCreateInfo::new().with_type(TextureType::_2D).with_format(format).with_usage(usage).with_width(w).with_height(h).with_layer_count_or_depth(1).with_num_levels(1))
                .map_err(err)
        };
        let atlas = texture(TextureFormat::R8Unorm, ATLAS as u32, ATLAS as u32, TextureUsage::SAMPLER)?;
        let blank = texture(TextureFormat::R8g8b8a8Unorm, 1, 1, TextureUsage::SAMPLER)?;
        let sampler = |f: Filter| {
            dev.create_sampler(
                SamplerCreateInfo::new()
                    .with_min_filter(f)
                    .with_mag_filter(f)
                    .with_mipmap_mode(SamplerMipmapMode::Nearest)
                    .with_address_mode_u(SamplerAddressMode::ClampToEdge)
                    .with_address_mode_v(SamplerAddressMode::ClampToEdge)
                    .with_address_mode_w(SamplerAddressMode::ClampToEdge),
            )
            .map_err(err)
        };
        let (nearest, linear) = (sampler(Filter::Nearest)?, sampler(Filter::Linear)?);
        let mut g = Gpu {
            window: window.cloned(),
            vert,
            frag,
            pipes: Vec::new(),
            atlas,
            atlas_whole: false,
            nearest,
            linear,
            blank,
            verts: None,
            idx: None,
            idx_quads: 0,
            pics: HashMap::new(),
            offscreen: None,
            dev,
        };
        // The window's pipeline now, so a device that can't make one is found out at the start.
        let format = match &g.window {
            Some(w) => g.dev.get_swapchain_texture_format(w),
            None => OFFSCREEN,
        };
        g.pipe(format)?;
        Ok(g)
    }

    /// The pipeline for drawing into `format` (made the first time).
    fn pipe(&mut self, format: TextureFormat) -> Result<usize, String> {
        if let Some(i) = self.pipes.iter().position(|p| p.0 == format) {
            return Ok(i);
        }
        let mut attrs = Vec::new();
        let mut off = 0;
        for (loc, n) in [(0u32, 2u32), (1, 2), (2, 4), (3, 2), (4, 2), (5, 1), (6, 1)] {
            let f = match n {
                1 => VertexElementFormat::Float,
                2 => VertexElementFormat::Float2,
                _ => VertexElementFormat::Float4,
            };
            attrs.push(VertexAttribute::new().with_format(f).with_location(loc).with_buffer_slot(0).with_offset(off));
            off += n * 4;
        }
        // Premultiplied: what OpenGL's blend_func(ONE, ONE_MINUS_SRC_ALPHA) does, alpha too.
        let blend = ColorTargetBlendState::new()
            .with_enable_blend(true)
            .with_src_color_blendfactor(BlendFactor::One)
            .with_dst_color_blendfactor(BlendFactor::OneMinusSrcAlpha)
            .with_color_blend_op(BlendOp::Add)
            .with_src_alpha_blendfactor(BlendFactor::One)
            .with_dst_alpha_blendfactor(BlendFactor::OneMinusSrcAlpha)
            .with_alpha_blend_op(BlendOp::Add);
        let targets = [ColorTargetDescription::new().with_format(format).with_blend_state(blend)];
        let p = self
            .dev
            .create_graphics_pipeline()
            .with_primitive_type(PrimitiveType::TriangleList)
            .with_vertex_shader(&self.vert)
            .with_fragment_shader(&self.frag)
            .with_vertex_input_state(
                VertexInputState::new()
                    .with_vertex_buffer_descriptions(&[VertexBufferDescription::new().with_slot(0).with_pitch((VF * 4) as u32).with_input_rate(VertexInputRate::Vertex).with_instance_step_rate(0)])
                    .with_vertex_attributes(&attrs),
            )
            .with_rasterizer_state(RasterizerState::new().with_fill_mode(FillMode::Fill).with_cull_mode(CullMode::None))
            .with_target_info(GraphicsPipelineTargetInfo::new().with_color_target_descriptions(&targets))
            .build()
            .map_err(err)?;
        self.pipes.push((format, p));
        Ok(self.pipes.len() - 1)
    }

    /// Upload a picture (premultiplied RGBA, `w`×`h`; checked by the caller) as `key`.
    pub(super) fn add_pic(&mut self, key: u64, w: u32, h: u32, px: &[u8]) -> bool {
        let Ok(tex) = self.dev.create_texture(
            TextureCreateInfo::new()
                .with_type(TextureType::_2D)
                .with_format(TextureFormat::R8g8b8a8Unorm)
                .with_usage(TextureUsage::SAMPLER)
                .with_width(w)
                .with_height(h)
                .with_layer_count_or_depth(1)
                .with_num_levels(1),
        ) else {
            return false;
        };
        let Some(tb) = self.staged(px) else { return false };
        let Ok(cmd) = self.dev.acquire_command_buffer() else { return false };
        let Ok(copy) = self.dev.begin_copy_pass(&cmd) else { return false };
        copy.upload_to_gpu_texture(
            TextureTransferInfo::new().with_transfer_buffer(&tb).with_offset(0).with_pixels_per_row(w).with_rows_per_layer(h),
            TextureRegion::new().with_texture(&tex).with_width(w).with_height(h).with_depth(1),
            false,
        );
        self.dev.end_copy_pass(copy);
        if cmd.submit().is_err() {
            return false;
        }
        // Released when no frame in flight draws it any more (SDL waits for that).
        self.pics.insert(key, tex);
        true
    }

    pub(super) fn drop_pic(&mut self, key: u64) {
        self.pics.remove(&key);
    }

    /// A transfer buffer holding `bytes`, made for them.
    fn staged(&self, bytes: &[u8]) -> Option<TransferBuffer> {
        let tb = self.dev.create_transfer_buffer().with_size(u32::try_from(bytes.len()).ok()?.max(4)).with_usage(TransferBufferUsage::UPLOAD).build().ok()?;
        write(&self.dev, &tb, bytes, false).then_some(tb)
    }

    /// Upload what changed and draw the frame, cleared to transparent, into the window (it shows
    /// once the GPU is done) or offscreen.
    pub(super) fn draw(&mut self, f: &Frame) {
        if let Err(e) = self.try_draw(f) {
            eprintln!("crud-code: drawing with Vulkan: {e}");
        }
    }

    fn try_draw(&mut self, f: &Frame) -> Result<(), String> {
        let format = match (&self.offscreen, &self.window) {
            (Some(_), _) | (None, None) => OFFSCREEN,
            (None, Some(w)) => self.dev.get_swapchain_texture_format(w),
        };
        let pipe = self.pipe(format)?;
        // The vertices, through a transfer buffer as big as the buffer (both grown in powers of two).
        let bytes: &[u8] = bytemuck::cast_slice(f.v);
        if self.verts.as_ref().is_none_or(|(b, _)| (b.len() as usize) < bytes.len()) {
            let size = u32::try_from(bytes.len().next_power_of_two().max(64 << 10)).map_err(|_| "too many vertices")?;
            let buf = self.dev.create_buffer().with_size(size).with_usage(BufferUsageFlags::VERTEX).build().map_err(err)?;
            let tb = self.dev.create_transfer_buffer().with_size(size).with_usage(TransferBufferUsage::UPLOAD).build().map_err(err)?;
            self.verts = Some((buf, tb));
        }
        let idx = (f.quads > self.idx_quads).then(|| super::indices(f.quads));
        let rows = if self.atlas_whole { f.dirty } else { Some((0, ATLAS)) };
        let rows = match rows {
            Some((y0, y1)) if y1 > y0 => Some((y0, y1, self.staged(&f.atlas[y0 * ATLAS..y1 * ATLAS]).ok_or("couldn't stage the atlas")?)),
            _ => None,
        };
        let idx = match idx {
            Some(idx) => {
                let b: &[u8] = bytemuck::cast_slice(&idx);
                let buf = self.dev.create_buffer().with_size(b.len() as u32).with_usage(BufferUsageFlags::INDEX).build().map_err(err)?;
                Some((idx.len() / 6, buf, self.staged(b).ok_or("couldn't stage the indices")?))
            }
            None => None,
        };
        let Some((vbuf, vtb)) = &self.verts else { return Ok(()) };
        if !bytes.is_empty() && !write(&self.dev, vtb, bytes, true) {
            return Err("couldn't map the vertices".into());
        }

        let mut cmd = self.dev.acquire_command_buffer().map_err(err)?;
        let copy = self.dev.begin_copy_pass(&cmd).map_err(err)?;
        if !bytes.is_empty() {
            copy.upload_to_gpu_buffer(TransferBufferLocation::new().with_transfer_buffer(vtb).with_offset(0), BufferRegion::new().with_buffer(vbuf).with_offset(0).with_size(bytes.len() as u32), true);
        }
        if let Some((_, buf, tb)) = &idx {
            copy.upload_to_gpu_buffer(TransferBufferLocation::new().with_transfer_buffer(tb).with_offset(0), BufferRegion::new().with_buffer(buf).with_offset(0).with_size(buf.len()), false);
        }
        if let Some((y0, y1, tb)) = &rows {
            let (y0, n) = (*y0 as u32, (*y1 - *y0) as u32);
            copy.upload_to_gpu_texture(
                TextureTransferInfo::new().with_transfer_buffer(tb).with_offset(0).with_pixels_per_row(ATLAS as u32).with_rows_per_layer(n),
                TextureRegion::new().with_texture(&self.atlas).with_y(y0).with_width(ATLAS as u32).with_height(n).with_depth(1),
                false,
            );
        }
        self.dev.end_copy_pass(copy);
        if rows.is_some() {
            self.atlas_whole = true;
        }
        if let Some((quads, buf, _)) = idx {
            (self.idx, self.idx_quads) = (Some(buf), quads);
        }

        // Where to: the window's next image (none while it can't show: minimized), or offscreen.
        let swapchain;
        let (target, tw, th) = match (&self.offscreen, &self.window) {
            (Some(t), _) => (t, t.width(), t.height()),
            (None, Some(w)) => match cmd.wait_and_acquire_swapchain_texture(w).map_err(err)? {
                Some(t) => {
                    swapchain = t;
                    (&swapchain, swapchain.width(), swapchain.height())
                }
                None => return cmd.submit().map_err(err),
            },
            (None, None) => return cmd.submit().map_err(err),
        };
        let targets = [ColorTargetInfo::default().with_texture(target).with_load_op(LoadOp::CLEAR).with_store_op(StoreOp::STORE).with_clear_color(sdl3::pixels::Color::RGBA(0, 0, 0, 0))];
        let pass = self.dev.begin_render_pass(&cmd, &targets, None).map_err(err)?;
        if let (Some(ibuf), false) = (&self.idx, f.runs.is_empty()) {
            pass.bind_graphics_pipeline(&self.pipes[pipe].1);
            pass.bind_vertex_buffers(0, &[BufferBinding::new().with_buffer(vbuf).with_offset(0)]);
            pass.bind_index_buffer(&BufferBinding::new().with_buffer(ibuf).with_offset(0), IndexElementSize::_32BIT);
            cmd.push_vertex_uniform_data(0, &[f.size.0 as f32, f.size.1 as f32, 0.0, 0.0]);
            for &(from, to, clip, pic) in &f.runs {
                // The clip within the image (Vulkan takes no box outside it); none: all of it.
                let [x0, y0, x1, y1] = clip.unwrap_or([0, 0, tw as i32, th as i32]);
                let (x0, y0, x1, y1) = (x0.clamp(0, tw as i32), y0.clamp(0, th as i32), x1.clamp(0, tw as i32), y1.clamp(0, th as i32));
                if x1 <= x0 || y1 <= y0 {
                    continue;
                }
                pass.set_scissor(sdl3::rect::Rect::new(x0, y0, (x1 - x0) as u32, (y1 - y0) as u32));
                let pic = pic.and_then(|k| self.pics.get(&k)).unwrap_or(&self.blank);
                pass.bind_fragment_samplers(
                    0,
                    &[TextureSamplerBinding::new().with_texture(&self.atlas).with_sampler(&self.nearest), TextureSamplerBinding::new().with_texture(pic).with_sampler(&self.linear)],
                );
                pass.draw_indexed_primitives(((to - from) * 6) as u32, 1, (from * 6) as u32, 0, 0);
            }
        }
        self.dev.end_render_pass(pass);
        cmd.submit().map_err(err)
    }

    /// Draw offscreen into `w`×`h` from now on (headless snapshots).
    pub(super) fn offscreen(&mut self, w: u32, h: u32) {
        if self.offscreen.as_ref().is_some_and(|t| (t.width(), t.height()) == (w, h)) {
            return;
        }
        match self.dev.create_texture(
            TextureCreateInfo::new()
                .with_type(TextureType::_2D)
                .with_format(OFFSCREEN)
                .with_usage(TextureUsage::COLOR_TARGET | TextureUsage::SAMPLER)
                .with_width(w)
                .with_height(h)
                .with_layer_count_or_depth(1)
                .with_num_levels(1),
        ) {
            Ok(t) => self.offscreen = Some(t),
            Err(e) => eprintln!("crud-code: an offscreen target: {e}"),
        }
    }

    /// The last frame drawn offscreen, RGBA top row first (for --snapshot); waits for the GPU.
    pub(super) fn read_pixels(&self) -> Option<Vec<u8>> {
        let t = self.offscreen.as_ref()?;
        let (w, h) = (t.width(), t.height());
        let tb = self.dev.create_transfer_buffer().with_size(w * h * 4).with_usage(TransferBufferUsage::DOWNLOAD).build().ok()?;
        let cmd = self.dev.acquire_command_buffer().ok()?;
        let copy = self.dev.begin_copy_pass(&cmd).ok()?;
        let src = sdl3::sys::gpu::SDL_GPUTextureRegion { texture: t.raw(), mip_level: 0, layer: 0, x: 0, y: 0, z: 0, w, h, d: 1 };
        let dst = sdl3::sys::gpu::SDL_GPUTextureTransferInfo { transfer_buffer: tb.raw(), offset: 0, pixels_per_row: w, rows_per_layer: h };
        // SAFETY: records, on this live copy pass, a copy of the whole of `t` (w×h RGBA, 4 bytes a
        // pixel) into `tb`, made w×h×4 bytes for it; both outlive the copy (we wait for it below).
        unsafe { sdl3::sys::gpu::SDL_DownloadFromGPUTexture(copy.raw(), &src, &dst) };
        self.dev.end_copy_pass(copy);
        let fence = cmd.submit_and_acquire_fence(&self.dev).ok()?;
        self.dev.wait_fences(true, &[fence]).ok()?;
        let mut px = vec![0u8; (w * h * 4) as usize];
        read(&self.dev, &tb, &mut px).then_some(px)
    }
}

/// Copy `bytes` into the start of `tb` (no bigger than it).
fn write(dev: &Device, tb: &TransferBuffer, bytes: &[u8], cycle: bool) -> bool {
    if bytes.len() > tb.len() as usize {
        return false;
    }
    // SAFETY: SDL maps all of `tb` (tb.len() bytes) for us to write, or gives null (checked). We
    // write at most tb.len() bytes into it (checked above) and unmap it before anything else uses it.
    unsafe {
        let p = sdl3::sys::gpu::SDL_MapGPUTransferBuffer(dev.raw(), tb.raw(), cycle).cast::<u8>();
        if p.is_null() {
            return false;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        sdl3::sys::gpu::SDL_UnmapGPUTransferBuffer(dev.raw(), tb.raw());
    }
    true
}

/// Copy the start of `tb` into `out` (no bigger than it).
fn read(dev: &Device, tb: &TransferBuffer, out: &mut [u8]) -> bool {
    if out.len() > tb.len() as usize {
        return false;
    }
    // SAFETY: as in `write`: SDL maps all of `tb` or gives null (checked); we read at most
    // tb.len() bytes, the GPU's copy into it done (the caller waited for it), then unmap it.
    unsafe {
        let p = sdl3::sys::gpu::SDL_MapGPUTransferBuffer(dev.raw(), tb.raw(), false).cast::<u8>();
        if p.is_null() {
            return false;
        }
        std::ptr::copy_nonoverlapping(p, out.as_mut_ptr(), out.len());
        sdl3::sys::gpu::SDL_UnmapGPUTransferBuffer(dev.raw(), tb.raw());
    }
    true
}
