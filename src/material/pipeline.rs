use bytemuck::{Pod, Zeroable};
use eframe::{
    egui::{self, epaint::PaintCallbackInfo},
    egui_wgpu::{self, Callback, CallbackTrait},
    wgpu,
};

use super::CleanPlate;
use crate::model::Dock;

const PRELUDE: &str = include_str!("prelude.wgsl");
pub(super) const DEBUG_SHADER: &str = include_str!("debug.wgsl");

/// 插件 API 1 的 uniform 布局。修改字段时同步核对 prelude 的偏移测试。
#[repr(C, align(16))]
#[derive(Clone, Copy, Default, Pod, Zeroable)]
pub(super) struct Frame {
    pub capture: [f32; 4],
    pub body: [f32; 4],
    pub shape: [f32; 4],
    pub notch: [f32; 4],
    pub env: [f32; 4],
    pub tint: [f32; 4],
    pub tex: [f32; 4],
    pub count: [u32; 4],
    pub ctl_rect: [[f32; 4]; 16],
    pub ctl_shape: [[f32; 4]; 16],
    pub ctl_spring: [[f32; 4]; 16],
    pub params: [[f32; 4]; 8],
    pub motion: [f32; 4],
}

const FRAME_SIZE: u64 = size_of::<Frame>() as u64;

impl Frame {
    fn uniform_bytes(&mut self) -> &[u8] {
        self.notch[3] = 0.0;
        self.count[2..].fill(0);
        self.motion[3] = 0.0;
        bytemuck::bytes_of(self)
    }
}

pub(super) struct Pipeline {
    device: wgpu::Device,
    queue: wgpu::Queue,
    render: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    uniform: wgpu::Buffer,
    sampler: wgpu::Sampler,
    backdrop: Option<BackdropTexture>,
}

struct BackdropTexture {
    texture: wgpu::Texture,
    bind: wgpu::BindGroup,
    revision: Option<u64>,
}

impl Pipeline {
    pub(super) fn new(state: &egui_wgpu::RenderState, shader: &str) -> Result<Self, String> {
        let source = format!("{PRELUDE}\n{shader}");
        validate_shader(&source)?;
        let device = &state.device;
        with_error_scopes(device, || {
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("material shader"),
                source: wgpu::ShaderSource::Wgsl(source.into()),
            });
            let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("material binds"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: wgpu::BufferSize::new(FRAME_SIZE),
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 2,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                ],
            });
            let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("material pipeline layout"),
                bind_group_layouts: &[&layout],
                push_constant_ranges: &[],
            });
            let constants = [(
                "daozai_srgb_target".to_owned(),
                f64::from(u8::from(state.target_format.is_srgb())),
            )]
            .into_iter()
            .collect();
            let render = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("material pipeline"),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("daozai_vs"),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("daozai_fs"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: state.target_format,
                        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: wgpu::PipelineCompilationOptions {
                        constants: &constants,
                        ..Default::default()
                    },
                }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                multiview: None,
                cache: None,
            });
            let uniform = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("material uniforms"),
                size: FRAME_SIZE,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("material backdrop sampler"),
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            });
            Self {
                device: device.clone(),
                queue: state.queue.clone(),
                render,
                layout,
                uniform,
                sampler,
                backdrop: None,
            }
        })
    }

    pub(super) fn clear_backdrop(&mut self) {
        self.backdrop = None;
    }

    pub(super) fn callback(
        &mut self,
        rect: egui::Rect,
        mut frame: Frame,
        plate: Option<&CleanPlate>,
        dock: Dock,
    ) -> Result<egui::Shape, String> {
        let (width, height, pixels, revision) = if let Some(plate) = plate {
            let screen = plate.geometry.screen;
            let width = u32::try_from(screen.width).map_err(|_| "底片宽度无效")?;
            let height = u32::try_from(screen.height).map_err(|_| "底片高度无效")?;
            (width, height, plate.bgra.as_slice(), plate.revision)
        } else {
            // 透镜等底片时也能画反光，透明占位纹理满足同一套绑定。
            (1, 1, &[0, 0, 0, 0][..], 0)
        };
        let limit = self.device.limits().max_texture_dimension_2d;
        let bytes = (width as usize)
            .checked_mul(height as usize)
            .and_then(|area| area.checked_mul(4));
        if width == 0
            || height == 0
            || width > limit
            || height > limit
            || bytes != Some(pixels.len())
        {
            return Err("底片尺寸或数据长度无效".into());
        }
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        if self
            .backdrop
            .as_ref()
            .is_none_or(|entry| entry.texture.size() != size)
        {
            self.backdrop = Some(with_error_scopes(&self.device, || {
                self.make_backdrop(size)
            })?);
        }
        let backdrop = self.backdrop.as_mut().unwrap();
        let [w, h] = [width as f32, height as f32];
        frame.tex = [w, h, w, h];
        frame.count[1] = dock_code(dock);
        with_error_scopes(&self.device, || {
            if backdrop.revision != Some(revision) {
                self.queue.write_texture(
                    backdrop.texture.as_image_copy(),
                    pixels,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(width * 4),
                        rows_per_image: Some(height),
                    },
                    size,
                );
            }
            self.queue
                .write_buffer(&self.uniform, 0, frame.uniform_bytes());
        })?;
        backdrop.revision = Some(revision);
        Ok(egui::Shape::Callback(Callback::new_paint_callback(
            rect,
            MaterialCallback {
                render: self.render.clone(),
                bind: backdrop.bind.clone(),
            },
        )))
    }

    fn make_backdrop(&self, size: wgpu::Extent3d) -> BackdropTexture {
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("material backdrop"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("material bind group"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        BackdropTexture {
            texture,
            bind,
            revision: None,
        }
    }
}

fn dock_code(dock: Dock) -> u32 {
    match dock {
        Dock::Top => 0,
        Dock::Left => 1,
        Dock::Right => 2,
        Dock::Bottom => 3,
    }
}

#[cfg(feature = "sdk-js")]
pub(crate) fn validate_plugin_shader(shader: &str) -> Result<(), String> {
    validate_shader(&format!("{PRELUDE}\n{shader}")).map(|_| ())
}

fn validate_shader(source: &str) -> Result<wgpu::naga::Module, String> {
    use wgpu::naga::{front::wgsl, valid};

    let module = wgsl::parse_str(source).map_err(|error| error.emit_to_string(source))?;
    if module.entry_points.len() != 2 {
        return Err("材质不得声明 @vertex、@fragment 或 @compute 入口".into());
    }
    // 检查所有声明，未被入口使用的资源也必须符合材质接口。
    for (handle, variable) in module.global_variables.iter() {
        if let Some(binding) = &variable.binding {
            let span = module.global_variables.get_span(handle).to_range();
            if span.is_none_or(|span| span.end > PRELUDE.len()) {
                return Err(format!(
                    "材质声明了接口以外的 @group({}) @binding({})",
                    binding.group, binding.binding
                ));
            }
        }
    }
    valid::Validator::new(valid::ValidationFlags::all(), valid::Capabilities::empty())
        .validate(&module)
        .map_err(|error| error.emit_to_string(source))?;
    Ok(module)
}

fn with_error_scopes<T>(device: &wgpu::Device, op: impl FnOnce() -> T) -> Result<T, String> {
    use wgpu::ErrorFilter;

    let filters = [
        ErrorFilter::Validation,
        ErrorFilter::Internal,
        ErrorFilter::OutOfMemory,
    ];
    for filter in filters {
        device.push_error_scope(filter);
    }
    let value = op();
    let mut error = None;
    for _ in filters {
        let caught = pollster::block_on(device.pop_error_scope());
        error = error.or(caught);
    }
    match error {
        Some(caught) => Err(caught.to_string()),
        None => Ok(value),
    }
}

struct MaterialCallback {
    render: wgpu::RenderPipeline,
    bind: wgpu::BindGroup,
}

impl CallbackTrait for MaterialCallback {
    fn paint(
        &self,
        _: PaintCallbackInfo,
        pass: &mut wgpu::RenderPass<'static>,
        _: &egui_wgpu::CallbackResources,
    ) {
        pass.set_pipeline(&self.render);
        pass.set_bind_group(0, &self.bind, &[]);
        pass.draw(0..3, 0..1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{align_of, offset_of};

    const LIQUID_GLASS_SHADER: &str =
        include_str!("../../spike/examples/liquid-glass/material.wgsl");

    #[test]
    fn liquid_glass_shader_validates_with_the_material_prelude() {
        validate_shader(&format!("{PRELUDE}\n{LIQUID_GLASS_SHADER}")).unwrap();
    }

    #[test]
    fn built_in_lens_shader_validates_with_the_material_prelude() {
        validate_shader(&format!("{PRELUDE}\n{}", super::super::GLASS_LENS_SHADER)).unwrap();
    }

    #[test]
    fn debug_shader_validates_and_matches_rust_frame_layout() {
        let module = validate_shader(&format!("{PRELUDE}\n{DEBUG_SHADER}")).unwrap();
        let frame_type = module
            .types
            .iter()
            .find(|(_, ty)| ty.name.as_deref() == Some("Frame"))
            .unwrap()
            .1;
        let wgpu::naga::TypeInner::Struct { members, span } = &frame_type.inner else {
            panic!("Frame 必须是 WGSL 结构体");
        };
        let rust = [
            ("capture", offset_of!(Frame, capture)),
            ("body", offset_of!(Frame, body)),
            ("shape", offset_of!(Frame, shape)),
            ("notch", offset_of!(Frame, notch)),
            ("env", offset_of!(Frame, env)),
            ("tint", offset_of!(Frame, tint)),
            ("tex", offset_of!(Frame, tex)),
            ("count", offset_of!(Frame, count)),
            ("ctl_rect", offset_of!(Frame, ctl_rect)),
            ("ctl_shape", offset_of!(Frame, ctl_shape)),
            ("ctl_spring", offset_of!(Frame, ctl_spring)),
            ("params", offset_of!(Frame, params)),
            ("motion", offset_of!(Frame, motion)),
        ];
        assert_eq!(align_of::<Frame>(), 16);
        assert_eq!(offset_of!(Frame, motion), 1024);
        assert_eq!(size_of::<Frame>(), 1040);
        assert_eq!(*span as usize, size_of::<Frame>());
        assert_eq!(members.len(), rust.len());
        for (member, (name, offset)) in members.iter().zip(rust) {
            assert_eq!(member.name.as_deref(), Some(name));
            assert_eq!(member.offset as usize, offset, "{name}");
            assert_eq!(offset % 16, 0, "{name}");
        }
    }

    #[test]
    fn malformed_material_returns_an_error() {
        for invalid in [
            "fn material(i : MaterialIn) -> vec4<f32> { return ; }",
            "fn material(i : MaterialIn) -> vec3<f32> { return vec3<f32>(0.0); }",
        ] {
            assert!(validate_shader(&format!("{PRELUDE}\n{invalid}")).is_err());
        }
    }

    #[test]
    fn material_rejects_binding_outside_the_interface_even_when_unused() {
        for (group, binding) in [(0, 3), (1, 0), (0, 0)] {
            for result in ["extra", "vec4<f32>(0.0)"] {
                let source = format!(
                    "{PRELUDE}\n@group({group}) @binding({binding}) var<uniform> extra : vec4<f32>;\n\
                    fn material(i : MaterialIn) -> vec4<f32> {{ return {result}; }}"
                );
                let error = validate_shader(&source).expect_err("接口外的资源声明应被拒绝");
                assert!(
                    error.contains(&format!("@group({group}) @binding({binding})")),
                    "{error}"
                );
            }
        }
    }

    #[test]
    fn material_rejects_plugin_entry_points() {
        for entry in [
            "@vertex fn extra() -> @builtin(position) vec4<f32> { return vec4<f32>(0.0); }",
            "@fragment fn extra() -> @location(0) vec4<f32> { return vec4<f32>(0.0); }",
            "@compute @workgroup_size(1) fn extra() {}",
        ] {
            let error = validate_shader(&format!("{PRELUDE}\n{DEBUG_SHADER}\n{entry}"))
                .expect_err("插件入口应被拒绝");
            assert!(error.contains("材质不得声明"), "{error}");
        }
        validate_shader(&format!(
            "{PRELUDE}\n{DEBUG_SHADER}\n/* @vertex @binding(3) */"
        ))
        .unwrap();
    }

    #[test]
    fn material_uniform_reserved_fields_are_zero_on_upload() {
        let mut frame = Frame {
            notch: [4.0, 8.0, 1.0, 99.0],
            count: [7, 3, 13, 15],
            motion: [-1.0, 0.75, 0.36, 31.0],
            ..Default::default()
        };
        let uploaded = bytemuck::from_bytes::<Frame>(frame.uniform_bytes());
        assert_eq!(uploaded.notch, [4.0, 8.0, 1.0, 0.0]);
        assert_eq!(uploaded.count, [7, 3, 0, 0]);
        assert_eq!(uploaded.motion, [-1.0, 0.75, 0.36, 0.0]);
    }

    const SIDE: u32 = 64;

    fn dx12_state() -> egui_wgpu::RenderState {
        let mut config = egui_wgpu::WgpuConfiguration::default();
        let egui_wgpu::WgpuSetup::CreateNew(setup) = &mut config.wgpu_setup else {
            unreachable!();
        };
        setup.instance_descriptor.backends = wgpu::Backends::DX12;
        let instance = wgpu::Instance::new(&setup.instance_descriptor);
        pollster::block_on(egui_wgpu::RenderState::create(
            &config, &instance, None, None, 1, false,
        ))
        .unwrap()
    }

    fn render_pixels(
        state: &egui_wgpu::RenderState,
        capture: egui::Rect,
        shape: egui::Shape,
    ) -> Vec<u8> {
        let size = wgpu::Extent3d {
            width: capture.width() as u32,
            height: capture.height() as u32,
            depth_or_array_layers: 1,
        };
        let target = state.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: state.target_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&Default::default());
        let staging = state.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: (size.width * size.height * 4) as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let mut encoder = state.device.create_command_encoder(&Default::default());
        // 让 egui 的实际 paint 回调负责设置 viewport、绑定和绘制。
        let paint = [egui::ClippedPrimitive {
            clip_rect: capture,
            primitive: match shape {
                egui::Shape::Callback(callback) => egui::epaint::Primitive::Callback(callback),
                _ => unreachable!(),
            },
        }];
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [size.width, size.height],
            pixels_per_point: 1.0,
        };
        let mut renderer = state.renderer.write();
        renderer.update_buffers(&state.device, &state.queue, &mut encoder, &paint, &screen);
        let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        renderer.render(&mut pass.forget_lifetime(), &paint, &screen);
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(size.width * 4),
                    rows_per_image: Some(size.height),
                },
            },
            size,
        );
        state.queue.submit([encoder.finish()]);
        let (send, receive) = std::sync::mpsc::channel();
        let slice = staging.slice(..);
        slice.map_async(wgpu::MapMode::Read, move |result| {
            send.send(result).unwrap();
        });
        let _ = state.device.poll(wgpu::Maintain::Wait);
        receive.recv().unwrap().unwrap();
        let pixels = slice.get_mapped_range().to_vec();
        staging.unmap();
        pixels
    }

    #[test]
    #[ignore = "需要本机 Direct3D 12，显式验证真实底片的位移"]
    fn dx12_lens_bends_the_backdrop_and_keeps_its_outline() {
        let state = dx12_state();
        let mut pipeline = Pipeline::new(&state, super::super::GLASS_LENS_SHADER).unwrap();
        let capture = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::splat(SIDE as f32));
        let body = egui::Rect::from_min_size(egui::pos2(6.0, 12.0), egui::vec2(52.0, 40.0));
        let geometry = super::super::Geometry::from_rects(body, capture, (0, 0), 1.0).unwrap();
        let frame = Frame {
            capture: [0.0, 0.0, SIDE as f32, SIDE as f32],
            body: geometry.body,
            shape: [11.0, 0.0, -1.0, -1.0],
            env: [0.0, 0.2, 1.0, 1.0],
            ..Default::default()
        };
        let mut plate = CleanPlate {
            geometry,
            bgra: [18, 18, 18, 255].repeat((SIDE * SIDE) as usize),
            brightness: 0.2,
            revision: 1,
        };
        let shape = pipeline.callback(capture, frame, Some(&plate), Dock::Top).unwrap();
        let dark = render_pixels(&state, capture, shape);
        for row in plate.bgra.chunks_exact_mut(SIDE as usize * 4) {
            row[41 * 4 + 1] = 220;
        }
        plate.revision += 1;
        let shape = pipeline.callback(capture, frame, Some(&plate), Dock::Top).unwrap();
        let stripe = render_pixels(&state, capture, shape);
        let row = (SIDE as usize * 32) * 4;
        let green_delta = |x: usize| i16::from(stripe[row + x * 4 + 1]) - i16::from(dark[row + x * 4 + 1]);
        let peak = (34..50).max_by_key(|&x| green_delta(x)).unwrap();
        assert!(peak > 41 && green_delta(peak) > 40, "桌面竖线未折射：{peak}");
        assert_eq!(&stripe[..4], &[0, 0, 0, 0]);
        assert_eq!(stripe[row + 32 * 4 + 3], 255);

        if let Some(path) = std::env::var_os("DAOZAI_LENS_PREVIEW") {
            let (width, height) = (512, 192);
            let capture = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width as f32, height as f32));
            let body = egui::Rect::from_min_size(egui::pos2(30.0, 29.0), egui::vec2(452.0, 134.0));
            let geometry = super::super::Geometry::from_rects(body, capture, (0, 0), 1.0).unwrap();
            let mut bgra = Vec::new();
            for y in 0..height {
                for x in 0..width {
                    let color = if x % 18 == 0 && y % 18 <= 1 {
                        [110, 104, 100, 255]
                    } else if x > 248 && y > 22 && y < 166 {
                        [38, 32, 27, 255]
                    } else {
                        [23, 21, 18, 255]
                    };
                    bgra.extend_from_slice(&color);
                }
            }
            let plate = CleanPlate { geometry, bgra, brightness: 0.23, revision: 3 };
            let frame = Frame {
                capture: [0.0, 0.0, width as f32, height as f32],
                body: geometry.body,
                shape: [36.0, 0.0, -1.0, -1.0],
                env: [0.0, 0.23, 2.4, 1.0],
                ..Default::default()
            };
            let shape = pipeline.callback(capture, frame, Some(&plate), Dock::Top).unwrap();
            let mut lens = render_pixels(&state, capture, shape);
            let swizzle = matches!(state.target_format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb);
            for (pixel, background) in lens.chunks_exact_mut(4).zip(plate.bgra.chunks_exact(4)) {
                if swizzle { pixel.swap(0, 2); }
                let keep = 255 - u16::from(pixel[3]);
                for index in 0..3 {
                    pixel[index] = pixel[index].saturating_add((u16::from(background[2 - index]) * keep / 255) as u8);
                }
                pixel[3] = 255;
            }
            image::save_buffer(path, &lens, width, height, image::ColorType::Rgba8).unwrap();
        }
    }

    #[test]
    #[ignore = "需要本机 Direct3D 12，显式检查展开态光纹是否贴合岛体"]
    fn dx12_lens_expanded_reflections_follow_the_island() {
        let state = dx12_state();
        let mut pipeline = Pipeline::new(&state, super::super::GLASS_LENS_SHADER).unwrap();
        let (width, height) = (512, 288);
        let capture = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width as f32, height as f32));
        let body = egui::Rect::from_min_size(egui::pos2(30.0, 29.0), egui::vec2(452.0, 228.0));
        let geometry = super::super::Geometry::from_rects(body, capture, (0, 0), 1.0).unwrap();
        let plate = CleanPlate {
            geometry,
            bgra: [18, 18, 18, 255].repeat(width * height),
            brightness: 0.07,
            revision: 1,
        };
        let mut frame = Frame {
            capture: [0.0, 0.0, width as f32, height as f32],
            body: geometry.body,
            shape: [26.0, 1.0, -1.0, -1.0],
            env: [0.0, 0.07, 1.0, 1.0],
            ..Default::default()
        };
        frame.params[0][0] = 1.0;
        let blue_first = matches!(state.target_format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb);
        let (red, blue) = if blue_first { (2, 0) } else { (0, 2) };
        for time in [0.0, 1.75, 3.5, 5.25] {
            frame.env[0] = time;
            let shape = pipeline.callback(capture, frame, Some(&plate), Dock::Top).unwrap();
            let pixels = render_pixels(&state, capture, shape);
            if time == 0.0 {
                let scan = |x, y| i16::from(pixels[4 * (y * width + x) + 1]);
                let recessed_columns = (260..390)
                    .filter(|&x| {
                        let neighboring = (34..37).chain(45..50).map(|y| scan(x, y)).max().unwrap();
                        let inside = (37..45).map(|y| scan(x, y)).max().unwrap();
                        inside - neighboring > 14
                    })
                    .count();
                assert!(recessed_columns < 40, "距离真实上沿约一圈像素的位置还有整段内框：{recessed_columns} 列");
                let peak = |x: std::ops::Range<usize>, y: std::ops::Range<usize>, channel| {
                    y.flat_map(|row| x.clone().map(move |col| 4 * (row * width + col) + channel))
                        .map(|index| pixels[index])
                        .max()
                        .unwrap()
                };
                assert!(peak(41..120, 87..208, 1) > 95, "缺少左侧折射弧光");
                assert!(peak(392..470, 87..208, 1) > 95, "缺少右侧折射弧光");
                assert!(peak(40..166, 32..67, red) > 145, "缺少左上暖色角部亮斑");
                assert!(peak(327..470, 207..253, blue) > 145, "缺少右下冷色角部亮斑");

                if let Some(path) = std::env::var_os("DAOZAI_LENS_EXPANDED_PREVIEW") {
                    let mut rgba = pixels;
                    for pixel in rgba.chunks_exact_mut(4) {
                        if blue_first { pixel.swap(0, 2); }
                        let matte = (u16::from(255 - pixel[3]) * 17 / 255) as u8;
                        for channel in &mut pixel[..3] {
                            *channel = channel.saturating_add(matte);
                        }
                        pixel[3] = 255;
                    }
                    image::save_buffer(path, &rgba, width as u32, height as u32, image::ColorType::Rgba8).unwrap();
                }
            }
        }
    }

    #[test]
    #[ignore = "需要本机 Direct3D 12，显式检查刘海展开后的贴边反光"]
    fn dx12_lens_softens_the_attached_edge_when_expanded() {
        let state = dx12_state();
        let mut pipeline = Pipeline::new(&state, super::super::GLASS_LENS_SHADER).unwrap();
        let side = 512;
        let capture = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::splat(side as f32));
        let mut bgra = Vec::new();
        for y in 0..side {
            for x in 0..side {
                let sweep = ((x as f32 * 0.011 + y as f32 * 0.025).sin() * 0.5 + 0.5) * 80.0;
                let sweep = sweep as u8;
                bgra.extend_from_slice(&[134 + sweep, 51 + sweep, 21 + sweep / 4, 255]);
            }
        }
        let blue_first = matches!(state.target_format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb);
        let red = if blue_first { 2 } else { 0 };
        for dock in [Dock::Top, Dock::Left, Dock::Right, Dock::Bottom] {
            let (min, size) = match dock {
                Dock::Top => ([40.0, 0.0], [440.0, 350.0]),
                Dock::Left => ([0.0, 40.0], [350.0, 440.0]),
                Dock::Right => ([162.0, 40.0], [350.0, 440.0]),
                Dock::Bottom => ([40.0, 162.0], [440.0, 350.0]),
            };
            let body = egui::Rect::from_min_size(egui::pos2(min[0], min[1]), egui::vec2(size[0], size[1]));
            let geometry = super::super::Geometry::from_rects(body, capture, (0, 0), 1.0).unwrap();
            let plate = CleanPlate { geometry, bgra: bgra.clone(), brightness: 0.32, revision: 1 };
            let mut frame = Frame {
                capture: [0.0, 0.0, side as f32, side as f32],
                body: geometry.body,
                shape: [32.0, 1.0, -1.0, -1.0],
                notch: [0.0, crate::app::FLARE_H, 1.0, 0.0],
                env: [0.0, 0.32, 1.0, 1.0],
                ..Default::default()
            };
            frame.params[0][0] = 1.0;
            for time in [0.0, 1.75, 3.5, 5.25] {
                frame.env[0] = time;
                let shape = pipeline.callback(capture, frame, Some(&plate), dock).unwrap();
                let pixels = render_pixels(&state, capture, shape);
                if dock == Dock::Top && time == 0.0 {
                    if let Some(path) = std::env::var_os("DAOZAI_LENS_DOCKED_PREVIEW") {
                        let mut rgba = pixels.clone();
                        for (pixel, backdrop) in rgba.chunks_exact_mut(4).zip(plate.bgra.chunks_exact(4)) {
                            if blue_first { pixel.swap(0, 2); }
                            let keep = u16::from(255 - pixel[3]);
                            for channel in 0..3 {
                                pixel[channel] = pixel[channel].saturating_add((u16::from(backdrop[2 - channel]) * keep / 255) as u8);
                            }
                            pixel[3] = 255;
                        }
                        image::save_buffer(path, &rgba[..side*380*4], side as u32, 380, image::ColorType::Rgba8).unwrap();
                    }
                }
                let mut rim = 0;
                let mut free_edge = 0;
                for along in 43..477 {
                    for depth in 0..8 {
                        let index = |depth| match dock {
                            Dock::Top => depth * side + along,
                            Dock::Left => along * side + depth,
                            Dock::Right => along * side + side - 1 - depth,
                            Dock::Bottom => (side - 1 - depth) * side + along,
                        };
                        rim = rim.max(pixels[4 * index(depth) + red]);
                        free_edge = free_edge.max(pixels[4 * index(349 - depth) + red]);
                    }
                }
                assert!(rim < 98, "{dock:?}，相位 {time}，贴边出现强反光：{rim}");
                assert!(free_edge > 72, "{dock:?}，相位 {time}，自由边丢失反光：{free_edge}");
            }
        }
    }

    #[test]
    #[ignore = "需要本机 Direct3D 12，显式检查透镜横跨深浅背景时的边缘衔接"]
    fn dx12_lens_blends_into_the_desktop_at_the_expanded_edge() {
        let state = dx12_state();
        let mut pipeline = Pipeline::new(&state, super::super::GLASS_LENS_SHADER).unwrap();
        let (width, height) = (512, 256);
        let capture = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width as f32, height as f32));
        let body = egui::Rect::from_min_size(egui::pos2(44.0, 0.0), egui::vec2(424.0, 225.0));
        let geometry = super::super::Geometry::from_rects(body, capture, (0, 0), 1.0).unwrap();
        let boundary = 65;
        let dark = [58, 38, 21, 255];
        let white = [238, 244, 247, 255];
        let plate = CleanPlate {
            geometry,
            bgra: [dark.repeat(width * boundary), white.repeat(width * (height - boundary))].concat(),
            brightness: 0.74,
            revision: 1,
        };
        let mut frame = Frame {
            capture: [0.0, 0.0, width as f32, height as f32],
            body: geometry.body,
            shape: [32.0, 1.0, -1.0, -1.0],
            notch: [0.0, crate::app::FLARE_H, 1.0, 0.0],
            env: [1.75, 0.74, 1.0, 1.0],
            ..Default::default()
        };
        frame.params[0][0] = 1.0;
        let shape = pipeline.callback(capture, frame, Some(&plate), Dock::Top).unwrap();
        let mut rgba = render_pixels(&state, capture, shape);
        let swizzle = matches!(state.target_format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb);
        for (x, y) in [(45, 70), (46, 112), (465, 112), (466, 70), (256, 1), (256, 222), (256, 110)] {
            assert_eq!(rgba[4 * (y * width + x) + 3], 255, "玻璃应填到岛体内沿：({x}, {y})");
        }
        assert_eq!(rgba[4 * (110 * width + 42) + 3], 0, "轮廓外应透明");
        for (pixel, backdrop) in rgba.chunks_exact_mut(4).zip(plate.bgra.chunks_exact(4)) {
            if swizzle { pixel.swap(0, 2); }
            let keep = u16::from(255 - pixel[3]);
            for channel in 0..3 {
                pixel[channel] = pixel[channel].saturating_add((u16::from(backdrop[2 - channel]) * keep / 255) as u8);
            }
            pixel[3] = 255;
        }
        if let Some(path) = std::env::var_os("DAOZAI_LENS_SEAM_PREVIEW") {
            image::save_buffer(path, &rgba, width as u32, height as u32, image::ColorType::Rgba8).unwrap();
        }
        let red = |x, y| i16::from(rgba[4 * (y * width + x)]);
        for x in [45, 46, 465, 466] {
            let change = |y| red(x, y) - red(x, y - 1);
            let transition = (boundary - 8..=boundary + 4).max_by_key(|&y| change(y)).unwrap();
            assert!(transition.abs_diff(boundary) <= 1 && change(transition) > 10,
                "玻璃内沿的明暗交界应和桌面对齐：x={x}，交界行 {transition}");
        }
        assert!(red(256, 110) < 170, "玻璃内部应保留透镜着色");
    }

    #[test]
    #[ignore = "需要本机 Direct3D 12，显式检查常驻刘海的两个贴边角"]
    fn dx12_lens_resident_light_reaches_both_notch_shoulders() {
        let state = dx12_state();
        let mut pipeline = Pipeline::new(&state, super::super::GLASS_LENS_SHADER).unwrap();
        let (width, height) = (512, 64);
        let swizzle = matches!(state.target_format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb);
        let red = if swizzle { 2 } else { 0 };
        let capture = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width as f32, height as f32));
        for ppp in [1.0, 1.25] {
            let logical_capture = egui::Rect::from_min_size(egui::Pos2::ZERO, capture.size() / ppp);
            let body = egui::Rect::from_min_size(egui::pos2(52.0 / ppp, 0.0), egui::vec2(408.0 / ppp, 30.0));
            let geometry = super::super::Geometry::from_rects(body, logical_capture, (0, 0), ppp).unwrap();
            let plate = CleanPlate {
                geometry, bgra: [84, 51, 32, 255].repeat(width * height), brightness: 0.18, revision: 1,
            };
            let mut frame = Frame {
                capture: [0.0, 0.0, width as f32, height as f32],
                body: geometry.body,
                shape: [12.5 * ppp, 0.0, -1.0, -1.0],
                notch: [5.0 * ppp, 8.0 * ppp, 1.0, 0.0],
                env: [0.0, 0.18, ppp, 1.0],
                ..Default::default()
            };
            frame.params[0][0] = 1.0;
            for time in [0.0, 1.75, 3.5, 5.25] {
                frame.env[0] = time;
                let shape = pipeline.callback(capture, frame, Some(&plate), Dock::Top).unwrap();
                let pixels = render_pixels(&state, capture, shape);
                if ppp == 1.0 && time == 0.0 {
                    if let Some(path) = std::env::var_os("DAOZAI_LENS_RESIDENT_PREVIEW") {
                        let mut rgba = pixels.clone();
                        for (pixel, backdrop) in rgba.chunks_exact_mut(4).zip(plate.bgra.chunks_exact(4)) {
                            if swizzle { pixel.swap(0, 2); }
                            let keep = u16::from(255 - pixel[3]);
                            for channel in 0..3 {
                                pixel[channel] = pixel[channel].saturating_add((u16::from(backdrop[2 - channel]) * keep / 255) as u8);
                            }
                            pixel[3] = 255;
                        }
                        image::save_buffer(path, &rgba, width as u32, height as u32, image::ColorType::Rgba8).unwrap();
                    }
                }
                for x in (52..55).chain(457..460) {
                    for y in 1..4 {
                        let i = 4 * (y * width + x);
                        assert_eq!(pixels[i + 3], 255, "肩部底色缺失 ({x}, {y})");
                        let glow = pixels[i + red];
                        assert!(glow >= 31, "肩部只剩底色：DPI {ppp}，相位 {time}，像素 ({x}, {y})，亮度 {glow}");
                    }
                }
                assert_eq!(pixels[4 * (width + 42) + 3], 0, "轮廓外应透明");
            }
        }
    }

    #[test]
    #[ignore = "需要本机 Direct3D 12，显式检查常驻和极简光纹"]
    fn dx12_lens_light_moves_without_a_backdrop_in_resident_and_minimal_modes() {
        let state = dx12_state();
        let mut pipeline = Pipeline::new(&state, super::super::GLASS_LENS_SHADER).unwrap();
        let (width, height) = (256, 128);
        let capture = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width as f32, height as f32));
        for (size, short) in [(egui::vec2(124.0, 28.0), false), (egui::vec2(84.0, 4.5), true), (egui::vec2(4.5, 84.0), true)] {
            let body = egui::Rect::from_center_size(capture.center(), size);
            let geometry = super::super::Geometry::from_rects(body, capture, (0, 0), 1.0).unwrap();
            let mut frame = Frame {
                capture: [0.0, 0.0, width as f32, height as f32],
                body: geometry.body,
                shape: [size.x.min(size.y) * 0.5, 0.0, -1.0, -1.0],
                env: [0.0, 0.0, 1.0, 1.0],
                ..Default::default()
            };
            frame.params[0][0] = 1.0;
            frame.params[0][1] = 1.0;
            let mut render = |time| {
                frame.env[0] = time;
                let shape = pipeline.callback(capture, frame, None, Dock::Top).unwrap();
                render_pixels(&state, capture, shape)
            };
            let first = render(0.0);
            let later = render(1.75);
            assert_ne!(first, later, "光纹不应等待底片才开始运动：{size:?}");
            assert_eq!(&first[..4], &[0; 4]);
            if short {
                let peak = |pixels: &[u8]| {
                    let (index, pixel) = pixels.chunks_exact(4).enumerate().max_by_key(|(_, p)| p[3]).unwrap();
                    assert!(pixel[3] > 65, "细条光纹应可见：{size:?}");
                    if size.x > size.y { index % width } else { index / width }
                };
                assert!(peak(&later) >= peak(&first) + 12, "极简光纹应沿长边移动：{size:?}");
            }
        }
    }

    #[test]
    #[ignore = "需要本机 Direct3D 12，显式运行离屏像素检查"]
    fn dx12_material_pixels_and_shader_error_scope() {
        let state = dx12_state();

        // WGSL 本身合法，实际建立管线时缺失常量值的错误由作用域收集。
        let missing_constant = "
            override required_value : f32;
            fn material(i : MaterialIn) -> vec4<f32> { return vec4<f32>(required_value); }
        ";
        assert!(validate_shader(&format!("{PRELUDE}\n{missing_constant}")).is_ok());
        assert!(Pipeline::new(&state, missing_constant).is_err());
        Pipeline::new(&state, LIQUID_GLASS_SHADER).unwrap();
        let mut pipeline = Pipeline::new(&state, DEBUG_SHADER).unwrap();

        let rect = |x, y, w, h| egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h));
        let capture = rect(0.0, 0.0, SIDE as f32, SIDE as f32);
        let pixels: Vec<u8> = (0..SIDE as u8)
            .flat_map(|y| (0..SIDE as u8).flat_map(move |x| [97, y, x, 255]))
            .collect();

        for (dock, body, [x, y], [outside_x, outside_y]) in [
            (Dock::Top, rect(20.0, 0.0, 24.0, 44.0), [17, 4], [17, 18]),
            (
                Dock::Bottom,
                rect(20.0, 20.0, 24.0, 44.0),
                [17, 59],
                [17, 45],
            ),
            (Dock::Left, rect(0.0, 20.0, 44.0, 24.0), [4, 17], [18, 17]),
            (
                Dock::Right,
                rect(20.0, 20.0, 44.0, 24.0),
                [59, 17],
                [45, 17],
            ),
        ] {
            let geometry = super::super::Geometry::from_rects(body, capture, (0, 0), 1.0).unwrap();
            let plate = CleanPlate {
                geometry,
                bgra: pixels.clone(),
                brightness: 0.0,
                revision: 1,
            };
            let mut frame = Frame {
                capture: [0.0, 0.0, SIDE as f32, SIDE as f32],
                body: geometry.body,
                shape: [7.0, 0.0, 0.0, 0.0],
                notch: [10.0, 12.0, 1.0, 0.0],
                ..Default::default()
            };
            frame.count[0] = 1;
            frame.ctl_rect[0] = [29.0, 18.0, 12.0, 10.0];
            frame.ctl_shape[0][1] = 1.0;
            let shape = pipeline.callback(capture, frame, Some(&plate), dock).unwrap();
            let pixels = render_pixels(&state, capture, shape);
            let pixel = |x, y| {
                let offset = 4 * (y * SIDE as usize + x);
                &pixels[offset..offset + 4]
            };
            assert_eq!(pixel(x, y), &[x as u8, y as u8, 97, 255], "{dock:?}");
            assert_eq!(pixel(outside_x, outside_y), &[0; 4], "{dock:?}");
            if dock == Dock::Top {
                assert!(pixel(29, 22)[1] > 180, "控件边框应清晰可见");
            }
        }
    }

    #[test]
    #[ignore = "需要本机 Direct3D 12，显式运行离屏像素检查"]
    fn dx12_material_exact_outline_and_transparent_edge() {
        let state = dx12_state();
        let mask = "
            fn material(i : MaterialIn) -> vec4<f32> {
                return vec4<f32>(0.0, 0.0, 0.0, select(0.0, 1.0, body_sdf_exact(i.px) < 0.0));
            }
        ";
        let mut exact = Pipeline::new(&state, mask).unwrap();
        let mut glass = Pipeline::new(&state, LIQUID_GLASS_SHADER).unwrap();
        let capture = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::splat(SIDE as f32));

        // 使用同一宿主几何，对比收起、变化途中与展开三种尺寸。
        for (expansion, width, height, radius, flare, flare_h) in [
            (0.0, 26.0, 12.0, 5.0, 5.0, 8.0),
            (0.5, 32.0, 23.0, 8.0, 8.0, 9.0),
            (1.0, 40.0, 32.0, 12.0, 9.0, 14.0),
        ] {
            for dock in [Dock::Top, Dock::Left, Dock::Right, Dock::Bottom] {
                let size = if dock.is_side() {
                    egui::vec2(height, width)
                } else {
                    egui::vec2(width, height)
                };
                let body = egui::Rect::from_center_size(capture.center(), size);
                let geometry =
                    super::super::Geometry::from_rects(body, capture, (0, 0), 1.0).unwrap();
                let plate = CleanPlate {
                    geometry,
                    bgra: [71, 89, 104, 255].repeat((SIDE * SIDE) as usize),
                    brightness: 0.4,
                    revision: 1,
                };
                let mut frame = Frame {
                    capture: [0.0, 0.0, SIDE as f32, SIDE as f32],
                    body: geometry.body,
                    shape: [radius, expansion, -1.0, -1.0],
                    notch: [flare, flare_h, 1.0, 0.0],
                    env: [0.0, 0.4, 1.0, 1.0],
                    ..Default::default()
                };
                frame.params[0] = [48.0, 8.0, 1.5, 87.0];
                frame.params[1] = [1.5, 0.9, 1.0, 0.0];
                let exact_shape = exact.callback(capture, frame, Some(&plate), dock).unwrap();
                let exact_pixels = render_pixels(&state, capture, exact_shape);
                let glass_shape = glass.callback(capture, frame, Some(&plate), dock).unwrap();
                let glass_pixels = render_pixels(&state, capture, glass_shape);
                let outline = crate::shape::outline_docked(body, dock, flare, flare_h, radius);

                assert_eq!(
                    glass_pixels[4 * (SIDE * (SIDE / 2) + SIDE / 2) as usize + 3],
                    255
                );
                for y in 0..SIDE {
                    for x in 0..SIDE {
                        let point = egui::pos2(x as f32 + 0.5, y as f32 + 0.5);
                        let mut inside = false;
                        let mut distance_sq = f32::INFINITY;
                        let mut previous = *outline.last().unwrap();
                        for &next in &outline {
                            let edge = next - previous;
                            let offset = point - previous;
                            if (next.y > point.y) != (previous.y > point.y)
                                && point.x < previous.x + edge.x * offset.y / edge.y
                            {
                                inside = !inside;
                            }
                            let projection = (offset.dot(edge) / edge.length_sq()).clamp(0.0, 1.0);
                            distance_sq = distance_sq.min((offset - edge * projection).length_sq());
                            previous = next;
                        }
                        let alpha = 4 * (y * SIDE + x) as usize + 3;
                        // 宿主曲线按折线离散，边缘的半个像素留作采样容差。
                        if distance_sq > 0.5 * 0.5 {
                            assert_eq!(
                                exact_pixels[alpha],
                                if inside { 255 } else { 0 },
                                "{dock:?}，展开 {expansion}，像素 ({x}, {y})"
                            );
                        }
                        if !inside && distance_sq > 4.0 {
                            assert_eq!(
                                glass_pixels[alpha], 0,
                                "{dock:?}，展开 {expansion}，轮廓外像素 ({x}, {y})"
                            );
                        }
                    }
                }
            }
        }
    }
}
