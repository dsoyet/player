use crate::{
    media::Media,
    prime::{self, Frame},
};
use anyhow::{Context, Result, bail, ensure};
use std::sync::Arc;
use wgpu as gpu;
use winit::{dpi::PhysicalSize, window::Window};

pub struct Renderer {
    instance: gpu::Instance,
    surface: gpu::Surface<'static>,
    device: gpu::Device,
    queue: gpu::Queue,
    config: gpu::SurfaceConfiguration,
    pipeline: gpu::RenderPipeline,
    sampler: gpu::Sampler,
    uniform: gpu::Buffer,
    current: Option<(gpu::BindGroup, Frame)>,
    linear: bool,
    pub presented: u64,
}

impl Renderer {
    pub async fn new(window: Arc<Window>) -> Result<Self> {
        let instance = gpu::Instance::new(gpu::InstanceDescriptor {
            backends: gpu::Backends::VULKAN,
            ..gpu::InstanceDescriptor::new_without_display_handle()
        });
        let size = window.inner_size();
        let surface = instance.create_surface(window)?;
        let adapter = instance
            .request_adapter(&gpu::RequestAdapterOptions {
                compatible_surface: Some(&surface),
                ..Default::default()
            })
            .await?;
        let info = adapter.get_info();
        eprintln!(
            "GPU {:?} {} {:04x}:{:04x}",
            info.backend, info.name, info.vendor, info.device
        );
        ensure!(info.vendor == 0x8086, "Expected Intel Vulkan adapter");
        let (device, queue) = prime::open(&adapter)?;
        let mut config = surface
            .get_default_config(&adapter, size.width.max(1), size.height.max(1))
            .context("Unsupported Vulkan surface")?;
        config.format = surface
            .get_capabilities(&adapter)
            .formats
            .into_iter()
            .find(|f| {
                matches!(
                    f,
                    gpu::TextureFormat::Bgra8Unorm | gpu::TextureFormat::Rgba8Unorm
                )
            })
            .context("No unorm presentation format")?;
        surface.configure(&device, &config);
        let shader = device.create_shader_module(gpu::include_wgsl!("video.wgsl"));
        let pipeline = device.create_render_pipeline(&gpu::RenderPipelineDescriptor {
            label: None,
            layout: None,
            vertex: gpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(gpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(config.format.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&gpu::SamplerDescriptor {
            min_filter: gpu::FilterMode::Linear,
            mag_filter: gpu::FilterMode::Linear,
            ..Default::default()
        });
        let uniform = device.create_buffer(&gpu::BufferDescriptor {
            label: None,
            size: 32,
            usage: gpu::BufferUsages::UNIFORM | gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Ok(Self {
            instance,
            surface,
            device,
            queue,
            config,
            pipeline,
            sampler,
            uniform,
            current: None,
            linear: false,
            presented: 0,
        })
    }

    pub fn resize(&mut self, size: PhysicalSize<u32>) {
        if size.width != 0
            && size.height != 0
            && (self.config.width, self.config.height) != (size.width, size.height)
        {
            self.config.width = size.width;
            self.config.height = size.height;
            self.surface.configure(&self.device, &self.config);
        }
    }

    pub fn select(&mut self, media: &mut Media) -> Result<()> {
        let frame = loop {
            match media
                .export(self.linear)
                .and_then(|p| Frame::import(&self.device, &self.queue, p))
            {
                Ok(frame) => break frame,
                Err(e) if !self.linear => {
                    eprintln!("Direct import failed: {e:#}. Trying GPU copy");
                    self.linear = true;
                }
                Err(e) => return Err(e),
            }
        };
        let p = &frame.picture;
        if self.current.is_none() {
            eprintln!(
                "DRM PRIME format={} size={}x{} pitch={:?} offset={:?} modifier={:#x?} full={} kr={} kb={} gpu_copy={}",
                if p.ten != 0 { "P010" } else { "NV12" },
                p.width,
                p.height,
                p.pitch,
                p.offset,
                p.modifier,
                p.full,
                p.kr,
                p.kb,
                self.linear
            );
        }
        // Gallery video.hlsl levels, including the six unused low bits in P010.
        let (unit, max) = if p.ten != 0 {
            (256. / 65535., 255.75)
        } else {
            (1. / 255., 255.)
        };
        let (black, luma, chroma) = if p.full != 0 {
            (0., max, max)
        } else {
            (16., 219., 224.)
        };
        let params = [
            black * unit,
            1. / (luma * unit),
            128. * unit,
            1. / (chroma * unit),
            p.kr,
            p.kb,
            0.,
            0.,
        ];
        self.queue
            .write_buffer(&self.uniform, 0, bytemuck::cast_slice(&params));
        let [y, uv] = frame
            .textures
            .each_ref()
            .map(|t| t.create_view(&Default::default()));
        let bind = self.device.create_bind_group(&gpu::BindGroupDescriptor {
            label: None,
            layout: &self.pipeline.get_bind_group_layout(0),
            entries: &[
                gpu::BindGroupEntry {
                    binding: 0,
                    resource: gpu::BindingResource::TextureView(&y),
                },
                gpu::BindGroupEntry {
                    binding: 1,
                    resource: gpu::BindingResource::TextureView(&uv),
                },
                gpu::BindGroupEntry {
                    binding: 2,
                    resource: gpu::BindingResource::Sampler(&self.sampler),
                },
                gpu::BindGroupEntry {
                    binding: 3,
                    resource: self.uniform.as_entire_binding(),
                },
            ],
        });
        self.current = Some((bind, frame));
        Ok(())
    }

    pub fn draw(&mut self, window: &Arc<Window>) -> Result<()> {
        use gpu::CurrentSurfaceTexture::*;
        let Some((bind, current)) = &self.current else {
            return Ok(());
        };
        let frame = match self.surface.get_current_texture() {
            Success(frame) | Suboptimal(frame) => frame,
            status @ (Outdated | Lost | Timeout) => {
                if matches!(status, Lost) {
                    self.surface = self.instance.create_surface(window.clone())?;
                }
                self.surface.configure(&self.device, &self.config);
                window.request_redraw();
                return Ok(());
            }
            Occluded => return Ok(()),
            Validation => bail!("Swapchain validation failed"),
        };
        let view = frame.texture.create_view(&Default::default());
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let mut pass = encoder.begin_render_pass(&gpu::RenderPassDescriptor {
            color_attachments: &[Some(gpu::RenderPassColorAttachment {
                view: &view,
                resolve_target: None,
                depth_slice: None,
                ops: gpu::Operations {
                    load: gpu::LoadOp::Clear(gpu::Color::BLACK),
                    store: gpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        let (w, h) = (self.config.width as f32, self.config.height as f32);
        let ratio = current.picture.aspect;
        let (vw, vh) = (w.min(h * ratio), h.min(w / ratio));
        pass.set_viewport((w - vw) / 2., (h - vh) / 2., vw, vh, 0., 1.);
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, bind, &[]);
        pass.draw(0..3, 0..1);
        drop(pass);
        self.queue.submit([encoder.finish()]);
        window.pre_present_notify();
        self.queue.present(frame);
        self.presented += 1;
        Ok(())
    }
}
