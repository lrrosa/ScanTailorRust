//! Dispatch of the per-pixel heavy operations to the GPU (when available) or the CPU.
//! Every GPU operation falls back to the CPU implementation on error.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Result, bail};
use scantailor_gpu::{GpuContext, GpuInfo, LocalMethod};
use scantailor_imageproc::binarize::{self, BinarizeParams, ThresholdMethod};
use scantailor_imageproc::{
    Affine2, BinaryImage, GrayImage, PolynomialSurface, RgbImage, background, transform,
};
use serde::Serialize;

use crate::params::AccelMode;

#[derive(Clone, Debug, Default, Serialize)]
pub struct AccelStats {
    pub gpu_ops: u64,
    pub cpu_ops: u64,
    pub gpu_fallbacks: u64,
}

pub struct Accelerator {
    gpu: Option<Arc<GpuContext>>,
    mode: AccelMode,
    init_error: Option<String>,
    gpu_ops: AtomicU64,
    cpu_ops: AtomicU64,
    fallbacks: AtomicU64,
}

impl std::fmt::Debug for Accelerator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Accelerator")
            .field("mode", &self.mode)
            .field("gpu", &self.gpu_info().map(|i| &i.name))
            .finish()
    }
}

impl Accelerator {
    /// CPU only.
    pub fn cpu() -> Self {
        Self::with(None, AccelMode::Cpu, None)
    }

    fn with(gpu: Option<Arc<GpuContext>>, mode: AccelMode, init_error: Option<String>) -> Self {
        Self {
            gpu,
            mode,
            init_error,
            gpu_ops: AtomicU64::new(0),
            cpu_ops: AtomicU64::new(0),
            fallbacks: AtomicU64::new(0),
        }
    }

    /// `Auto` silently falls back to the CPU if no GPU can be opened; `Gpu` fails instead.
    pub fn new(mode: AccelMode) -> Result<Self> {
        if mode == AccelMode::Cpu {
            return Ok(Self::cpu());
        }
        match GpuContext::new() {
            Ok(g) => Ok(Self::with(Some(Arc::new(g)), mode, None)),
            Err(e) if mode == AccelMode::Auto => {
                log::warn!("GPU unavailable, using the CPU: {e}");
                Ok(Self::with(None, mode, Some(e.to_string())))
            }
            Err(e) => bail!("GPU requested but unavailable: {e}"),
        }
    }

    pub fn mode(&self) -> AccelMode {
        self.mode
    }

    pub fn gpu_info(&self) -> Option<&GpuInfo> {
        self.gpu.as_deref().map(|g| g.info())
    }

    pub fn init_error(&self) -> Option<&str> {
        self.init_error.as_deref()
    }

    pub fn stats(&self) -> AccelStats {
        AccelStats {
            gpu_ops: self.gpu_ops.load(Ordering::Relaxed),
            cpu_ops: self.cpu_ops.load(Ordering::Relaxed),
            gpu_fallbacks: self.fallbacks.load(Ordering::Relaxed),
        }
    }

    /// Runs `gpu_op` if a GPU is present, falling back to `cpu_op`.
    fn run<T>(
        &self,
        what: &str,
        gpu_op: impl FnOnce(&GpuContext) -> scantailor_gpu::Result<T>,
        cpu_op: impl FnOnce() -> T,
    ) -> T {
        if let Some(g) = &self.gpu {
            match gpu_op(g) {
                Ok(v) => {
                    self.gpu_ops.fetch_add(1, Ordering::Relaxed);
                    return v;
                }
                Err(e) => {
                    log::debug!("{what}: GPU failed ({e}), using the CPU");
                    self.fallbacks.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        self.cpu_ops.fetch_add(1, Ordering::Relaxed);
        cpu_op()
    }

    pub fn warp_gray(
        &self,
        src: &GrayImage,
        dst_to_src: &Affine2,
        w: u32,
        h: u32,
        outside: u8,
    ) -> GrayImage {
        self.run(
            "warp_gray",
            |g| g.warp_gray(src, dst_to_src, w, h, outside),
            || transform::warp_gray(src, dst_to_src, w, h, outside),
        )
    }

    pub fn warp_rgb(
        &self,
        src: &RgbImage,
        dst_to_src: &Affine2,
        w: u32,
        h: u32,
        outside: [u8; 3],
    ) -> RgbImage {
        self.run(
            "warp_rgb",
            |g| g.warp_rgb(src, dst_to_src, w, h, outside),
            || transform::warp_rgb(src, dst_to_src, w, h, outside),
        )
    }

    /// Renders the background surface and divides it out (`RaiseAboveBackground`).
    pub fn normalize_illumination(
        &self,
        img: &GrayImage,
        surface: &PolynomialSurface,
    ) -> GrayImage {
        self.run(
            "normalize_illumination",
            |g| g.normalize_illumination(img, surface),
            || {
                let bg = surface.render(img.width(), img.height());
                let mut out = img.clone();
                background::normalize_with_background(&mut out, &bg);
                out
            },
        )
    }

    /// `OutputGenerator::binarize()`: Wolf runs on the GPU, and so do Sauvola and Bradley when
    /// the GPU is forced ([`AccelMode::Gpu`]); the other methods run on the CPU. Sauvola and
    /// Bradley are one cheap pass over an integral image on the CPU, which costs about as much
    /// as moving the image to the GPU and back (see `scantailor-cli --benchmark`). The result is
    /// ANDed with `mask` (black = keep).
    pub fn binarize(
        &self,
        gray: &GrayImage,
        params: &BinarizeParams,
        mask: Option<&BinaryImage>,
    ) -> BinaryImage {
        let w = params.window.max(1);
        let local = match params.method {
            ThresholdMethod::Sauvola => Some(LocalMethod::Sauvola),
            ThresholdMethod::Wolf => Some(LocalMethod::Wolf {
                lower_bound: 1,
                upper_bound: 254,
            }),
            ThresholdMethod::Bradley => Some(LocalMethod::Bradley),
            _ => None,
        };
        match local {
            Some(m)
                if self.gpu.is_some()
                    && (self.mode == AccelMode::Gpu || matches!(m, LocalMethod::Wolf { .. })) =>
            {
                let mut out = self.run(
                    "binarize",
                    |g| g.binarize_local(gray, m, (w, w), params.coef, params.delta),
                    || binarize::binarize(gray, params, None),
                );
                if let Some(mask) = mask {
                    out.and_assign(mask);
                }
                out
            }
            _ => {
                self.cpu_ops.fetch_add(1, Ordering::Relaxed);
                binarize::binarize(gray, params, mask)
            }
        }
    }
}
