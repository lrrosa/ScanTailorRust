//! GPU acceleration for the ScanTailor Universal Rust port, built on wgpu compute shaders
//! (Vulkan / Direct3D 12 / Metal).
//!
//! Every operation here has a CPU reference implementation in `scantailor-imageproc` with the
//! same semantics; callers are expected to fall back to it when [`GpuContext::new`] fails or an
//! operation returns [`GpuError`] (for example when an image exceeds the device's buffer limits,
//! or the GPU has no memory left). Whatever goes wrong in an operation comes back as an error:
//! wgpu ends the program on the errors that nobody takes ([`GpuContext::guarded`]).
//!
//! Accelerated operations:
//! * [`GpuContext::warp_gray`] / [`GpuContext::warp_rgb`]: affine resampling with supersampled
//!   bilinear interpolation (orthogonal rotation + deskew + crop + DPI change in one pass).
//! * [`GpuContext::normalize_illumination`]: background surface rendering fused with
//!   `RaiseAboveBackground`.
//! * [`GpuContext::binarize_local`]: Sauvola, Wolf and Bradley thresholding from GPU-built
//!   integral images.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use scantailor_imageproc::transform::supersampling;
use scantailor_imageproc::{Affine2, BinaryImage, GrayImage, PolynomialSurface, RgbImage};

#[derive(Debug, thiserror::Error)]
pub enum GpuError {
    #[error("no compatible GPU adapter found: {0}")]
    NoAdapter(String),
    #[error("failed to open the GPU device: {0}")]
    Device(String),
    #[error("data too large for this GPU ({needed} bytes, limit {limit} bytes per buffer)")]
    TooLarge { needed: u64, limit: u64 },
    #[error("not supported on the GPU: {0}")]
    Unsupported(String),
    #[error("GPU readback failed: {0}")]
    Readback(String),
    #[error("out of GPU memory")]
    OutOfMemory,
    #[error("the GPU operation failed: {0}")]
    Operation(String),
    #[error("the GPU device was lost")]
    Lost,
}

pub type Result<T> = std::result::Result<T, GpuError>;

/// Description of the selected adapter.
#[derive(Clone, Debug, serde::Serialize)]
pub struct GpuInfo {
    pub name: String,
    pub backend: String,
    pub device_type: String,
    pub driver: String,
    pub driver_info: String,
    pub max_buffer_binding: u64,
}

/// Local thresholding methods available on the GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalMethod {
    Sauvola,
    Wolf { lower_bound: u8, upper_bound: u8 },
    Bradley,
}

struct Pipelines {
    warp_gray: wgpu::ComputePipeline,
    warp_rgb: wgpu::ComputePipeline,
    normalize: wgpu::ComputePipeline,
    integral_rows: wgpu::ComputePipeline,
    integral_cols: wgpu::ComputePipeline,
    max_dev: wgpu::ComputePipeline,
    threshold: wgpu::ComputePipeline,
}

impl Pipelines {
    fn new(device: &wgpu::Device) -> Self {
        let module = |label: &str, src: &str| {
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(src.into()),
            })
        };
        let pipeline = |m: &wgpu::ShaderModule, entry: &str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: None,
                module: m,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let warp_gray = module("warp_gray", include_str!("shaders/warp_gray.wgsl"));
        let warp_rgb = module("warp_rgb", include_str!("shaders/warp_rgb.wgsl"));
        let normalize = module("normalize", include_str!("shaders/normalize.wgsl"));
        let integral = module("integral", include_str!("shaders/integral.wgsl"));
        let local = module(
            "local_threshold",
            include_str!("shaders/local_threshold.wgsl"),
        );
        Self {
            warp_gray: pipeline(&warp_gray, "main"),
            warp_rgb: pipeline(&warp_rgb, "main"),
            normalize: pipeline(&normalize, "main"),
            integral_rows: pipeline(&integral, "rows"),
            integral_cols: pipeline(&integral, "cols"),
            max_dev: pipeline(&local, "max_dev"),
            threshold: pipeline(&local, "threshold"),
        }
    }
}

/// Runs `op`, which uses `device`, so that whatever goes wrong in it is an error: no memory
/// left on the GPU, a device lost by its driver, or a panic of wgpu, which ends the program on
/// the errors that no scope takes and on some that none can. After a panic, and once the device
/// is lost, the device is not used again (`lost`).
///
/// The scopes take the errors of this thread only: other threads may use the device meanwhile.
fn guarded<T>(
    device: &wgpu::Device,
    lost: &AtomicBool,
    op: impl FnOnce() -> Result<T>,
) -> Result<T> {
    if lost.load(Ordering::Acquire) {
        return Err(GpuError::Lost);
    }
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let result = catch_unwind(AssertUnwindSafe(op));
    // In the reverse order. No memory comes first: the other errors follow from it.
    let errors = [memory.pop(), internal.pop(), validation.pop()].map(pollster::block_on);
    let Ok(result) = result else {
        if !lost.swap(true, Ordering::AcqRel) {
            log::warn!("the GPU stopped working; using the CPU from now on");
        }
        return Err(GpuError::Lost);
    };
    if let Some(e) = errors.into_iter().flatten().next() {
        return Err(match e {
            wgpu::Error::OutOfMemory { .. } => GpuError::OutOfMemory,
            e => GpuError::Operation(e.to_string()),
        });
    }
    // What a lost device computes is not an error for wgpu, and is worth nothing.
    match lost.load(Ordering::Acquire) {
        true => Err(GpuError::Lost),
        false => result,
    }
}

pub struct GpuContext {
    device: wgpu::Device,
    queue: wgpu::Queue,
    info: GpuInfo,
    max_binding: u64,
    p: Pipelines,
    /// The device can no longer be used: its driver was reset, or it ran out of memory where
    /// wgpu cannot go on. Every operation fails from then on.
    lost: Arc<AtomicBool>,
}

impl std::fmt::Debug for GpuContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GpuContext")
            .field("info", &self.info)
            .finish()
    }
}

/// Max supported degrees of the background surface in `normalize.wgsl`.
const MAX_HOR_DEGREE: usize = 8;
const MAX_VERT_DEGREE: usize = 5;
/// Integral images of squares are exact in u32 only up to this window area.
const MAX_SQ_WINDOW_AREA: u64 = 66_051;
/// The same for those of the gray levels.
const MAX_WINDOW_AREA: u64 = u32::MAX as u64 / 255;

fn f32_bits(v: f64) -> u32 {
    (v as f32).to_bits()
}

fn affine_params(t: &Affine2) -> [u32; 6] {
    [
        f32_bits(t.a),
        f32_bits(t.b),
        f32_bits(t.c),
        f32_bits(t.d),
        f32_bits(t.e),
        f32_bits(t.f),
    ]
}

/// Packs a gray image 4 pixels per word with rows padded to whole words.
fn pack_gray(img: &GrayImage) -> (Vec<u32>, u32) {
    let stride = img.width().div_ceil(4).max(1);
    let mut words = vec![0u32; (stride * img.height()).max(1) as usize];
    let bytes: &mut [u8] = bytemuck::cast_slice_mut(&mut words);
    for y in 0..img.height() {
        let off = (y * stride * 4) as usize;
        bytes[off..off + img.width() as usize].copy_from_slice(img.row(y));
    }
    (words, stride)
}

fn unpack_gray(bytes: &[u8], w: u32, h: u32, stride_words: u32) -> GrayImage {
    let mut out = GrayImage::new(w, h);
    for y in 0..h {
        let off = (y * stride_words * 4) as usize;
        out.row_mut(y)
            .copy_from_slice(&bytes[off..off + w as usize]);
    }
    out
}

/// Packs an RGB image as bytes with rows padded to a multiple of 4 bytes.
fn pack_rgb(img: &RgbImage) -> (Vec<u32>, u32) {
    let stride = (img.width() * 3).div_ceil(4) * 4;
    let mut words = vec![0u32; ((stride / 4) * img.height()).max(1) as usize];
    let bytes: &mut [u8] = bytemuck::cast_slice_mut(&mut words);
    for y in 0..img.height() {
        let off = (y * stride) as usize;
        bytes[off..off + img.width() as usize * 3].copy_from_slice(img.row(y));
    }
    (words, stride)
}

impl GpuContext {
    /// Opens the high-performance adapter. Honors `WGPU_BACKEND` / `WGPU_ADAPTER_NAME`.
    pub fn new() -> Result<Self> {
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: None,
            ..Default::default()
        }))
        .map_err(|e| GpuError::NoAdapter(e.to_string()))?;
        let ai = adapter.get_info();
        if ai.device_type == wgpu::DeviceType::Cpu
            && std::env::var_os("SCANTAILOR_ALLOW_SOFTWARE_GPU").is_none()
        {
            return Err(GpuError::NoAdapter(format!(
                "only a software adapter is available ({})",
                ai.name
            )));
        }
        let limits = adapter.limits();
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("scantailor"),
            required_limits: limits.clone(),
            ..Default::default()
        }))
        .map_err(|e| GpuError::Device(e.to_string()))?;
        let max_binding = limits
            .max_storage_buffer_binding_size
            .min(limits.max_buffer_size);
        let info = GpuInfo {
            name: ai.name.clone(),
            backend: format!("{:?}", ai.backend),
            device_type: format!("{:?}", ai.device_type),
            driver: ai.driver.clone(),
            driver_info: ai.driver_info.clone(),
            max_buffer_binding: max_binding,
        };
        let lost = Arc::new(AtomicBool::new(false));
        let on_lost = lost.clone();
        device.set_device_lost_callback(move |reason, message| {
            // The device of a context that is dropped is destroyed, which is no failure.
            if reason != wgpu::DeviceLostReason::Destroyed {
                log::warn!("the GPU device was lost ({message}); using the CPU from now on");
            }
            on_lost.store(true, Ordering::Release);
        });
        let p = guarded(&device, &lost, || Ok(Pipelines::new(&device)))?;
        log::info!(
            "GPU: {} ({}, {})",
            info.name,
            info.backend,
            info.device_type
        );
        Ok(Self {
            device,
            queue,
            info,
            max_binding,
            p,
            lost,
        })
    }

    /// Runs `op`, which uses the device, turning whatever goes wrong in it into an error
    /// ([`guarded`]).
    fn guarded<T>(&self, op: impl FnOnce() -> Result<T>) -> Result<T> {
        guarded(&self.device, &self.lost, op)
    }

    /// A buffer of `size` bytes, or the error of its creation: wgpu gives an unusable buffer
    /// when there is no memory for it, and tells it in the error scope of the thread.
    fn buffer(
        &self,
        label: &str,
        size: u64,
        usage: wgpu::BufferUsages,
        mapped_at_creation: bool,
    ) -> Result<wgpu::Buffer> {
        self.guarded(|| {
            Ok(self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage,
                mapped_at_creation,
            }))
        })
    }

    /// A storage buffer that holds `contents`, whose length is a multiple of 4.
    fn buffer_of(&self, label: &str, contents: &[u8]) -> Result<wgpu::Buffer> {
        let usage = wgpu::BufferUsages::STORAGE
            | wgpu::BufferUsages::COPY_SRC
            | wgpu::BufferUsages::COPY_DST;
        let buf = self.buffer(label, contents.len() as u64, usage, true)?;
        buf.get_mapped_range_mut(..)
            .map_err(|e| GpuError::Operation(e.to_string()))?
            .copy_from_slice(contents);
        buf.unmap();
        Ok(buf)
    }

    pub fn info(&self) -> &GpuInfo {
        &self.info
    }

    fn check_size(&self, bytes: u64) -> Result<()> {
        if bytes > self.max_binding {
            Err(GpuError::TooLarge {
                needed: bytes,
                limit: self.max_binding,
            })
        } else {
            Ok(())
        }
    }

    fn upload(&self, label: &str, words: &[u32]) -> Result<wgpu::Buffer> {
        self.check_size(words.len() as u64 * 4)?;
        self.buffer_of(label, bytemuck::cast_slice(words))
    }

    /// Uploads a gray image packed 4 pixels per word, rows padded to whole words; returns the
    /// buffer and the row stride in words. Images whose width is a multiple of 4 are already in
    /// that layout and go up without a copy.
    fn upload_gray(&self, img: &GrayImage) -> Result<(wgpu::Buffer, u32)> {
        if img.width().is_multiple_of(4) && !img.data().is_empty() {
            self.check_size(img.data().len() as u64)?;
            return Ok((self.buffer_of("src", img.data())?, img.width() / 4));
        }
        let (words, stride) = pack_gray(img);
        Ok((self.upload("src", &words)?, stride))
    }

    fn storage(&self, label: &str, bytes: u64) -> Result<wgpu::Buffer> {
        let bytes = bytes.max(4).next_multiple_of(4);
        self.check_size(bytes)?;
        let usage = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC;
        self.buffer(label, bytes, usage, false)
    }

    /// Records one dispatch with the given `(binding, buffer)` pairs.
    fn dispatch(
        &self,
        enc: &mut wgpu::CommandEncoder,
        pipeline: &wgpu::ComputePipeline,
        bindings: &[(u32, &wgpu::Buffer)],
        groups: (u32, u32),
    ) -> Result<()> {
        let max = self.device.limits().max_compute_workgroups_per_dimension;
        if groups.0 > max || groups.1 > max {
            return Err(GpuError::TooLarge {
                needed: groups.0.max(groups.1) as u64,
                limit: max as u64,
            });
        }
        let layout = pipeline.get_bind_group_layout(0);
        let entries: Vec<wgpu::BindGroupEntry> = bindings
            .iter()
            .map(|(b, buf)| wgpu::BindGroupEntry {
                binding: *b,
                resource: buf.as_entire_binding(),
            })
            .collect();
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &layout,
            entries: &entries,
        });
        let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: None,
            timestamp_writes: None,
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &bind_group, &[]);
        pass.dispatch_workgroups(groups.0.max(1), groups.1.max(1), 1);
        Ok(())
    }

    /// Submits `enc`, then copies `buf` back to the host.
    fn finish_and_read(
        &self,
        mut enc: wgpu::CommandEncoder,
        buf: &wgpu::Buffer,
    ) -> Result<Vec<u8>> {
        let size = buf.size();
        let usage = wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST;
        let staging = self.buffer("readback", size, usage, false)?;
        enc.copy_buffer_to_buffer(buf, 0, &staging, 0, size);
        self.queue.submit([enc.finish()]);
        let (tx, rx) = mpsc::channel();
        staging.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        // Waiting for a lost device makes wgpu panic.
        if self.lost.load(Ordering::Acquire) {
            return Err(GpuError::Lost);
        }
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| GpuError::Readback(e.to_string()))?;
        rx.recv()
            .map_err(|e| GpuError::Readback(e.to_string()))?
            .map_err(|e| GpuError::Readback(e.to_string()))?;
        let data = staging
            .slice(..)
            .get_mapped_range()
            .map_err(|e| GpuError::Readback(e.to_string()))?
            .to_vec();
        staging.unmap();
        Ok(data)
    }

    fn encoder(&self) -> wgpu::CommandEncoder {
        self.device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None })
    }

    /// GPU version of `scantailor_imageproc::transform::warp_gray`.
    pub fn warp_gray(
        &self,
        src: &GrayImage,
        dst_to_src: &Affine2,
        dst_w: u32,
        dst_h: u32,
        outside: u8,
    ) -> Result<GrayImage> {
        if src.is_empty() || dst_w == 0 || dst_h == 0 {
            return Ok(GrayImage::filled(dst_w, dst_h, outside));
        }
        self.guarded(|| {
            let (sbuf, src_stride) = self.upload_gray(src)?;
            let dst_stride = dst_w.div_ceil(4);
            let mut params = vec![
                src.width(),
                src.height(),
                src_stride,
                dst_w,
                dst_h,
                dst_stride,
                supersampling(dst_to_src),
                outside as u32,
            ];
            params.extend_from_slice(&affine_params(dst_to_src));
            let pbuf = self.upload("params", &params)?;
            let dbuf = self.storage("dst", dst_stride as u64 * dst_h as u64 * 4)?;
            let mut enc = self.encoder();
            self.dispatch(
                &mut enc,
                &self.p.warp_gray,
                &[(0, &pbuf), (1, &sbuf), (2, &dbuf)],
                (dst_stride.div_ceil(16), dst_h.div_ceil(16)),
            )?;
            let bytes = self.finish_and_read(enc, &dbuf)?;
            Ok(unpack_gray(&bytes, dst_w, dst_h, dst_stride))
        })
    }

    /// GPU version of `scantailor_imageproc::transform::warp_rgb`.
    pub fn warp_rgb(
        &self,
        src: &RgbImage,
        dst_to_src: &Affine2,
        dst_w: u32,
        dst_h: u32,
        outside: [u8; 3],
    ) -> Result<RgbImage> {
        if src.width() == 0 || src.height() == 0 || dst_w == 0 || dst_h == 0 {
            return Ok(RgbImage::filled(dst_w, dst_h, outside));
        }
        self.guarded(|| {
            let (words, src_stride) = pack_rgb(src);
            let dst_stride = (dst_w * 3).div_ceil(4) * 4;
            let outside_packed =
                outside[0] as u32 | (outside[1] as u32) << 8 | (outside[2] as u32) << 16;
            let mut params = vec![
                src.width(),
                src.height(),
                src_stride,
                dst_w,
                dst_h,
                dst_stride,
                supersampling(dst_to_src),
                outside_packed,
            ];
            params.extend_from_slice(&affine_params(dst_to_src));
            let pbuf = self.upload("params", &params)?;
            let sbuf = self.upload("src", &words)?;
            let dbuf = self.storage("dst", dst_stride as u64 * dst_h as u64)?;
            let mut enc = self.encoder();
            self.dispatch(
                &mut enc,
                &self.p.warp_rgb,
                &[(0, &pbuf), (1, &sbuf), (2, &dbuf)],
                (dst_w.div_ceil(4).div_ceil(16), dst_h.div_ceil(16)),
            )?;
            let bytes = self.finish_and_read(enc, &dbuf)?;
            let mut data = Vec::with_capacity(dst_w as usize * dst_h as usize * 3);
            for y in 0..dst_h {
                let off = (y * dst_stride) as usize;
                data.extend_from_slice(&bytes[off..off + dst_w as usize * 3]);
            }
            Ok(RgbImage::from_raw(dst_w, dst_h, data))
        })
    }

    /// Renders `surface` at the image size and applies `RaiseAboveBackground`
    /// (GPU version of `scantailor_imageproc::background::normalize_with_background`).
    pub fn normalize_illumination(
        &self,
        img: &GrayImage,
        surface: &PolynomialSurface,
    ) -> Result<GrayImage> {
        if surface.hor_degree > MAX_HOR_DEGREE || surface.vert_degree > MAX_VERT_DEGREE {
            return Err(GpuError::Unsupported(format!(
                "background surface of degree {}x{}",
                surface.hor_degree, surface.vert_degree
            )));
        }
        if img.is_empty() {
            return Ok(img.clone());
        }
        self.guarded(|| {
            let (sbuf, stride) = self.upload_gray(img)?;
            let mut params = vec![
                img.width(),
                img.height(),
                stride,
                surface.hor_degree as u32,
                surface.vert_degree as u32,
            ];
            params.extend(surface.coeffs.iter().map(|&c| f32_bits(c)));
            let pbuf = self.upload("params", &params)?;
            let dbuf = self.storage("dst", stride as u64 * img.height() as u64 * 4)?;
            let mut enc = self.encoder();
            self.dispatch(
                &mut enc,
                &self.p.normalize,
                &[(0, &pbuf), (1, &sbuf), (2, &dbuf)],
                (stride.div_ceil(16), img.height().div_ceil(16)),
            )?;
            let bytes = self.finish_and_read(enc, &dbuf)?;
            Ok(unpack_gray(&bytes, img.width(), img.height(), stride))
        })
    }

    /// Local thresholding (GPU version of `binarize_sauvola` / `binarize_wolf` /
    /// `binarize_bradley`). Results may differ from the CPU on a tiny fraction of pixels whose
    /// value sits exactly on the threshold, because the GPU computes in f32.
    pub fn binarize_local(
        &self,
        gray: &GrayImage,
        method: LocalMethod,
        win: (u32, u32),
        k: f64,
        delta: i32,
    ) -> Result<BinaryImage> {
        let (w, h) = gray.size();
        if w == 0 || h == 0 {
            return Ok(BinaryImage::new(w, h));
        }
        let win = (win.0.max(1), win.1.max(1));
        let (area, limit) = match method {
            // Only the part of the window that is on the image is summed.
            LocalMethod::Bradley => (win.0.min(w) as u64 * win.1.min(h) as u64, MAX_WINDOW_AREA),
            _ => (win.0 as u64 * win.1 as u64, MAX_SQ_WINDOW_AREA),
        };
        if area > limit {
            return Err(GpuError::Unsupported(format!(
                "window {}x{} is too large for 32-bit integral images",
                win.0, win.1
            )));
        }
        self.guarded(|| {
            let (sbuf, stride) = self.upload_gray(gray)?;
            let wpl = w.div_ceil(32);
            let n = w as u64 * h as u64 * 4;
            let sum1 = self.storage("sum1", n)?;
            let sum2 = self.storage("sum2", n)?;
            let (method_id, lower, upper) = match method {
                LocalMethod::Sauvola => (0u32, 0u32, 255u32),
                LocalMethod::Wolf {
                    lower_bound,
                    upper_bound,
                } => (1, lower_bound as u32, upper_bound as u32),
                LocalMethod::Bradley => (2, 0, 255),
            };
            let mut params = vec![
                w,
                h,
                stride,
                wpl,
                win.0,
                win.1,
                method_id,
                f32_bits(k),
                delta as u32,
                lower,
                upper,
                // Only Wolf needs the darkest gray level (a pass over the whole image).
                if matches!(method, LocalMethod::Wolf { .. }) {
                    gray.darkest() as u32
                } else {
                    0
                },
                f32_bits(1.0),
            ];
            let pbuf = self.upload("params", &params)?;
            let mut enc = self.encoder();
            self.dispatch(
                &mut enc,
                &self.p.integral_rows,
                &[(0, &pbuf), (1, &sbuf), (2, &sum1), (3, &sum2)],
                (h, 1),
            )?;
            self.dispatch(
                &mut enc,
                &self.p.integral_cols,
                &[(0, &pbuf), (2, &sum1), (3, &sum2)],
                (w.div_ceil(64), 1),
            )?;
            if let LocalMethod::Wolf { .. } = method {
                let maxbuf = self.upload("max_dev", &[0u32])?;
                self.dispatch(
                    &mut enc,
                    &self.p.max_dev,
                    &[(0, &pbuf), (2, &sum1), (3, &sum2), (4, &maxbuf)],
                    (w.div_ceil(256), h),
                )?;
                let bytes = self.finish_and_read(enc, &maxbuf)?;
                let max_dev =
                    f32::from_bits(u32::from_le_bytes(bytes[0..4].try_into().unwrap())).max(1.0);
                params[12] = max_dev.to_bits();
                self.queue
                    .write_buffer(&pbuf, 0, bytemuck::cast_slice(&params));
                enc = self.encoder();
            }
            let obuf = self.storage("bw", wpl as u64 * h as u64 * 4)?;
            self.dispatch(
                &mut enc,
                &self.p.threshold,
                &[(0, &pbuf), (1, &sbuf), (2, &sum1), (3, &sum2), (4, &obuf)],
                (w.div_ceil(256), h),
            )?;
            let bytes = self.finish_and_read(enc, &obuf)?;
            let mut out = BinaryImage::new(w, h);
            let words: &[u32] = bytemuck::cast_slice(&bytes);
            let len = out.data().len();
            out.data_mut().copy_from_slice(&words[..len]);
            Ok(out)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use scantailor_imageproc::{background, binarize, transform};

    fn gpu() -> Option<GpuContext> {
        match GpuContext::new() {
            Ok(g) => Some(g),
            Err(e) => {
                eprintln!("skipping GPU test: {e}");
                None
            }
        }
    }

    /// What fails on the GPU is an error, not the end of the program, and the device goes on
    /// unless it is lost.
    #[test]
    fn failures_are_errors() {
        let Some(g) = gpu() else { return };
        let src = test_image(64, 48);
        let warp = || g.warp_gray(&src, &Affine2::scale(1.0, 1.0), 64, 48, 255);
        let whole = warp().unwrap();
        // More than a buffer may hold: wgpu refuses it, and ends the program when no scope
        // takes the error.
        let limit = g.device.limits().max_buffer_size;
        let e = g.buffer("huge", limit + 4, wgpu::BufferUsages::STORAGE, false);
        assert!(matches!(e, Err(GpuError::Operation(_))), "{e:?}");
        // One that is mapped fails there, before anything is written to it.
        let e = g.buffer("huge", limit + 4, wgpu::BufferUsages::STORAGE, true);
        assert!(matches!(e, Err(GpuError::Operation(_))), "{e:?}");
        assert_eq!(warp().unwrap(), whole);
        // A device that is gone.
        g.device.destroy();
        let _ = warp();
        let _ = g.device.poll(wgpu::PollType::Poll);
        assert!(matches!(warp(), Err(GpuError::Lost)), "{:?}", warp());
        let e = g.binarize_local(&src, LocalMethod::Bradley, (9, 9), 0.3, 0);
        assert!(matches!(e, Err(GpuError::Lost)), "{e:?}");
    }

    /// The sum of a window has 32 bits: more of the image than it can hold is for the CPU.
    #[test]
    fn windows_larger_than_the_image() {
        let Some(g) = gpu() else { return };
        let small = test_image(300, 200);
        let bw = g
            .binarize_local(&small, LocalMethod::Bradley, (u32::MAX, u32::MAX), 0.3, 0)
            .unwrap();
        let mut diff = binarize::binarize_bradley(&small, (u32::MAX, u32::MAX), 0.3, 0);
        diff.xor_assign(&bw);
        assert!(diff.count_black() < 60, "{} differ", diff.count_black());

        let large = GrayImage::filled(4200, 4200, 255);
        let run = |win| g.binarize_local(&large, LocalMethod::Bradley, (win, win), 0.3, 0);
        assert_eq!(run(4100).unwrap().count_black(), 0);
        for win in [4200, 100_000] {
            assert!(matches!(run(win), Err(GpuError::Unsupported(_))), "{win}");
        }
    }

    /// A panic inside an operation is an error too, after which the device is not used.
    #[test]
    fn panics_are_errors() {
        let Some(g) = gpu() else { return };
        let e: Result<()> = g.guarded(|| panic!("a test of a panic inside a GPU operation"));
        assert!(matches!(e, Err(GpuError::Lost)), "{e:?}");
        let src = test_image(16, 16);
        let e = g.warp_gray(&src, &Affine2::scale(1.0, 1.0), 16, 16, 255);
        assert!(matches!(e, Err(GpuError::Lost)), "{e:?}");
    }

    fn test_image(w: u32, h: u32) -> GrayImage {
        let mut g = GrayImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let bg = 150.0 + 90.0 * x as f64 / w as f64;
                let text = (y % 23 < 5) && (x % 37 < 25);
                g.set(x, y, if text { (bg * 0.3) as u8 } else { bg as u8 });
            }
        }
        g
    }

    fn max_abs_diff(a: &[u8], b: &[u8]) -> u8 {
        a.iter()
            .zip(b)
            .map(|(x, y)| x.abs_diff(*y))
            .max()
            .unwrap_or(0)
    }

    #[test]
    fn warp_matches_cpu() {
        let Some(g) = gpu() else { return };
        let src = test_image(301, 211);
        let t = Affine2::rotate_deg_around(3.5, scantailor_imageproc::PointF::new(150.0, 100.0))
            .then_after(&Affine2::scale(1.7, 1.7));
        let cpu = transform::warp_gray(&src, &t, 180, 125, 255);
        let gpu = g.warp_gray(&src, &t, 180, 125, 255).unwrap();
        assert!(max_abs_diff(cpu.data(), gpu.data()) <= 1);

        let rgb = RgbImage::from_raw(
            301,
            211,
            src.data()
                .iter()
                .flat_map(|&v| [v, v / 2, 255 - v])
                .collect(),
        );
        let cpu = transform::warp_rgb(&rgb, &t, 181, 125, [255, 0, 255]);
        let gpu = g.warp_rgb(&rgb, &t, 181, 125, [255, 0, 255]).unwrap();
        assert!(max_abs_diff(cpu.data(), gpu.data()) <= 1);
    }

    #[test]
    fn normalize_matches_cpu() {
        let Some(g) = gpu() else { return };
        let img = test_image(403, 297);
        let surface = background::estimate_background(&img, None);
        let mut cpu = img.clone();
        background::normalize_with_background(&mut cpu, &surface.render(403, 297));
        let gpu = g.normalize_illumination(&img, &surface).unwrap();
        let diff = cpu
            .data()
            .iter()
            .zip(gpu.data())
            .filter(|(a, b)| a.abs_diff(**b) > 3)
            .count();
        assert!(diff * 1000 < cpu.data().len(), "{diff} pixels differ");
    }

    #[test]
    fn local_threshold_matches_cpu() {
        let Some(g) = gpu() else { return };
        let img = test_image(517, 333);
        let cases = [
            (
                LocalMethod::Sauvola,
                binarize::binarize_sauvola(&img, (41, 41), 0.3, 0),
            ),
            (
                LocalMethod::Wolf {
                    lower_bound: 1,
                    upper_bound: 254,
                },
                binarize::binarize_wolf(&img, (41, 41), 1, 254, 0.3, 0),
            ),
            (
                LocalMethod::Bradley,
                binarize::binarize_bradley(&img, (41, 41), 0.3, 0),
            ),
        ];
        for (method, cpu) in cases {
            let gpu = g.binarize_local(&img, method, (41, 41), 0.3, 0).unwrap();
            let mut x = cpu.clone();
            x.xor_assign(&gpu);
            let diff = x.count_black();
            assert!(
                diff * 1000 < (517 * 333) as u64,
                "{method:?}: {diff} pixels differ"
            );
        }
    }
}
