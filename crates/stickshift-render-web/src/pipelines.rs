// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! The bind-group layouts, render pipelines and samplers, built once.
//!
//! Each mirrors one of the Metal backend's pipeline states: the same vertex
//! layouts (from the seam's [`PipelineKind::vertex_layout`]), depth tests,
//! blends and sample counts, so the two backends rasterize alike.

use std::num::NonZeroU64;

use stickshift_render_api::{PipelineKind, VertexFormat, VertexLayout};

use crate::pod::{DrawUniforms, OverlayVertex};

/// The scene pass's MSAA sample count (the Metal backend's `MSAA_SAMPLE_COUNT`).
pub(crate) const MSAA_SAMPLES: u32 = 4;

/// The depth format of the scene pass and of the shadow map.
pub(crate) const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

/// The scene shaders: the colour-management prelude, then `scene.wgsl`.
const SCENE_SOURCE: &str = concat!(
    include_str!("../shaders/common.wgsl"),
    include_str!("../shaders/scene.wgsl")
);

/// The overlay shaders: the colour-management prelude, then `overlay.wgsl`.
const OVERLAY_SOURCE: &str = concat!(
    include_str!("../shaders/common.wgsl"),
    include_str!("../shaders/overlay.wgsl")
);

/// Every pipeline and the layouts and samplers they share.
pub(crate) struct Pipelines {
    /// Group 0 of the sky and lit pipelines: the frame.
    pub frame_layout: wgpu::BindGroupLayout,
    /// Group 0 of the shadow pass: the light block alone.
    pub shadow_frame_layout: wgpu::BindGroupLayout,
    /// Group 1 of the lit and shadow pipelines: one draw, at a dynamic offset.
    pub draw_layout: wgpu::BindGroupLayout,
    /// A texture and its sampler: group 2 of the textured pipeline, group 1 of
    /// the overlay.
    pub texture_layout: wgpu::BindGroupLayout,
    /// Group 0 of the overlay: the viewport size.
    pub overlay_layout: wgpu::BindGroupLayout,
    pub sky: wgpu::RenderPipeline,
    pub vertex_color: wgpu::RenderPipeline,
    pub textured: wgpu::RenderPipeline,
    pub shadow_vertex_color: wgpu::RenderPipeline,
    pub shadow_textured: wgpu::RenderPipeline,
    pub overlay: wgpu::RenderPipeline,
    /// Trilinear and repeating, for base-colour textures.
    pub mesh_sampler: wgpu::Sampler,
    /// Bilinear, clamped and base level only, for the overlay's atlases: SDF
    /// glyphs must not wrap into their neighbours.
    pub overlay_sampler: wgpu::Sampler,
}

impl Pipelines {
    /// Build every pipeline for colour targets of `color_format`.
    /// `depth_clip_control` says the device can clamp the shadow pass's depth
    /// per fragment; without it the shader clamps per vertex.
    pub fn new(
        device: &wgpu::Device,
        color_format: wgpu::TextureFormat,
        depth_clip_control: bool,
    ) -> Self {
        let scene = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene shaders"),
            source: wgpu::ShaderSource::Wgsl(SCENE_SOURCE.into()),
        });
        let overlay_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("overlay shaders"),
            source: wgpu::ShaderSource::Wgsl(OVERLAY_SOURCE.into()),
        });

        let fragment = wgpu::ShaderStages::FRAGMENT;
        let frame_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("frame"),
            entries: &[
                uniform_entry(0, fragment, 256, false),
                uniform_entry(1, fragment, 48, false),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: fragment,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                uniform_entry(3, fragment, 32, false),
                storage_entry(4),
                storage_entry(5),
                storage_entry(6),
            ],
        });
        let shadow_frame_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("shadow frame"),
                entries: &[uniform_entry(0, wgpu::ShaderStages::VERTEX, 256, false)],
            });
        let draw_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("draw"),
            entries: &[uniform_entry(
                0,
                wgpu::ShaderStages::VERTEX_FRAGMENT,
                size_of::<DrawUniforms>() as u64,
                true,
            )],
        });
        let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("texture"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: fragment,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: fragment,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let overlay_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("overlay"),
            entries: &[uniform_entry(0, wgpu::ShaderStages::VERTEX, 16, false)],
        });

        let layout = |label: &str, groups: &[&wgpu::BindGroupLayout]| {
            let groups: Vec<_> = groups.iter().map(|g| Some(*g)).collect();
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &groups,
                immediate_size: 0,
            })
        };
        let sky_layout = layout("sky", &[&frame_layout]);
        let vertex_color_layout = layout("vertex colour", &[&frame_layout, &draw_layout]);
        let textured_layout = layout("textured", &[&frame_layout, &draw_layout, &texture_layout]);
        let shadow_layout = layout("shadow", &[&shadow_frame_layout, &draw_layout]);
        let overlay_pipeline_layout = layout("overlay", &[&overlay_layout, &texture_layout]);

        // The scene pass: 4x MSAA colour and depth.
        let msaa = wgpu::MultisampleState {
            count: MSAA_SAMPLES,
            mask: !0,
            alpha_to_coverage_enabled: false,
        };
        let opaque = [Some(wgpu::ColorTargetState {
            format: color_format,
            blend: None,
            write_mask: wgpu::ColorWrites::ALL,
        })];

        let vertex_color_attributes = attributes(&PipelineKind::VertexColor.vertex_layout());
        let textured_attributes = attributes(&PipelineKind::Textured.vertex_layout());
        let buffer = |layout: &VertexLayout, attributes| wgpu::VertexBufferLayout {
            array_stride: u64::from(layout.stride),
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes,
        };
        let vertex_color_buffer = [Some(buffer(
            &PipelineKind::VertexColor.vertex_layout(),
            &vertex_color_attributes,
        ))];
        let textured_buffer = [Some(buffer(
            &PipelineKind::Textured.vertex_layout(),
            &textured_attributes,
        ))];

        let lit = |label: &str,
                   pipeline_layout: &wgpu::PipelineLayout,
                   vertex: &str,
                   fragment: &str,
                   buffers: &[Option<wgpu::VertexBufferLayout<'_>>]| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &scene,
                    entry_point: Some(vertex),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers,
                },
                // No culling, as on Metal: single-sided geometry (a road, a
                // backdrop) draws from both sides.
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: Some(scene_depth(true, wgpu::CompareFunction::Less)),
                multisample: msaa,
                fragment: Some(wgpu::FragmentState {
                    module: &scene,
                    entry_point: Some(fragment),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &opaque,
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let vertex_color = lit(
            "vertex colour",
            &vertex_color_layout,
            "vertex_main",
            "fragment_main",
            &vertex_color_buffer,
        );
        let textured = lit(
            "textured",
            &textured_layout,
            "textured_vertex_main",
            "textured_fragment_main",
            &textured_buffer,
        );

        // The sky: a fullscreen triangle first, never tested or written.
        let sky = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("sky"),
            layout: Some(&sky_layout),
            vertex: wgpu::VertexState {
                module: &scene,
                entry_point: Some("sky_vertex_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(scene_depth(false, wgpu::CompareFunction::Always)),
            multisample: msaa,
            fragment: Some(wgpu::FragmentState {
                module: &scene,
                entry_point: Some("sky_fragment_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &opaque,
            }),
            multiview_mask: None,
            cache: None,
        });

        // The shadow pass: depth only, no culling (single-sided geometry casts
        // too), depth clamped rather than clipped so a caster nearer the sun
        // than the fitted near plane still casts.
        let clamp_constants = [(
            "CLAMP_SHADOW_DEPTH",
            if depth_clip_control { 0.0 } else { 1.0 },
        )];
        let shadow = |label: &str, buffers: &[Option<wgpu::VertexBufferLayout<'_>>]| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&shadow_layout),
                vertex: wgpu::VertexState {
                    module: &scene,
                    entry_point: Some("shadow_vertex_main"),
                    compilation_options: wgpu::PipelineCompilationOptions {
                        constants: &clamp_constants,
                        ..Default::default()
                    },
                    buffers,
                },
                primitive: wgpu::PrimitiveState {
                    unclipped_depth: depth_clip_control,
                    ..Default::default()
                },
                depth_stencil: Some(scene_depth(true, wgpu::CompareFunction::Less)),
                multisample: wgpu::MultisampleState::default(),
                fragment: None,
                multiview_mask: None,
                cache: None,
            })
        };
        // Casters read the position alone, at each layout's stride.
        let position = |kind: PipelineKind| {
            let layout = kind.vertex_layout();
            let only_position = VertexLayout::new(
                layout.stride,
                layout
                    .attributes
                    .iter()
                    .filter(|a| a.location == 0)
                    .copied()
                    .collect(),
            );
            (layout.stride, attributes(&only_position))
        };
        let (vertex_color_stride, vertex_color_position) = position(PipelineKind::VertexColor);
        let (textured_stride, textured_position) = position(PipelineKind::Textured);
        let shadow_vertex_color = shadow(
            "shadow (vertex colour)",
            &[Some(wgpu::VertexBufferLayout {
                array_stride: u64::from(vertex_color_stride),
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &vertex_color_position,
            })],
        );
        let shadow_textured = shadow(
            "shadow (textured)",
            &[Some(wgpu::VertexBufferLayout {
                array_stride: u64::from(textured_stride),
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &textured_position,
            })],
        );

        // The overlay: alpha blended over the scene, in record order.
        let overlay_attributes = wgpu::vertex_attr_array![
            0 => Float32x2,
            1 => Float32x2,
            2 => Float32x4,
            3 => Float32,
        ];
        let overlay = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("overlay"),
            layout: Some(&overlay_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &overlay_module,
                entry_point: Some("overlay_vertex_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: size_of::<OverlayVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &overlay_attributes,
                })],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(scene_depth(false, wgpu::CompareFunction::Always)),
            multisample: msaa,
            fragment: Some(wgpu::FragmentState {
                module: &overlay_module,
                entry_point: Some("overlay_fragment_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: color_format,
                    blend: Some(wgpu::BlendState {
                        color: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::SrcAlpha,
                            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                            operation: wgpu::BlendOperation::Add,
                        },
                        alpha: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::One,
                            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                            operation: wgpu::BlendOperation::Add,
                        },
                    }),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });

        let mesh_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("base colour"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        let overlay_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("overlay atlas"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            // Metal's overlay sampler is not mipmapped: the base level only.
            lod_max_clamp: 0.0,
            ..Default::default()
        });

        Self {
            frame_layout,
            shadow_frame_layout,
            draw_layout,
            texture_layout,
            overlay_layout,
            sky,
            vertex_color,
            textured,
            shadow_vertex_color,
            shadow_textured,
            overlay,
            mesh_sampler,
            overlay_sampler,
        }
    }
}

/// The scene pass's depth state: `write` or not, tested by `compare`.
pub(crate) fn scene_depth(write: bool, compare: wgpu::CompareFunction) -> wgpu::DepthStencilState {
    wgpu::DepthStencilState {
        format: DEPTH_FORMAT,
        depth_write_enabled: Some(write),
        depth_compare: Some(compare),
        stencil: wgpu::StencilState::default(),
        bias: wgpu::DepthBiasState::default(),
    }
}

/// A uniform-buffer entry of `size` bytes.
pub(crate) fn uniform_entry(
    binding: u32,
    visibility: wgpu::ShaderStages,
    size: u64,
    dynamic: bool,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: dynamic,
            min_binding_size: NonZeroU64::new(size),
        },
        count: None,
    }
}

/// A read-only storage-buffer entry for the fragment stage.
fn storage_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: true },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

/// A storage-buffer entry for `visibility`, read-only or read-write.
pub(crate) fn buffer_entry(
    binding: u32,
    visibility: wgpu::ShaderStages,
    read_only: bool,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

/// `layout`'s attributes as wgpu's.
fn attributes(layout: &VertexLayout) -> Vec<wgpu::VertexAttribute> {
    layout
        .attributes
        .iter()
        .map(|a| wgpu::VertexAttribute {
            format: match a.format {
                VertexFormat::Float32 => wgpu::VertexFormat::Float32,
                VertexFormat::Float32x2 => wgpu::VertexFormat::Float32x2,
                VertexFormat::Float32x3 => wgpu::VertexFormat::Float32x3,
                VertexFormat::Float32x4 => wgpu::VertexFormat::Float32x4,
            },
            offset: u64::from(a.offset),
            shader_location: a.location,
        })
        .collect()
}
