//! Vulkan ownership of VA-API output. The decoder gets the surface back
//! only after the last shader read and the release barrier have completed.
use crate::media::Picture;
use anyhow::{Context, Result, ensure};
use ash::vk;
use std::ffi::CStr;
use wgpu::{
    self as gpu,
    hal::{self, Device as _, api::Vulkan},
};

pub fn open(adapter: &gpu::Adapter) -> Result<(gpu::Device, gpu::Queue)> {
    let desc = gpu::DeviceDescriptor {
        required_features: gpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF
            | gpu::Features::TEXTURE_FORMAT_16BIT_NORM,
        ..Default::default()
    };
    ensure!(
        adapter.features().contains(desc.required_features),
        "Need DMA-BUF and 16-bit UNORM"
    );
    let foreign = ash::ext::queue_family_foreign::NAME;
    // wgpu enables the image modifier and external memory fd extensions.
    // Also opt into ownership transfers between iHD and ANV.
    unsafe {
        let ad = adapter.as_hal::<Vulkan>().context("Vulkan adapter")?;
        let instance = ad.shared_instance().raw_instance();
        let exts = instance.enumerate_device_extension_properties(ad.raw_physical_device())?;
        ensure!(
            exts.iter()
                .any(|e| CStr::from_ptr(e.extension_name.as_ptr()) == foreign),
            "Need VK_EXT_queue_family_foreign"
        );
        let device = ad.open_with_callback(
            desc.required_features,
            &desc.required_limits,
            &desc.memory_hints,
            Some(Box::new(|args| args.extensions.push(foreign))),
        )?;
        drop(ad);
        Ok(adapter.create_device_from_hal::<Vulkan>(device, &desc)?)
    }
}

pub struct Frame {
    pub textures: [gpu::Texture; 2],
    pub picture: Picture,
    images: [vk::Image; 2],
    device: gpu::Device,
    queue: gpu::Queue,
}

impl Frame {
    pub fn import(device: &gpu::Device, queue: &gpu::Queue, mut picture: Picture) -> Result<Self> {
        use gpu::TextureFormat::*;
        let formats = if picture.ten != 0 {
            [
                (R16Unorm, vk::Format::R16_UNORM),
                (Rg16Unorm, vk::Format::R16G16_UNORM),
            ]
        } else {
            [
                (R8Unorm, vk::Format::R8_UNORM),
                (Rg8Unorm, vk::Format::R8G8_UNORM),
            ]
        };
        let desc = [0, 1].map(|i| gpu::TextureDescriptor {
            label: None,
            dimension: gpu::TextureDimension::D2,
            size: gpu::Extent3d {
                width: picture.width.div_ceil(1 << i),
                height: picture.height.div_ceil(1 << i),
                depth_or_array_layers: 1,
            },
            format: formats[i].0,
            mip_level_count: 1,
            sample_count: 1,
            usage: gpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });

        // Import each component with its exact byte offset, pitch and modifier.
        // HAL checks memory type compatibility and consumes the duplicated fd.
        let hal = unsafe { device.as_hal::<Vulkan>() }.context("Vulkan device")?;
        let mut plane = |i: usize| -> Result<hal::vulkan::Texture> {
            let mut drm = vk::PhysicalDeviceImageDrmFormatModifierInfoEXT::default()
                .drm_format_modifier(picture.modifier[i]);
            let mut dma = vk::PhysicalDeviceExternalImageFormatInfo::default()
                .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let info = vk::PhysicalDeviceImageFormatInfo2::default()
                .format(formats[i].1)
                .ty(vk::ImageType::TYPE_2D)
                .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
                .usage(vk::ImageUsageFlags::SAMPLED)
                .push_next(&mut drm)
                .push_next(&mut dma);
            let mut ext = vk::ExternalImageFormatProperties::default();
            let mut props = vk::ImageFormatProperties2::default().push_next(&mut ext);
            unsafe {
                hal.shared_instance()
                    .raw_instance()
                    .get_physical_device_image_format_properties2(
                        hal.raw_physical_device(),
                        &info,
                        &mut props,
                    )?;
            }
            ensure!(
                ext.external_memory_properties
                    .external_memory_features
                    .contains(vk::ExternalMemoryFeatureFlags::IMPORTABLE),
                "Plane {i} modifier {:#x} is not importable",
                picture.modifier[i]
            );
            let raw = hal::TextureDescriptor {
                label: None,
                dimension: desc[i].dimension,
                size: desc[i].size,
                format: desc[i].format,
                mip_level_count: 1,
                sample_count: 1,
                usage: gpu::TextureUses::RESOURCE,
                memory_flags: hal::MemoryFlags::empty(),
                view_formats: vec![],
            };
            Ok(unsafe {
                hal.texture_from_dmabuf_fd(
                    picture.take_fd(i),
                    &raw,
                    picture.modifier[i],
                    picture.pitch[i].into(),
                    picture.offset[i].into(),
                )?
            })
        };
        let y = plane(0)?;
        let uv = match plane(1) {
            Ok(uv) => uv,
            Err(e) => {
                unsafe {
                    hal.add_raw_texture(&y);
                    hal.destroy_texture(y);
                }
                return Err(e);
            }
        };
        drop(hal);
        let images = unsafe { [y.raw_handle(), uv.raw_handle()] };
        transfer(device, queue, images, true);
        // Acquisition precedes all uses on this queue. Inform the tracker of
        // the existing contents and layout so it never clears the VA frame.
        let textures = [(y, &desc[0]), (uv, &desc[1])].map(|(raw, d)| unsafe {
            device.create_texture_from_hal::<Vulkan>(raw, d, gpu::TextureUses::RESOURCE)
        });
        Ok(Self {
            textures,
            picture,
            images,
            device: device.clone(),
            queue: queue.clone(),
        })
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        transfer(&self.device, &self.queue, self.images, false);
        if let Err(e) = self.device.poll(gpu::PollType::wait_indefinitely()) {
            eprintln!("Vulkan release failed: {e}");
        }
    }
}

fn transfer(device: &gpu::Device, queue: &gpu::Queue, images: [vk::Image; 2], acquire: bool) {
    use vk::{AccessFlags as Access, ImageLayout as Layout, PipelineStageFlags as Stage};
    let mut encoder = device.create_command_encoder(&Default::default());
    // Only these two external images are touched out of band. Between
    // transfers wgpu uses SHADER_READ_ONLY_OPTIMAL for RESOURCE.
    unsafe {
        let hal = device.as_hal::<Vulkan>().unwrap();
        let family = hal.queue_family_index();
        let barriers = images.map(|image| {
            let barrier = vk::ImageMemoryBarrier::default()
                .image(image)
                .subresource_range(
                    vk::ImageSubresourceRange::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .level_count(1)
                        .layer_count(1),
                );
            if acquire {
                barrier
                    .src_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
                    .dst_queue_family_index(family)
                    .old_layout(Layout::GENERAL)
                    .new_layout(Layout::SHADER_READ_ONLY_OPTIMAL)
                    .dst_access_mask(Access::SHADER_READ)
            } else {
                barrier
                    .src_queue_family_index(family)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
                    .old_layout(Layout::SHADER_READ_ONLY_OPTIMAL)
                    .new_layout(Layout::GENERAL)
                    .src_access_mask(Access::SHADER_READ)
            }
        });
        encoder.as_hal_mut::<Vulkan, _, _>(|cmd| {
            hal.raw_device().cmd_pipeline_barrier(
                cmd.unwrap().raw_handle(),
                if acquire {
                    Stage::TOP_OF_PIPE
                } else {
                    Stage::FRAGMENT_SHADER
                },
                if acquire {
                    Stage::FRAGMENT_SHADER
                } else {
                    Stage::BOTTOM_OF_PIPE
                },
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &barriers,
            );
        });
    }
    queue.submit([encoder.finish()]);
}
