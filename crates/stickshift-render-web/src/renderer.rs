// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! [`WebGpuRenderer`]: the seam's three traits over wgpu.
//!
//! The frame works as the Metal backend's does. Draws, lights and overlay quads
//! are recorded through the frame; the frame's light block is captured at its
//! first draw; and `submit` uploads the frame's uniforms and encodes a
//! depth-only shadow pass, the particle compute pass (move the particles
//! there, spawn the new ones), then one 4× MSAA scene pass (sky, lit draws,
//! particles, overlay) resolved into the target.
//!
//! Unlike Metal there is no frames-in-flight ring: each frame's uniforms go up
//! with [`wgpu::Queue::write_buffer`], which wgpu orders after the GPU work
//! already submitted, so one buffer of each kind serves every frame.
//!
//! Each pass draws only what it can see ([`stickshift_render_shared::cull`]):
//! the scene pass what reaches into the camera's frustum, the shadow pass what
//! reaches into the sun's. A draw neither can see is not recorded at all.
//!
//! In a browser, dropping a `wgpu` buffer or texture frees nothing: its GPU
//! memory goes when JavaScript's garbage collector collects it, which on a
//! phone may be long after the memory ran short. So the renderer destroys what
//! it lets go of: a destroyed mesh's buffer, a destroyed texture, and its own
//! buffers and attachments when it replaces them. One a recorded draw may still
//! use waits until the frame is submitted (see `WebGpuRenderer::retire`).

use stickshift_math::glam::{Mat4, Vec3};
use stickshift_math::Transform;
use stickshift_render_api::{
    Atmosphere, ColorSpace, EmitterHandle, EmitterParams, FrameRecorder, FrameStats, Light,
    MaterialParams, MeshData, MeshHandle, OverlayFill, OverlayQuad, ParticleSystem,
    PipelineDescriptor, PipelineHandle, PipelineKind, RenderDevice, RenderSettings, SunSky,
    TextureData, TextureHandle, MAX_LIGHTS,
};
use stickshift_render_shared::cull::{Frustum, Sphere};
use stickshift_render_shared::deindex::deindex;
use stickshift_render_shared::lights::{
    ClusterInfo, GpuLight, LightBins, CLUSTER_COUNT, MAX_LIGHT_INDICES,
};
use stickshift_render_shared::particles::{ParticleFrame, ParticlePlanner};
use stickshift_render_shared::registry::Registry;
use stickshift_render_shared::shadow::{
    fit_shadow_frustum, resolve_shadow_distance, shadow_distance_for_fog, shadow_map_size_for,
    ShadowFit, SHADOW_MAP_SIZE_OFF,
};
use stickshift_render_shared::vertex::{
    normal_matrix, LightUniforms, MaterialUniforms, SkyUniforms, Uniforms, UNIFORM_RING_STRIDE,
};

use crate::error::WebGpuError;
use crate::mips;
use crate::particles::ParticleGpu;
use crate::pipelines::{Pipelines, DEPTH_FORMAT, MSAA_SAMPLES};
use crate::pod::{bytes_of, slice_bytes, DrawUniforms, OverlayVertex};

/// The colour the MSAA target clears to before the sky paints over it (the
/// Metal backend's `CLEAR_COLOR`).
const CLEAR_COLOR: wgpu::Color = wgpu::Color {
    r: 0.1,
    g: 0.1,
    b: 0.15,
    a: 1.0,
};

/// Draw slots the draw-uniform buffer starts with; it doubles when a frame
/// needs more.
const INITIAL_DRAW_SLOTS: u64 = 1024;

/// Overlay vertices the overlay buffer starts with; it grows to the next power
/// of two a frame needs.
const INITIAL_OVERLAY_VERTICES: u64 = 1536;

/// Vertices per overlay quad: two triangles.
const VERTS_PER_QUAD: usize = 6;

/// Overlay fill modes, as `overlay.wgsl` reads them.
const OVERLAY_MODE_SOLID: f32 = 0.0;
const OVERLAY_MODE_TEXTURED: f32 = 1.0;
const OVERLAY_MODE_SDF: f32 = 2.0;
const OVERLAY_MODE_TEXTURED_SRGB: f32 = 3.0;

/// A persistent mesh: its de-indexed vertex buffer, the sphere around its
/// positions, and which pipeline's layout it was packed on (`Some(true)`
/// textured, `None` neither).
struct MeshEntry {
    buffer: Option<wgpu::Buffer>,
    vertex_count: u32,
    bounds: Option<Sphere>,
    textured: Option<bool>,
}

/// A texture, with a bind group for each sampler that reads it.
struct TextureEntry {
    /// Kept to be destroyed with the entry.
    texture: wgpu::Texture,
    /// Group 2 of the textured pipeline: the trilinear, repeating sampler.
    mesh_group: wgpu::BindGroup,
    /// Group 1 of the overlay: the clamped, base-level sampler.
    overlay_group: wgpu::BindGroup,
    srgb: bool,
}

/// One recorded draw, replayed into the shadow pass and the scene pass.
struct DrawRecord {
    buffer: wgpu::Buffer,
    vertex_count: u32,
    /// Whether the camera sees it: the scene pass draws it.
    in_view: bool,
    /// Whether it casts into the shadow map: the shadow pass draws it.
    casts: bool,
    /// The draw's slot in the draw-uniform buffer.
    slot: u32,
    textured: bool,
    /// The base-colour texture's bind group (textured draws).
    texture: Option<wgpu::BindGroup>,
}

/// A GPU resource let go of, to be destroyed (see `WebGpuRenderer::retire`).
enum Retired {
    Buffer(wgpu::Buffer),
    Texture(wgpu::Texture),
}

impl Retired {
    fn destroy(self) {
        match self {
            Self::Buffer(buffer) => buffer.destroy(),
            Self::Texture(texture) => texture.destroy(),
        }
    }
}

/// The MSAA colour and depth attachments, for a `width` × `height` target.
struct Msaa {
    width: u32,
    height: u32,
    color: wgpu::Texture,
    depth: wgpu::Texture,
    color_view: wgpu::TextureView,
    depth_view: wgpu::TextureView,
}

/// What the frame renders into.
enum Target {
    /// A canvas or window.
    Surface {
        surface: wgpu::Surface<'static>,
        config: wgpu::SurfaceConfiguration,
        /// A resize arrived while a frame held the surface's texture; the
        /// surface is reconfigured after that frame presents.
        reconfigure: bool,
    },
    /// A texture read back with [`WebGpuRenderer::read_pixels`].
    Offscreen { texture: wgpu::Texture },
}

/// The open frame.
struct Frame {
    surface_texture: Option<wgpu::SurfaceTexture>,
    view: wgpu::TextureView,
    width: u32,
    height: u32,
    /// Whether `set_pipeline` selected the textured pipeline.
    textured_pipeline: bool,
    /// The base-colour texture `bind_texture` last selected.
    bound_texture: Option<wgpu::BindGroup>,
    shading: Option<FrameShading>,
}

/// The frame's shading, captured with its light block at its first draw (or
/// at `submit` for a frame with none), so a later change applies next frame.
#[derive(Clone)]
struct FrameShading {
    casts_shadows: bool,
    shadow_map: wgpu::TextureView,
    frame_group: wgpu::BindGroup,
    /// The view-projection the light block was captured with; the frame's
    /// lights are binned against it.
    view_projection: Mat4,
    /// What the shadow pass can draw into the map, from the fitted light
    /// view-projection.
    casters: Frustum,
}

/// The WebGPU renderer.
///
/// Implements [`RenderDevice`], [`FrameRecorder`] and [`ParticleSystem`], so it
/// satisfies `stickshift-core`'s `Renderer`. Create it for a canvas or window
/// with [`new`](Self::new), or offscreen with [`new_offscreen`](Self::new_offscreen).
pub struct WebGpuRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    adapter_info: wgpu::AdapterInfo,
    target: Target,
    color_format: wgpu::TextureFormat,
    pipelines: Pipelines,

    // Frame-wide buffers, rewritten each frame.
    light_buffer: wgpu::Buffer,
    sky_buffer: wgpu::Buffer,
    cluster_info_buffer: wgpu::Buffer,
    lights_buffer: wgpu::Buffer,
    clusters_buffer: wgpu::Buffer,
    indices_buffer: wgpu::Buffer,
    shadow_frame_group: wgpu::BindGroup,
    shadow_texture: wgpu::Texture,
    shadow_map: wgpu::TextureView,
    shadow_map_size: u32,
    frame_group: wgpu::BindGroup,

    // Per-draw uniforms: one 256-byte slot per draw.
    draw_buffer: wgpu::Buffer,
    draw_slots: u64,
    draw_group: wgpu::BindGroup,
    draw_bytes: Vec<u8>,

    // The overlay.
    overlay_uniform_buffer: wgpu::Buffer,
    overlay_group: wgpu::BindGroup,
    overlay_buffer: wgpu::Buffer,
    overlay_capacity: u64,
    overlay_vertices: Vec<OverlayVertex>,
    overlay_textures: Vec<Option<TextureHandle>>,
    /// A 1×1 white texture: what a solid quad, or a textured draw with no
    /// texture bound, samples.
    white: TextureEntry,

    // The MSAA attachments, sized to the target and rebuilt when it resizes.
    msaa: Option<Msaa>,

    // Resources let go of while a frame was open, destroyed once it is
    // submitted.
    retired: Vec<Retired>,

    // Resources.
    meshes: Registry<MeshEntry>,
    textures: Vec<Option<TextureEntry>>,
    pipeline_kinds: Vec<Option<bool>>,

    // Sticky seam state.
    view_projection: Mat4,
    /// What `view_projection` sees.
    view_frustum: Frustum,
    camera_position: Vec3,
    light: LightUniforms,
    atmosphere: Atmosphere,
    sky: SkyUniforms,
    base_fog: (f32, f32),
    render_settings: RenderSettings,
    shadow_distance_override: Option<f32>,
    last_shadow_fit: Option<ShadowFit>,
    surface_scale: f32,
    safe_area: [f32; 4],

    // The frame being recorded.
    frame: Option<Frame>,
    draws: Vec<DrawRecord>,
    frame_lights: Vec<Light>,
    light_bins: LightBins,
    frame_counts: FrameStats,
    rejected_draws: u64,
    rejected_lights: u64,
    dropped_lights: u64,
    submitted_frames: u64,
    /// The draws the last submitted frame's scene and shadow passes encoded.
    pass_draws: (u32, u32),

    // Particles: the planner decides what to spawn and which slots are live
    // (`stickshift_render_shared::particles`); the GPU spawns, moves and draws
    // them (`crate::particles`), or, where the device rejected the particle
    // pipelines, the frame draws without them and says why.
    particles: ParticlePlanner,
    particle_gpu: Result<ParticleGpu, String>,
}

impl WebGpuRenderer {
    /// A renderer drawing into `canvas`, a `<canvas>` element in a web page,
    /// `width` × `height` pixels. This is [`new`](Self::new) for the browser,
    /// for a host that does not name `wgpu` itself (`stickshift-web`).
    ///
    /// # Errors
    /// [`WebGpuError`] if the browser has no WebGPU, or no adapter or device.
    #[cfg(target_arch = "wasm32")]
    pub async fn from_canvas(
        canvas: web_sys::HtmlCanvasElement,
        width: u32,
        height: u32,
    ) -> Result<Self, WebGpuError> {
        Self::new(wgpu::SurfaceTarget::Canvas(canvas), width, height).await
    }

    /// A renderer drawing into `target`, a canvas (in a browser) or a window,
    /// `width` × `height` pixels.
    ///
    /// # Errors
    /// [`WebGpuError`] if there is no adapter or device, or `target` cannot be
    /// rendered into.
    pub async fn new(
        target: impl Into<wgpu::SurfaceTarget<'static>>,
        width: u32,
        height: u32,
    ) -> Result<Self, WebGpuError> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let surface = instance
            .create_surface(target)
            .map_err(|e| WebGpuError::Surface(e.to_string()))?;
        let adapter = request_adapter(&instance, Some(&surface)).await?;
        let (device, queue, depth_clip_control) = request_device(&adapter).await?;

        let caps = surface.get_capabilities(&adapter);
        // The shaders encode sRGB themselves, so they render through a *Unorm*
        // view: of the surface's own format, or of its sRGB format's Unorm twin.
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| !f.is_srgb())
            .or_else(|| caps.formats.first().copied())
            .ok_or_else(|| WebGpuError::Surface("the surface offers no format".into()))?;
        let color_format = format.remove_srgb_suffix();
        let alpha_mode = if caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::Opaque) {
            wgpu::CompositeAlphaMode::Opaque
        } else {
            caps.alpha_modes
                .first()
                .copied()
                .unwrap_or(wgpu::CompositeAlphaMode::Auto)
        };
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: width.max(1),
            height: height.max(1),
            present_mode: wgpu::PresentMode::AutoVsync,
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: if color_format == format {
                Vec::new()
            } else {
                vec![color_format]
            },
            color_space: wgpu::SurfaceColorSpace::Auto,
        };
        surface.configure(&device, &config);
        let target = Target::Surface {
            surface,
            config,
            reconfigure: false,
        };
        Ok(Self::build(
            device,
            queue,
            adapter.get_info(),
            target,
            color_format,
            depth_clip_control,
        )
        .await)
    }

    /// A renderer drawing into an offscreen `width` × `height` texture (BGRA8,
    /// like the Metal backend's), read back with [`read_pixels`](Self::read_pixels).
    ///
    /// # Errors
    /// [`WebGpuError`] if there is no adapter or device.
    pub async fn new_offscreen(width: u32, height: u32) -> Result<Self, WebGpuError> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = request_adapter(&instance, None).await?;
        let (device, queue, depth_clip_control) = request_device(&adapter).await?;
        let color_format = wgpu::TextureFormat::Bgra8Unorm;
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("offscreen target"),
            size: extent(width.max(1), height.max(1)),
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: color_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        Ok(Self::build(
            device,
            queue,
            adapter.get_info(),
            Target::Offscreen { texture },
            color_format,
            depth_clip_control,
        )
        .await)
    }

    async fn build(
        device: wgpu::Device,
        queue: wgpu::Queue,
        adapter_info: wgpu::AdapterInfo,
        target: Target,
        color_format: wgpu::TextureFormat,
        depth_clip_control: bool,
    ) -> Self {
        let pipelines = Pipelines::new(&device, color_format, depth_clip_control);
        let particle_gpu = ParticleGpu::new(&device, &pipelines.frame_layout, color_format).await;
        let buffer = |label: &str, size: u64, usage: wgpu::BufferUsages| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: usage | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let uniform = wgpu::BufferUsages::UNIFORM;
        let storage = wgpu::BufferUsages::STORAGE;
        let light_buffer = buffer("light", size_of::<LightUniforms>() as u64, uniform);
        let sky_buffer = buffer("sky effects", size_of::<SkyUniforms>() as u64, uniform);
        let cluster_info_buffer = buffer("cluster info", size_of::<ClusterInfo>() as u64, uniform);
        let lights_buffer = buffer(
            "lights",
            (MAX_LIGHTS * size_of::<GpuLight>()) as u64,
            storage,
        );
        let clusters_buffer = buffer("clusters", (CLUSTER_COUNT * 8) as u64, storage);
        let indices_buffer = buffer(
            "light indices",
            (MAX_LIGHT_INDICES * 2).next_multiple_of(4) as u64,
            storage,
        );
        let draw_buffer = buffer("draws", INITIAL_DRAW_SLOTS * UNIFORM_RING_STRIDE, uniform);
        let overlay_uniform_buffer = buffer("overlay viewport", 16, uniform);
        let overlay_buffer = buffer(
            "overlay vertices",
            INITIAL_OVERLAY_VERTICES * size_of::<OverlayVertex>() as u64,
            wgpu::BufferUsages::VERTEX,
        );

        let render_settings = RenderSettings::default();
        let shadow_map_size =
            shadow_map_size_for(render_settings.shadows).unwrap_or(SHADOW_MAP_SIZE_OFF);
        let (shadow_texture, shadow_map) = new_shadow_map(&device, shadow_map_size);
        let frame_group = new_frame_group(
            &device,
            &pipelines,
            [
                &light_buffer,
                &sky_buffer,
                &cluster_info_buffer,
                &lights_buffer,
                &clusters_buffer,
                &indices_buffer,
            ],
            &shadow_map,
        );
        let shadow_frame_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("shadow frame"),
            layout: &pipelines.shadow_frame_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: light_buffer.as_entire_binding(),
            }],
        });
        let draw_group = new_draw_group(&device, &pipelines, &draw_buffer);
        let overlay_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("overlay viewport"),
            layout: &pipelines.overlay_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: overlay_uniform_buffer.as_entire_binding(),
            }],
        });

        let light = LightUniforms::default();
        let mut renderer = Self {
            white: upload_texture(
                &device,
                &queue,
                &pipelines,
                &TextureData {
                    width: 1,
                    height: 1,
                    rgba8: &[255; 4],
                    color_space: ColorSpace::Linear,
                },
            ),
            device,
            queue,
            adapter_info,
            target,
            color_format,
            pipelines,
            light_buffer,
            sky_buffer,
            cluster_info_buffer,
            lights_buffer,
            clusters_buffer,
            indices_buffer,
            shadow_frame_group,
            shadow_texture,
            shadow_map,
            shadow_map_size,
            frame_group,
            draw_buffer,
            draw_slots: INITIAL_DRAW_SLOTS,
            draw_group,
            draw_bytes: Vec::new(),
            overlay_uniform_buffer,
            overlay_group,
            overlay_buffer,
            overlay_capacity: INITIAL_OVERLAY_VERTICES,
            overlay_vertices: Vec::new(),
            overlay_textures: Vec::new(),
            msaa: None,
            retired: Vec::new(),
            meshes: Registry::new(),
            textures: Vec::new(),
            pipeline_kinds: Vec::new(),
            view_projection: Mat4::IDENTITY,
            view_frustum: Frustum::of_view_projection(Mat4::IDENTITY),
            camera_position: Vec3::ZERO,
            base_fog: (light.fog_start, light.fog_density),
            light,
            atmosphere: Atmosphere::default(),
            sky: SkyUniforms::default(),
            render_settings,
            shadow_distance_override: None,
            last_shadow_fit: None,
            surface_scale: 1.0,
            safe_area: [0.0; 4],
            frame: None,
            draws: Vec::new(),
            frame_lights: Vec::new(),
            light_bins: LightBins::new(),
            frame_counts: FrameStats::default(),
            rejected_draws: 0,
            rejected_lights: 0,
            dropped_lights: 0,
            submitted_frames: 0,
            pass_draws: (0, 0),
            particles: ParticlePlanner::new(),
            particle_gpu,
        };
        renderer.set_render_settings(&render_settings);
        renderer
    }

    /// Why particles are not drawn, if they are not: the device's message when
    /// it rejected the particle pipelines. They are still scheduled, as the
    /// seam says, and everything else draws. `None` where they draw.
    #[must_use]
    pub fn particle_error(&self) -> Option<&str> {
        self.particle_gpu.as_ref().err().map(String::as_str)
    }

    /// The GPU adapter: its name, backend (`BrowserWebGpu`, `Metal`) and driver.
    #[must_use]
    pub fn adapter_info(&self) -> &wgpu::AdapterInfo {
        &self.adapter_info
    }

    /// The offscreen target's pixels after the last submitted frame: BGRA8,
    /// `width * 4` bytes a row, top row first, as the Metal backend's
    /// `read_pixels` gives them. `None` for a surface. Waits for the GPU, so
    /// native only: a browser cannot block on it.
    #[must_use]
    pub fn read_pixels(&self) -> Option<Vec<u8>> {
        let Target::Offscreen { texture } = &self.target else {
            return None;
        };
        let (width, height) = (texture.width(), texture.height());
        let row = width * 4;
        let padded_row = row.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("read-back"),
            size: u64::from(padded_row * height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("read-back"),
            });
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_row),
                    rows_per_image: Some(height),
                },
            },
            extent(width, height),
        );
        self.queue.submit([encoder.finish()]);
        let slice = readback.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        self.device.poll(wgpu::PollType::wait_indefinitely()).ok()?;
        let mapped = slice.get_mapped_range().ok()?;
        let mut pixels = Vec::with_capacity((row * height) as usize);
        for y in 0..height {
            let start = (y * padded_row) as usize;
            pixels.extend_from_slice(&mapped[start..start + row as usize]);
        }
        drop(mapped);
        readback.unmap();
        Some(pixels)
    }

    /// Draws rejected because the mesh's vertex layout does not match the
    /// selected pipeline's.
    #[must_use]
    pub fn rejected_draw_count(&self) -> u64 {
        self.rejected_draws
    }

    /// Lights rejected as invalid ([`Light::is_valid`]).
    #[must_use]
    pub fn rejected_light_count(&self) -> u64 {
        self.rejected_lights
    }

    /// Lights left out because a frame had more than [`MAX_LIGHTS`], or a
    /// cluster ran out of room.
    #[must_use]
    pub fn dropped_light_count(&self) -> u64 {
        self.dropped_lights
    }

    /// Frames submitted so far.
    #[must_use]
    pub fn submitted_frame_count(&self) -> u64 {
        self.submitted_frames
    }

    /// The draws the last submitted frame's scene pass encoded: those the
    /// camera could see.
    #[must_use]
    pub fn scene_draw_count(&self) -> u32 {
        self.pass_draws.0
    }

    /// The draws the last submitted frame's shadow pass encoded: those that
    /// could cast into the shadow map (none while shadows are off).
    #[must_use]
    pub fn shadow_draw_count(&self) -> u32 {
        self.pass_draws.1
    }

    /// Let go of a GPU resource: destroy it now, or, while a frame is open
    /// (a draw it recorded may use it), once that frame is submitted.
    ///
    /// Destroying is safe for work already submitted: WebGPU (and wgpu
    /// natively) finishes that work first. It is not for a frame still being
    /// recorded, whose passes are encoded at `submit`.
    fn retire(&mut self, retired: Retired) {
        if self.frame.is_some() {
            self.retired.push(retired);
        } else {
            retired.destroy();
        }
    }

    /// The current settings ([`RenderDevice::set_render_settings`]).
    #[must_use]
    pub fn render_settings(&self) -> RenderSettings {
        self.render_settings
    }

    /// The shadow map's edge length in texels: 1 while shadows are off.
    #[must_use]
    pub fn shadow_map_size(&self) -> u32 {
        self.shadow_map_size
    }

    /// The colour format the frame renders in: a *Unorm* format, since the
    /// shaders encode sRGB themselves.
    #[must_use]
    pub fn color_format(&self) -> wgpu::TextureFormat {
        self.color_format
    }

    /// The target to render this frame into, or `None` to skip the frame (the
    /// surface is lost, outdated or hidden).
    fn acquire_target(
        &mut self,
    ) -> Option<(Option<wgpu::SurfaceTexture>, wgpu::TextureView, u32, u32)> {
        let view_descriptor = wgpu::TextureViewDescriptor {
            format: Some(self.color_format),
            ..Default::default()
        };
        match &mut self.target {
            Target::Offscreen { texture } => {
                let view = texture.create_view(&view_descriptor);
                Some((None, view, texture.width(), texture.height()))
            }
            Target::Surface {
                surface,
                config,
                reconfigure,
            } => {
                let texture = match surface.get_current_texture() {
                    wgpu::CurrentSurfaceTexture::Success(texture) => texture,
                    wgpu::CurrentSurfaceTexture::Suboptimal(texture) => {
                        *reconfigure = true;
                        texture
                    }
                    wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                        surface.configure(&self.device, config);
                        return None;
                    }
                    _ => return None,
                };
                let view = texture.texture.create_view(&view_descriptor);
                let (width, height) = (texture.texture.width(), texture.texture.height());
                Some((Some(texture), view, width, height))
            }
        }
    }

    /// Capture the open frame's shading, once (see the Metal backend's
    /// `capture_shading`): fold the camera, fog and atmosphere into the light
    /// block, fit the shadow frustum, and upload the block and the sky effects.
    fn capture_shading(&mut self) {
        if !matches!(&self.frame, Some(frame) if frame.shading.is_none()) {
            return;
        }
        self.light
            .apply_camera(self.camera_position, self.view_projection);
        let scale = draw_distance_scale(&self.render_settings) * self.atmosphere.visibility;
        let (base_start, base_density) = self.base_fog;
        self.light.fog_start = base_start * scale;
        self.light.fog_density = base_density / scale;
        self.sky = SkyUniforms::from_atmosphere(&self.atmosphere);
        let fit = fit_shadow_frustum(
            self.view_projection,
            Vec3::from(self.light.direction),
            resolve_shadow_distance(
                shadow_distance_for_fog(self.light.fog_start, self.light.fog_density),
                self.shadow_distance_override,
            ),
            self.shadow_map_size,
            self.last_shadow_fit.as_ref(),
        );
        self.last_shadow_fit = Some(fit);
        self.light.apply_shadow_fit(&fit);
        self.queue
            .write_buffer(&self.light_buffer, 0, bytes_of(&self.light));
        self.queue
            .write_buffer(&self.sky_buffer, 0, bytes_of(&self.sky));

        let shading = FrameShading {
            casts_shadows: self.render_settings.shadows.casts_shadows(),
            shadow_map: self.shadow_map.clone(),
            frame_group: self.frame_group.clone(),
            view_projection: self.view_projection,
            casters: Frustum::of_shadow_casters(fit.light_view_projection),
        };
        if let Some(frame) = &mut self.frame {
            frame.shading = Some(shading);
        }
    }

    /// Record a draw of `mesh` with model matrix `model` (see the Metal
    /// backend's `record_draw`), unless neither pass can see it.
    fn record_draw(&mut self, mesh: MeshHandle, model: Mat4, material: &MaterialParams) {
        self.capture_shading();
        let Some(frame) = &self.frame else {
            return;
        };
        let textured = frame.textured_pipeline;
        let Ok(entry) = self.meshes.get(mesh) else {
            return;
        };
        if entry.textured != Some(textured) {
            self.rejected_draws += 1;
            return;
        }
        let (Some(buffer), Some(bounds)) = (&entry.buffer, entry.bounds) else {
            return;
        };
        let vertex_count = entry.vertex_count;
        self.frame_counts.draws += 1;
        let world = bounds.transformed(model);
        let in_view = self.view_frustum.sees(&world);
        let casts = frame
            .shading
            .as_ref()
            .is_some_and(|shading| shading.casts_shadows && shading.casters.sees(&world));
        if !in_view && !casts {
            return;
        }
        let buffer = buffer.clone();

        let draw = DrawUniforms {
            uniforms: Uniforms {
                model_view_projection: (self.view_projection * model).to_cols_array_2d(),
                model: model.to_cols_array_2d(),
                normal_matrix: normal_matrix(model).to_cols_array_2d(),
                emissive: [
                    material.emissive[0],
                    material.emissive[1],
                    material.emissive[2],
                    material.clearcoat.max(0.0),
                ],
            },
            material: MaterialUniforms {
                base_color_factor: material.base_color,
            },
        };
        let slot = self.draws.len();
        let start = slot * UNIFORM_RING_STRIDE as usize;
        self.draw_bytes
            .resize(start + UNIFORM_RING_STRIDE as usize, 0);
        let bytes = bytes_of(&draw);
        self.draw_bytes[start..start + bytes.len()].copy_from_slice(bytes);

        let texture = textured.then(|| {
            frame
                .bound_texture
                .clone()
                .unwrap_or_else(|| self.white.mesh_group.clone())
        });
        self.draws.push(DrawRecord {
            buffer,
            vertex_count,
            in_view,
            casts,
            slot: slot as u32,
            textured,
            texture,
        });
    }

    /// Append `quad` to the frame's overlay (see the Metal backend's
    /// `record_overlay_quad`).
    fn record_overlay_quad(&mut self, quad: &OverlayQuad) {
        let mode = match quad.fill {
            OverlayFill::Solid => OVERLAY_MODE_SOLID,
            OverlayFill::Textured(t) => match self.textures.get(t.0 as usize) {
                Some(Some(texture)) if texture.srgb => OVERLAY_MODE_TEXTURED_SRGB,
                _ => OVERLAY_MODE_TEXTURED,
            },
            OverlayFill::Sdf(_) => OVERLAY_MODE_SDF,
        };
        let [x, y, w, h] = quad.rect;
        let [u0, v0, u1, v1] = quad.uv;
        let corners = [
            ([x, y], [u0, v0]),
            ([x, y + h], [u0, v1]),
            ([x + w, y + h], [u1, v1]),
            ([x, y], [u0, v0]),
            ([x + w, y + h], [u1, v1]),
            ([x + w, y], [u1, v0]),
        ];
        for (position, uv) in corners {
            self.overlay_vertices.push(OverlayVertex {
                position,
                uv,
                color: quad.color,
                mode,
            });
        }
        self.overlay_textures.push(quad.fill.texture());
    }

    /// Bin the frame's lights against `view_projection` and upload them, with
    /// the cluster header for a `width` × `height` target.
    fn upload_lights(&mut self, view_projection: Mat4, width: u32, height: u32) {
        let bins = &mut self.light_bins;
        bins.bin(&self.frame_lights, view_projection);
        self.dropped_lights += bins.dropped() as u64;
        self.frame_counts.dropped_lights += u32::try_from(bins.dropped()).unwrap_or(u32::MAX);
        let info = ClusterInfo::new(width, height, bins.lights().len());
        self.queue
            .write_buffer(&self.cluster_info_buffer, 0, bytes_of(&info));
        if !bins.lights().is_empty() {
            self.queue
                .write_buffer(&self.lights_buffer, 0, slice_bytes(bins.lights()));
            self.queue
                .write_buffer(&self.clusters_buffer, 0, slice_bytes(bins.clusters()));
            // Whole words only: an odd count's last index rides with a zero.
            let indices = bins.indices();
            if indices.len().is_multiple_of(2) {
                self.queue
                    .write_buffer(&self.indices_buffer, 0, slice_bytes(indices));
            } else {
                let mut padded = indices.to_vec();
                padded.push(0);
                self.queue
                    .write_buffer(&self.indices_buffer, 0, slice_bytes(&padded));
            }
        }
    }

    /// Upload the frame's draw uniforms, growing the buffer if it has too few
    /// slots.
    fn upload_draws(&mut self) {
        let needed = self.draws.len() as u64;
        if needed > self.draw_slots {
            let slots = needed.next_power_of_two();
            let grown = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("draws"),
                size: slots * UNIFORM_RING_STRIDE,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let old = std::mem::replace(&mut self.draw_buffer, grown);
            self.retire(Retired::Buffer(old));
            self.draw_slots = slots;
            self.draw_group = new_draw_group(&self.device, &self.pipelines, &self.draw_buffer);
        }
        if !self.draw_bytes.is_empty() {
            self.queue
                .write_buffer(&self.draw_buffer, 0, &self.draw_bytes);
        }
    }

    /// Upload the frame's overlay vertices and viewport, growing the vertex
    /// buffer if it is too small.
    fn upload_overlay(&mut self, width: u32, height: u32) {
        let needed = self.overlay_vertices.len() as u64;
        if needed == 0 {
            return;
        }
        if needed > self.overlay_capacity {
            let capacity = needed.next_power_of_two();
            let grown = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("overlay vertices"),
                size: capacity * size_of::<OverlayVertex>() as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let old = std::mem::replace(&mut self.overlay_buffer, grown);
            self.retire(Retired::Buffer(old));
            self.overlay_capacity = capacity;
        }
        self.queue
            .write_buffer(&self.overlay_buffer, 0, slice_bytes(&self.overlay_vertices));
        let viewport = [width as f32, height as f32, 0.0, 0.0];
        let bytes: Vec<u8> = viewport.iter().flat_map(|v| v.to_ne_bytes()).collect();
        self.queue
            .write_buffer(&self.overlay_uniform_buffer, 0, &bytes);
    }

    /// The MSAA colour and depth attachments for a `width` × `height` frame,
    /// rebuilt (the old ones destroyed) when the size changes.
    fn msaa_views(&mut self, width: u32, height: u32) -> (wgpu::TextureView, wgpu::TextureView) {
        if let Some(msaa) = &self.msaa {
            if (msaa.width, msaa.height) == (width, height) {
                return (msaa.color_view.clone(), msaa.depth_view.clone());
            }
        }
        let attachment = |label: &str, format: wgpu::TextureFormat| {
            self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: extent(width, height),
                mip_level_count: 1,
                sample_count: MSAA_SAMPLES,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            })
        };
        let color = attachment("MSAA colour", self.color_format);
        let depth = attachment("MSAA depth", DEPTH_FORMAT);
        let msaa = Msaa {
            width,
            height,
            color_view: color.create_view(&wgpu::TextureViewDescriptor::default()),
            depth_view: depth.create_view(&wgpu::TextureViewDescriptor::default()),
            color,
            depth,
        };
        let views = (msaa.color_view.clone(), msaa.depth_view.clone());
        if let Some(old) = self.msaa.replace(msaa) {
            self.retire(Retired::Texture(old.color));
            self.retire(Retired::Texture(old.depth));
        }
        views
    }

    /// The depth-only shadow pass: every recorded draw that can cast, from the
    /// sun into the shadow map.
    fn encode_shadow_pass(&self, encoder: &mut wgpu::CommandEncoder, shading: &FrameShading) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("shadow pass"),
            color_attachments: &[],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &shading.shadow_map,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_bind_group(0, &self.shadow_frame_group, &[]);
        let mut bound_textured = None;
        for draw in self.draws.iter().filter(|draw| draw.casts) {
            if bound_textured != Some(draw.textured) {
                pass.set_pipeline(if draw.textured {
                    &self.pipelines.shadow_textured
                } else {
                    &self.pipelines.shadow_vertex_color
                });
                bound_textured = Some(draw.textured);
            }
            pass.set_bind_group(1, &self.draw_group, &[draw_offset(draw.slot)]);
            pass.set_vertex_buffer(0, draw.buffer.slice(..));
            pass.draw(0..draw.vertex_count, 0..1);
        }
    }

    /// The scene pass: the sky, every recorded draw the camera sees lit, then
    /// the overlay, 4× MSAA resolved into `frame`'s target.
    fn encode_scene_pass(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        frame: &Frame,
        shading: &FrameShading,
        particles: &ParticleFrame,
    ) {
        let (msaa_color, msaa_depth) = self.msaa_views(frame.width, frame.height);
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("scene pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &msaa_color,
                depth_slice: None,
                resolve_target: Some(&frame.view),
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(CLEAR_COLOR),
                    store: wgpu::StoreOp::Discard,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &msaa_depth,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Discard,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });

        pass.set_pipeline(&self.pipelines.sky);
        pass.set_bind_group(0, &shading.frame_group, &[]);
        pass.draw(0..3, 0..1);

        let mut bound_textured = None;
        for draw in self.draws.iter().filter(|draw| draw.in_view) {
            if bound_textured != Some(draw.textured) {
                pass.set_pipeline(if draw.textured {
                    &self.pipelines.textured
                } else {
                    &self.pipelines.vertex_color
                });
                pass.set_bind_group(0, &shading.frame_group, &[]);
                bound_textured = Some(draw.textured);
            }
            pass.set_bind_group(1, &self.draw_group, &[draw_offset(draw.slot)]);
            if let Some(texture) = &draw.texture {
                pass.set_bind_group(2, texture, &[]);
            }
            pass.set_vertex_buffer(0, draw.buffer.slice(..));
            pass.draw(0..draw.vertex_count, 0..1);
        }

        // Particles, after the geometry they are depth-tested against and
        // before the overlay.
        if let Ok(gpu) = &self.particle_gpu {
            gpu.draw(&mut pass, &shading.frame_group, particles);
        }

        if !self.overlay_vertices.is_empty() {
            pass.set_pipeline(&self.pipelines.overlay);
            pass.set_bind_group(0, &self.overlay_group, &[]);
            pass.set_vertex_buffer(0, self.overlay_buffer.slice(..));
            // Consecutive quads sharing a texture draw as one call.
            let mut start = 0;
            while start < self.overlay_textures.len() {
                let texture = self.overlay_textures[start];
                let mut end = start + 1;
                while end < self.overlay_textures.len() && self.overlay_textures[end] == texture {
                    end += 1;
                }
                let group = texture
                    .and_then(|t| self.textures.get(t.0 as usize))
                    .and_then(Option::as_ref)
                    .map_or(&self.white.overlay_group, |t| &t.overlay_group);
                pass.set_bind_group(1, group, &[]);
                pass.draw(
                    (start * VERTS_PER_QUAD) as u32..(end * VERTS_PER_QUAD) as u32,
                    0..1,
                );
                start = end;
            }
        }
    }
}

/// In a browser, dropping a `wgpu` object frees nothing: its GPU memory goes
/// when JavaScript's garbage collector collects it, which may be much later. A
/// page that stops a game and starts another would hold both games' textures
/// and shadow map meanwhile. So a dropped renderer destroys its device, which
/// frees everything it made at once. Natively, dropping frees it already.
#[cfg(target_arch = "wasm32")]
impl Drop for WebGpuRenderer {
    fn drop(&mut self) {
        self.device.destroy();
    }
}

impl RenderDevice for WebGpuRenderer {
    fn create_mesh(&mut self, data: &MeshData<'_>) -> MeshHandle {
        let textured =
            PipelineKind::for_layout(&data.layout).map(|kind| kind == PipelineKind::Textured);
        let stride = data.layout.stride as usize;
        let empty = MeshEntry {
            buffer: None,
            vertex_count: 0,
            bounds: None,
            textured,
        };
        if stride == 0 || data.indices.is_empty() || data.vertices.len() < stride {
            return self.meshes.insert(empty);
        }
        let expanded = deindex(data.vertices, stride, data.indices);
        let max = self.device.limits().max_buffer_size;
        if expanded.is_empty() || expanded.len() as u64 > max {
            return self.meshes.insert(empty);
        }
        // A mesh with no finite position puts nothing on screen.
        let Some(bounds) = Sphere::around_positions(&expanded, stride) else {
            return self.meshes.insert(empty);
        };
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("mesh"),
            size: (expanded.len() as u64).next_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT),
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let whole = expanded.len() - expanded.len() % wgpu::COPY_BUFFER_ALIGNMENT as usize;
        self.queue.write_buffer(&buffer, 0, &expanded[..whole]);
        if whole < expanded.len() {
            let mut tail = expanded[whole..].to_vec();
            tail.resize(wgpu::COPY_BUFFER_ALIGNMENT as usize, 0);
            self.queue.write_buffer(&buffer, whole as u64, &tail);
        }
        self.meshes.insert(MeshEntry {
            buffer: Some(buffer),
            vertex_count: (expanded.len() / stride) as u32,
            bounds: Some(bounds),
            textured,
        })
    }

    /// Free the mesh and destroy its buffer (see `retire`).
    fn destroy_mesh(&mut self, handle: MeshHandle) {
        if let Ok(MeshEntry {
            buffer: Some(buffer),
            ..
        }) = self.meshes.remove(handle)
        {
            self.retire(Retired::Buffer(buffer));
        }
    }

    /// Upload a texture with a full mip chain. A zero side is treated as 1;
    /// empty `rgba8` allocates the texture (black, transparent) uploading
    /// nothing.
    ///
    /// # Panics
    /// If a side exceeds the device's `max_texture_dimension_2d`, or `rgba8` is
    /// non-empty but shorter than `4 * width * height` bytes, as the Metal
    /// backend does.
    fn create_texture(&mut self, data: &TextureData<'_>) -> TextureHandle {
        let data = TextureData {
            width: data.width.max(1),
            height: data.height.max(1),
            rgba8: data.rgba8,
            color_space: data.color_space,
        };
        let max = self.device.limits().max_texture_dimension_2d;
        assert!(
            data.width <= max && data.height <= max,
            "create_texture: {}x{} exceeds the device's {max}-texel limit",
            data.width,
            data.height
        );
        let needed = 4 * data.width as usize * data.height as usize;
        assert!(
            data.rgba8.is_empty() || data.rgba8.len() >= needed,
            "create_texture: {} bytes of RGBA8 for a {}x{} texture (needs {needed})",
            data.rgba8.len(),
            data.width,
            data.height
        );
        let entry = upload_texture(&self.device, &self.queue, &self.pipelines, &data);
        let id = self.textures.len() as u32;
        self.textures.push(Some(entry));
        TextureHandle(id)
    }

    /// Free the texture and destroy it (see `retire`).
    fn destroy_texture(&mut self, handle: TextureHandle) {
        if let Some(entry) = self
            .textures
            .get_mut(handle.0 as usize)
            .and_then(Option::take)
        {
            self.retire(Retired::Texture(entry.texture));
        }
    }

    fn create_pipeline(&mut self, desc: &PipelineDescriptor) -> PipelineHandle {
        let id = self.pipeline_kinds.len() as u32;
        self.pipeline_kinds
            .push(Some(desc.kind == PipelineKind::Textured));
        PipelineHandle(id)
    }

    fn destroy_pipeline(&mut self, handle: PipelineHandle) {
        if let Some(slot) = self.pipeline_kinds.get_mut(handle.0 as usize) {
            *slot = None;
        }
    }

    fn surface_size(&self) -> (u32, u32) {
        match &self.target {
            Target::Surface { config, .. } => (config.width, config.height),
            Target::Offscreen { texture } => (texture.width(), texture.height()),
        }
    }

    fn safe_area_insets(&self) -> [f32; 4] {
        self.safe_area
    }

    fn set_safe_area_insets(&mut self, insets: [f32; 4]) {
        self.safe_area = insets;
    }

    /// Resize a surface's drawable (an offscreen target keeps its size). The
    /// MSAA attachments follow at the next frame.
    fn resize_surface(&mut self, width: u32, height: u32, pixels_per_point: f32) {
        let frame_open = self.frame.is_some();
        if let Target::Surface {
            surface,
            config,
            reconfigure,
        } = &mut self.target
        {
            config.width = width.max(1);
            config.height = height.max(1);
            // A frame holding the surface's texture must present first.
            if frame_open {
                *reconfigure = true;
            } else {
                surface.configure(&self.device, config);
            }
        }
        if pixels_per_point.is_finite() && pixels_per_point > 0.0 {
            self.surface_scale = pixels_per_point;
        }
    }

    fn surface_scale(&self) -> f32 {
        self.surface_scale
    }

    fn frame_stats(&self) -> Option<FrameStats> {
        let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        Some(FrameStats {
            meshes: count(self.meshes.len()),
            textures: count(self.textures.iter().flatten().count()),
            ..self.frame_counts
        })
    }

    /// Apply `settings` (see the Metal backend's `set_render_settings`): the
    /// fog's reach, the shadow range, and the shadow tier, which reallocates
    /// the shadow map when its size changes.
    fn set_render_settings(&mut self, settings: &RenderSettings) {
        let scale = draw_distance_scale(settings);
        let (base_start, base_density) = self.base_fog;
        self.light.fog_start = base_start * scale;
        self.light.fog_density = base_density / scale;
        let draw_distance = shadow_distance_for_fog(self.light.fog_start, self.light.fog_density);
        self.shadow_distance_override = settings
            .shadow_distance
            .map(|fraction| fraction.clamp(0.0, 1.0) * draw_distance);
        self.light.shadow_strength = if settings.shadows.casts_shadows() {
            1.0
        } else {
            0.0
        };
        let size = shadow_map_size_for(settings.shadows).unwrap_or(SHADOW_MAP_SIZE_OFF);
        if size != self.shadow_map_size {
            let (texture, view) = new_shadow_map(&self.device, size);
            let old = std::mem::replace(&mut self.shadow_texture, texture);
            self.retire(Retired::Texture(old));
            self.shadow_map = view;
            self.shadow_map_size = size;
            self.frame_group = new_frame_group(
                &self.device,
                &self.pipelines,
                [
                    &self.light_buffer,
                    &self.sky_buffer,
                    &self.cluster_info_buffer,
                    &self.lights_buffer,
                    &self.clusters_buffer,
                    &self.indices_buffer,
                ],
                &self.shadow_map,
            );
        }
        self.render_settings = *settings;
    }
}

impl FrameRecorder for WebGpuRenderer {
    /// Open a frame. A second call while one is open is a no-op; a frame whose
    /// surface cannot give a texture is skipped (every call until `submit` is
    /// then ignored).
    fn begin_frame(&mut self) {
        if self.frame.is_some() {
            return;
        }
        let Some((surface_texture, view, width, height)) = self.acquire_target() else {
            return;
        };
        self.draws.clear();
        self.draw_bytes.clear();
        self.overlay_vertices.clear();
        self.overlay_textures.clear();
        self.frame_lights.clear();
        self.frame_counts = FrameStats::default();
        self.frame = Some(Frame {
            surface_texture,
            view,
            width,
            height,
            textured_pipeline: false,
            bound_texture: None,
            shading: None,
        });
    }

    fn set_view_projection(&mut self, view_proj: Mat4) {
        self.view_projection = view_proj;
        self.view_frustum = Frustum::of_view_projection(view_proj);
    }

    fn set_camera_position(&mut self, position: Vec3) {
        self.camera_position = position;
    }

    fn set_sun_sky(&mut self, sun: &SunSky) {
        self.light.apply_sun_sky(sun);
    }

    fn set_atmosphere(&mut self, atmosphere: &Atmosphere) {
        self.atmosphere = atmosphere.sanitized();
    }

    fn add_light(&mut self, light: &Light) {
        if self.frame.is_none() {
            return;
        }
        if !light.is_valid() {
            self.rejected_lights += 1;
        } else if self.frame_lights.len() >= MAX_LIGHTS {
            self.dropped_lights += 1;
            self.frame_counts.lights += 1;
            self.frame_counts.dropped_lights += 1;
        } else {
            self.frame_lights.push(*light);
            self.frame_counts.lights += 1;
        }
    }

    fn set_pipeline(&mut self, handle: PipelineHandle) {
        let Some(Some(textured)) = self.pipeline_kinds.get(handle.0 as usize).copied() else {
            return;
        };
        if let Some(frame) = &mut self.frame {
            frame.textured_pipeline = textured;
        }
    }

    fn bind_texture(&mut self, handle: TextureHandle) {
        let Some(frame) = &mut self.frame else {
            return;
        };
        if let Some(Some(texture)) = self.textures.get(handle.0 as usize) {
            frame.bound_texture = Some(texture.mesh_group.clone());
        }
    }

    fn draw_mesh(&mut self, mesh: MeshHandle, transform: &Transform, material: &MaterialParams) {
        self.record_draw(mesh, transform.to_matrix(), material);
    }

    fn draw_mesh_matrix(&mut self, mesh: MeshHandle, model: Mat4, material: &MaterialParams) {
        self.record_draw(mesh, model, material);
    }

    fn draw_overlay_quad(&mut self, quad: &OverlayQuad) {
        if self.frame.is_none() {
            return;
        }
        self.record_overlay_quad(quad);
        self.frame_counts.overlay_quads += 1;
    }

    /// Encode and submit the frame, and present it to a surface. Never waits
    /// for the GPU; [`read_pixels`](WebGpuRenderer::read_pixels) does.
    fn submit(&mut self) {
        self.capture_shading();
        let Some(frame) = self.frame.take() else {
            return;
        };
        let shading = frame.shading.clone().expect("captured above");
        self.upload_lights(shading.view_projection, frame.width, frame.height);
        self.upload_draws();
        self.upload_overlay(frame.width, frame.height);
        let particles = self.particles.take_frame();
        if let Ok(gpu) = &self.particle_gpu {
            gpu.upload(
                &self.queue,
                &particles,
                shading.view_projection,
                self.light.camera_position,
            );
        }

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("frame"),
            });
        if shading.casts_shadows {
            self.encode_shadow_pass(&mut encoder, &shading);
        }
        if let Ok(gpu) = &self.particle_gpu {
            gpu.encode_compute(&mut encoder, &particles);
        }
        self.encode_scene_pass(&mut encoder, &frame, &shading, &particles);
        self.queue.submit([encoder.finish()]);
        // What the frame's draws may have used can go now it is submitted.
        for retired in self.retired.drain(..) {
            retired.destroy();
        }
        let count = |pass: fn(&DrawRecord) -> bool| {
            u32::try_from(self.draws.iter().filter(|draw| pass(draw)).count()).unwrap_or(u32::MAX)
        };
        // No draw casts in a frame without shadows.
        self.pass_draws = (count(|draw| draw.in_view), count(|draw| draw.casts));
        if let Some(texture) = frame.surface_texture {
            self.queue.present(texture);
        }
        if let Target::Surface {
            surface,
            config,
            reconfigure,
        } = &mut self.target
        {
            if std::mem::take(reconfigure) {
                surface.configure(&self.device, config);
            }
        }
        self.overlay_vertices.clear();
        self.overlay_textures.clear();
        self.submitted_frames += 1;
    }
}

impl ParticleSystem for WebGpuRenderer {
    fn create_emitter(&mut self, params: &EmitterParams) -> EmitterHandle {
        self.particles.create(params)
    }

    fn set_emitter(&mut self, emitter: EmitterHandle, params: &EmitterParams) {
        self.particles.set(emitter, params);
    }

    fn destroy_emitter(&mut self, emitter: EmitterHandle) {
        self.particles.destroy(emitter);
    }

    fn place_emitter(&mut self, emitter: EmitterHandle, transform: &Transform, velocity: Vec3) {
        self.particles
            .place(emitter, transform.position, transform.rotation, velocity);
    }

    fn emit(&mut self, emitter: EmitterHandle, count: u32) {
        self.particles.emit(emitter, count);
    }

    fn advance_particles(&mut self, dt: f32) {
        self.particles.advance(dt);
    }

    fn shift_particles(&mut self, offset: Vec3) {
        self.particles.shift(offset);
    }
}

/// A high-performance adapter, able to present to `surface` if given.
async fn request_adapter(
    instance: &wgpu::Instance,
    surface: Option<&wgpu::Surface<'_>>,
) -> Result<wgpu::Adapter, WebGpuError> {
    instance
        .request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: surface,
            apply_limit_buckets: false,
        })
        .await
        .map_err(|e| WebGpuError::NoAdapter(e.to_string()))
}

/// The device, its queue, and whether it clamps depth per fragment
/// (`DEPTH_CLIP_CONTROL`, asked for when the adapter has it).
async fn request_device(
    adapter: &wgpu::Adapter,
) -> Result<(wgpu::Device, wgpu::Queue, bool), WebGpuError> {
    let depth_clip_control = adapter
        .features()
        .contains(wgpu::Features::DEPTH_CLIP_CONTROL);
    let required_features = if depth_clip_control {
        wgpu::Features::DEPTH_CLIP_CONTROL
    } else {
        wgpu::Features::empty()
    };
    let (device, queue) = adapter
        .request_device(&wgpu::DeviceDescriptor {
            label: Some("stickshift"),
            required_features,
            // WebGPU's defaults, which every WebGPU device offers: 8192-texel
            // textures (the 4096 shadow map fits) and 8 storage buffers per
            // stage (the lights take 3).
            required_limits: wgpu::Limits::default(),
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
        })
        .await
        .map_err(|e| WebGpuError::NoDevice(e.to_string()))?;
    Ok((device, queue, depth_clip_control))
}

/// Upload `data` with its full mip chain, and bind it for both samplers.
fn upload_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    pipelines: &Pipelines,
    data: &TextureData<'_>,
) -> TextureEntry {
    let srgb = data.color_space == ColorSpace::Srgb;
    let format = if srgb {
        wgpu::TextureFormat::Rgba8UnormSrgb
    } else {
        wgpu::TextureFormat::Rgba8Unorm
    };
    let levels = mips::level_count(data.width, data.height);
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("texture"),
        size: extent(data.width, data.height),
        mip_level_count: levels,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    if !data.rgba8.is_empty() {
        let base = &data.rgba8[..4 * data.width as usize * data.height as usize];
        let write = |level: u32, width: u32, height: u32, bytes: &[u8]| {
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &texture,
                    mip_level: level,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                bytes,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(4 * width),
                    rows_per_image: Some(height),
                },
                extent(width, height),
            );
        };
        write(0, data.width, data.height, base);
        for (level, (width, height, bytes)) in
            mips::lower_levels(data.width, data.height, base, srgb)
                .into_iter()
                .enumerate()
        {
            write(level as u32 + 1, width, height, &bytes);
        }
    }
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let group = |sampler: &wgpu::Sampler| {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("texture"),
            layout: &pipelines.texture_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(sampler),
                },
            ],
        })
    };
    TextureEntry {
        mesh_group: group(&pipelines.mesh_sampler),
        overlay_group: group(&pipelines.overlay_sampler),
        texture,
        srgb,
    }
}

/// A `size`² shadow map, rendered into by the shadow pass and read by the lit
/// shaders, and its view.
fn new_shadow_map(device: &wgpu::Device, size: u32) -> (wgpu::Texture, wgpu::TextureView) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("shadow map"),
        size: extent(size, size),
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: DEPTH_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    (texture, view)
}

/// The frame's bind group: the light block, sky effects, cluster header,
/// lights, clusters and light indices (`buffers`, in that order), and the
/// shadow map.
fn new_frame_group(
    device: &wgpu::Device,
    pipelines: &Pipelines,
    buffers: [&wgpu::Buffer; 6],
    shadow_map: &wgpu::TextureView,
) -> wgpu::BindGroup {
    let [light, sky, cluster_info, lights, clusters, indices] = buffers;
    fn entry(binding: u32, buffer: &wgpu::Buffer) -> wgpu::BindGroupEntry<'_> {
        wgpu::BindGroupEntry {
            binding,
            resource: buffer.as_entire_binding(),
        }
    }
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("frame"),
        layout: &pipelines.frame_layout,
        entries: &[
            entry(0, light),
            entry(1, sky),
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(shadow_map),
            },
            entry(3, cluster_info),
            entry(4, lights),
            entry(5, clusters),
            entry(6, indices),
        ],
    })
}

/// The draw bind group over `buffer`: one draw's uniforms, at a dynamic offset.
fn new_draw_group(
    device: &wgpu::Device,
    pipelines: &Pipelines,
    buffer: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("draws"),
        layout: &pipelines.draw_layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer,
                offset: 0,
                size: wgpu::BufferSize::new(size_of::<DrawUniforms>() as u64),
            }),
        }],
    })
}

/// The dynamic offset of draw slot `slot`.
fn draw_offset(slot: u32) -> u32 {
    slot * UNIFORM_RING_STRIDE as u32
}

/// A 2D extent.
fn extent(width: u32, height: u32) -> wgpu::Extent3d {
    wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    }
}

/// The draw-distance scale `settings` ask for, or 1 if it is not a positive
/// finite number.
fn draw_distance_scale(settings: &RenderSettings) -> f32 {
    let scale = settings.draw_distance_scale;
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}
