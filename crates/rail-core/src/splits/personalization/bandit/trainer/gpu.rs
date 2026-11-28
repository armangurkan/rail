use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::Duration;

use super::{BanditModel, COUNTERS, INPUT_BYTES, OUTPUT_BYTES, PackedBatch, TrainingReport};

const WORKGROUP: u32 = 64;
const TIMEOUT: Duration = Duration::from_secs(3);

fn required_limits() -> wgpu::Limits {
    wgpu::Limits {
        max_storage_buffers_per_shader_stage: 2,
        max_storage_buffer_binding_size: INPUT_BYTES.max(OUTPUT_BYTES) as u64,
        max_compute_invocations_per_workgroup: WORKGROUP,
        max_compute_workgroup_size_x: WORKGROUP,
        max_compute_workgroup_size_y: 1,
        max_compute_workgroup_size_z: 1,
        max_compute_workgroups_per_dimension: (COUNTERS as u32).div_ceil(WORKGROUP),
        ..wgpu::Limits::downlevel_webgl2_defaults()
    }
}

fn native_backend(backend: wgpu::Backend) -> Option<&'static str> {
    match backend {
        wgpu::Backend::Metal => Some("metal"),
        wgpu::Backend::Vulkan => Some("vulkan"),
        wgpu::Backend::Dx12 => Some("dx12"),
        _ => None,
    }
}

fn hardware_identity(info: &wgpu::AdapterInfo) -> bool {
    use wgpu::DeviceType::{Cpu, DiscreteGpu, IntegratedGpu, Other, VirtualGpu};
    if info.device_type == Cpu || native_backend(info.backend).is_none() {
        return false;
    }
    let description =
        format!("{} {} {}", info.name, info.driver, info.driver_info).to_ascii_lowercase();
    if software_renderer(info, &description) {
        return false;
    }
    match info.device_type {
        IntegratedGpu | DiscreteGpu => true,
        VirtualGpu | Other => virtual_hardware(info, &description),
        Cpu => false,
    }
}

fn software_renderer(info: &wgpu::AdapterInfo, description: &str) -> bool {
    [
        "llvmpipe",
        "lavapipe",
        "softpipe",
        "swiftshader",
        "basic render driver",
        "basic display adapter",
        "software rasterizer",
        "software renderer",
        "reference rasterizer",
        "d3d10warp",
        "d3d12warp",
    ]
    .iter()
    .any(|marker| description.contains(marker))
        || description
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| word == "warp")
        || matches!(
            (info.vendor, info.device),
            (0x1414, 0x008c) | (0x1ae0, 0xc0de)
        )
}

fn virtual_hardware(info: &wgpu::AdapterInfo, description: &str) -> bool {
    // Native GPU PCI IDs exposed by passthrough or a mediated device.
    // These vendors correspond to wgpu-hal's GPU adapter database.
    let gpu_pci_id = info.device != 0
        && matches!(
            info.vendor,
            0x1002 | 0x106b | 0x13b5 | 0x14e4 | 0x1010 | 0x8086 | 0x10de | 0x5143
        );
    // A virtual driver may expose its own PCI ID and identify the
    // host accelerator by model instead (for example Venus on RADV).
    let virtual_driver = ["venus", "virtio", "virgl", "paravirtual", "gpu-p"]
        .iter()
        .any(|marker| description.contains(marker));
    let name = info.name.to_ascii_lowercase();
    let host_model = [
        "nvidia",
        "radeon",
        "intel(r) graphics",
        "intel(r) uhd",
        "intel(r) iris",
        "intel arc",
        "intel(r) arc",
        "intel hd",
        "iris xe",
        "apple m",
        "adreno",
        "mali",
        "powervr",
        "videocore",
    ]
    .iter()
    .any(|marker| name.contains(marker));
    gpu_pci_id || (virtual_driver && host_model)
}

fn supports_training(
    info: &wgpu::AdapterInfo,
    flags: wgpu::DownlevelFlags,
    limits: &wgpu::Limits,
) -> bool {
    hardware_identity(info)
        && flags.contains(wgpu::DownlevelFlags::COMPUTE_SHADERS)
        && required_limits().check_limits(limits)
}

pub(super) fn adapters() -> Vec<wgpu::Adapter> {
    let native = wgpu::Backends::METAL | wgpu::Backends::VULKAN | wgpu::Backends::DX12;
    let backends = native & wgpu::Instance::enabled_backend_features();
    if backends.is_empty() {
        return Vec::new();
    }
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    pollster::block_on(instance.enumerate_adapters(backends))
        .into_iter()
        .filter(|adapter| {
            supports_training(
                &adapter.get_info(),
                adapter.get_downlevel_capabilities().flags,
                &adapter.limits(),
            )
        })
        .collect()
}

pub(super) struct LocalGpu {
    name: String,
    backend: &'static str,
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::ComputePipeline,
    buffers: TrainingBuffers,
    failed: Arc<AtomicBool>,
}

struct TrainingBuffers {
    group: wgpu::BindGroup,
    input: wgpu::Buffer,
    output: wgpu::Buffer,
    readback: wgpu::Buffer,
}

impl TrainingBuffers {
    fn new(device: &wgpu::Device, pipeline: &wgpu::ComputePipeline) -> Self {
        let buffer = |label, size, usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: size as u64,
                usage,
                mapped_at_creation: false,
            })
        };
        use wgpu::BufferUsages as Usage;
        let input = buffer(
            "Rail reward inputs",
            INPUT_BYTES,
            Usage::STORAGE | Usage::COPY_DST,
        );
        let output = buffer(
            "Rail reward counters",
            OUTPUT_BYTES,
            Usage::STORAGE | Usage::COPY_SRC | Usage::COPY_DST,
        );
        let readback = buffer(
            "Rail reward readback",
            OUTPUT_BYTES,
            Usage::MAP_READ | Usage::COPY_DST,
        );
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Rail reward kernel buffers"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: input.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: output.as_entire_binding(),
                },
            ],
        });
        Self {
            group,
            input,
            output,
            readback,
        }
    }
}

impl LocalGpu {
    pub(super) fn open(adapter: wgpu::Adapter) -> Option<Self> {
        let info = adapter.get_info();
        let backend = native_backend(info.backend)?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("Rail local reward training"),
            required_limits: required_limits(),
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            ..Default::default()
        }))
        .ok()?;
        let failed = Arc::new(AtomicBool::new(false));
        let error = Arc::clone(&failed);
        device.on_uncaptured_error(Arc::new(move |_| error.store(true, Ordering::Release)));
        let lost = Arc::clone(&failed);
        device.set_device_lost_callback(move |_, _| lost.store(true, Ordering::Release));
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Rail integer reward counters"),
            source: wgpu::ShaderSource::Wgsl(include_str!("accumulate.wgsl").into()),
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("Rail reward accumulation"),
            layout: None,
            module: &shader,
            entry_point: Some("accumulate"),
            compilation_options: Default::default(),
            cache: None,
        });
        if failed.load(Ordering::Acquire) {
            return None;
        }
        let buffers = TrainingBuffers::new(&device, &pipeline);
        if failed.load(Ordering::Acquire) {
            return None;
        }
        Some(Self {
            name: info.name,
            backend,
            device,
            queue,
            pipeline,
            buffers,
            failed,
        })
    }

    pub(super) fn report(&self) -> TrainingReport {
        TrainingReport {
            backend: self.backend,
            device_name: Some(self.name.clone()),
            fallback_reason: None,
        }
    }

    pub(super) fn train(&self, batch: &PackedBatch) -> Option<BanditModel> {
        if self.failed.load(Ordering::Acquire) {
            return None;
        }
        self.queue
            .write_buffer(&self.buffers.input, 0, &batch.bytes);
        let mut commands = self.device.create_command_encoder(&Default::default());
        commands.clear_buffer(&self.buffers.output, 0, None);
        {
            let mut pass = commands.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.buffers.group, &[]);
            pass.dispatch_workgroups((COUNTERS as u32).div_ceil(WORKGROUP), 1, 1);
        }
        commands.copy_buffer_to_buffer(
            &self.buffers.output,
            0,
            &self.buffers.readback,
            0,
            OUTPUT_BYTES as u64,
        );
        self.queue.submit([commands.finish()]);
        let (send, receive) = mpsc::sync_channel(1);
        let slice = self.buffers.readback.slice(..);
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = send.send(result);
        });
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: Some(TIMEOUT),
            })
            .ok()?;
        receive.try_recv().ok()?.ok()?;
        let model = batch.model_from_counters(&slice.get_mapped_range().ok()?);
        self.buffers.readback.unmap();
        if self.failed.load(Ordering::Acquire) {
            None
        } else {
            model
        }
    }
}

#[cfg(test)]
#[path = "fallback_tests.rs"]
mod tests;
