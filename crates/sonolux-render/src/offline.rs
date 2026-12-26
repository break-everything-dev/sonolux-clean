//! Headless rendering: an OpenGL context without any window on screen
//! (`headless_egl` on Linux, `headless_wgl` on Windows). Rendering goes into
//! an RGBA8 framebuffer object that is read back.

use std::sync::Arc;

use glow::HasContext;
use sonolux_core::audio::AudioFrame;
use sonolux_core::preset::PresetLibrary;

use crate::gl_util::{RenderTarget, Sampling, TexFormat};
#[cfg(unix)]
use crate::headless_egl::HeadlessContext;
#[cfg(windows)]
use crate::headless_wgl::HeadlessContext;
use crate::image::RgbaImage;
use crate::renderer::{FrameInfo, Renderer};
use crate::settings::RenderSettings;
use crate::RenderError;

/// Renders presets without a window: `sonolux render`, thumbnails, previews
/// and tests. Owns its own OpenGL context; the context is made current on the
/// calling thread whenever the renderer is used.
pub struct OfflineRenderer {
    // Field order matters for drop: the renderer and target are destroyed
    // explicitly in `Drop`, then the context goes.
    renderer: Renderer,
    target: Option<RenderTarget>,
    readback: Vec<u8>,
    width: u32,
    height: u32,
    gl: Arc<glow::Context>,
    context: HeadlessContext,
}

impl std::fmt::Debug for OfflineRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OfflineRenderer")
            .field("size", &(self.width, self.height))
            .field("context", &self.context.description())
            .field("renderer", &self.renderer)
            .finish()
    }
}

impl OfflineRenderer {
    /// Create a headless renderer producing `width` x `height` images.
    pub fn new(
        width: u32,
        height: u32,
        library: Arc<PresetLibrary>,
        settings: RenderSettings,
    ) -> Result<Self, RenderError> {
        let context = HeadlessContext::new()?;
        // SAFETY: the context is current on this thread; the loader returns
        // entry points for it.
        let gl = Arc::new(unsafe { glow::Context::from_loader_function(|s| context.proc_address(s)) });
        tracing::debug!(
            "headless OpenGL via {}: {}",
            context.description(),
            // SAFETY: valid enum on a current context.
            unsafe { gl.get_parameter_string(glow::RENDERER) }
        );
        let renderer = Renderer::new(Arc::clone(&gl), library, settings)?;
        let mut this =
            Self { renderer, target: None, readback: Vec::new(), width: 0, height: 0, gl, context };
        this.resize(width, height)?;
        Ok(this)
    }

    /// Output size.
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Change the output size.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), RenderError> {
        let (width, height) = (width.max(1), height.max(1));
        if (width, height) == (self.width, self.height) {
            return Ok(());
        }
        self.context.make_current()?;
        let target = RenderTarget::new(&self.gl, width, height, TexFormat::RGBA8, Sampling::LINEAR_CLAMP)?;
        if let Some(old) = self.target.replace(target) {
            old.delete(&self.gl);
        }
        self.width = width;
        self.height = height;
        self.readback = vec![0; width as usize * height as usize * 4];
        Ok(())
    }

    /// The renderer (to set presets, parameters, palettes...). Its context is
    /// made current by [`OfflineRenderer::render_frame`]; call
    /// [`OfflineRenderer::make_current`] first if you use it from a thread
    /// that has another context current.
    pub fn renderer(&mut self) -> &mut Renderer {
        &mut self.renderer
    }

    /// Make this renderer's context current on the calling thread.
    pub fn make_current(&self) -> Result<(), RenderError> {
        self.context.make_current()
    }

    /// Render one frame and read it back (premultiplied RGBA8, top row
    /// first). `info.width`/`info.height` are replaced by this renderer's size.
    pub fn render_frame(&mut self, audio: &AudioFrame, info: &FrameInfo) -> Result<RgbaImage, RenderError> {
        let mut image = RgbaImage::new(self.width, self.height);
        self.render_frame_into(audio, info, &mut image)?;
        Ok(image)
    }

    /// Like [`OfflineRenderer::render_frame`], reusing `image`'s allocation.
    pub fn render_frame_into(
        &mut self,
        audio: &AudioFrame,
        info: &FrameInfo,
        image: &mut RgbaImage,
    ) -> Result<(), RenderError> {
        self.render(audio, info)?;
        self.read_image(image)
    }

    /// Render one frame into the offscreen target without reading it back
    /// (e.g. to skip frames, or to measure rendering alone).
    pub fn render(&mut self, audio: &AudioFrame, info: &FrameInfo) -> Result<(), RenderError> {
        self.context.make_current()?;
        let target = self.target.as_ref().ok_or(RenderError::Destroyed)?;
        let info = FrameInfo { width: self.width, height: self.height, ..*info };
        self.renderer.render(audio, &info, Some(target.fbo))
    }

    /// Show the last frame again without advancing anything (see
    /// [`Renderer::present`]); read it with [`OfflineRenderer::read_image`].
    pub fn present(&mut self, audio: &AudioFrame, info: &FrameInfo) -> Result<(), RenderError> {
        self.context.make_current()?;
        let target = self.target.as_ref().ok_or(RenderError::Destroyed)?;
        let info = FrameInfo { width: self.width, height: self.height, ..*info };
        self.renderer.present(audio, &info, Some(target.fbo))
    }

    /// Read the last rendered frame (premultiplied RGBA8, top row first).
    pub fn read_image(&mut self, image: &mut RgbaImage) -> Result<(), RenderError> {
        self.context.make_current()?;
        let target = self.target.as_ref().ok_or(RenderError::Destroyed)?;
        let gl = &self.gl;
        // SAFETY: crate-wide GL contract (see gl_util); `readback` holds
        // exactly width * height RGBA8 pixels.
        unsafe {
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(target.fbo));
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
            gl.read_pixels(
                0,
                0,
                self.width as i32,
                self.height as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut self.readback)),
            );
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, 4);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
        }
        // GL rows are bottom-up; images are top-down.
        let row = self.width as usize * 4;
        image.width = self.width;
        image.height = self.height;
        image.data.resize(row * self.height as usize, 0);
        for (dst, src) in image.data.chunks_exact_mut(row).zip(self.readback.chunks_exact(row).rev()) {
            dst.copy_from_slice(src);
        }
        Ok(())
    }

    /// Block until all submitted GL work has finished (for timing).
    pub fn finish(&self) {
        // SAFETY: crate-wide GL contract (see gl_util).
        unsafe { self.gl.finish() };
    }

    /// The GL context (current only while this renderer is in use).
    pub fn gl(&self) -> &Arc<glow::Context> {
        &self.gl
    }

    /// The driver's `GL_RENDERER` and `GL_VERSION` strings.
    pub fn renderer_info(&self) -> Result<(String, String), RenderError> {
        self.make_current()?;
        // SAFETY: the context is current on this thread; these queries only
        // read driver strings.
        Ok(unsafe {
            (self.gl.get_parameter_string(glow::RENDERER), self.gl.get_parameter_string(glow::VERSION))
        })
    }
}

impl Drop for OfflineRenderer {
    fn drop(&mut self) {
        if self.context.make_current().is_ok() {
            self.renderer.destroy();
            if let Some(t) = self.target.take() {
                t.delete(&self.gl);
            }
        }
    }
}
