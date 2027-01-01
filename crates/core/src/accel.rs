//! Dispatch of the per-pixel heavy operations to the GPU (when available) or the CPU.
//! Every GPU operation falls back to the CPU implementation on error.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use anyhow::{Result, anyhow};
use scantailor_gpu::{GpuContext, GpuInfo, LocalMethod};
use scantailor_imageproc::binarize::{self, BinarizeParams, OTSU_BOUNDS, ThresholdMethod};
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
    mode: AccelMode,
    /// The GPU while it is open. Locked while it opens, so that threads that need it at once
    /// open it once.
    gpu: Mutex<Option<Arc<GpuContext>>>,
    /// The GPU that was opened: it is still known after it is closed.
    info: OnceLock<GpuInfo>,
    /// Why there is no GPU, which is then not looked for again.
    init_error: OnceLock<String>,
    gpu_ops: AtomicU64,
    cpu_ops: AtomicU64,
    fallbacks: AtomicU64,
}

impl std::fmt::Debug for Accelerator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Accelerator")
            .field("mode", &self.mode)
            .field("gpu", &self.info.get().map(|i| &i.name))
            .finish()
    }
}

impl Accelerator {
    /// CPU only.
    pub fn cpu() -> Self {
        Self::lazy(AccelMode::Cpu)
    }

    /// Opens the GPU with the first operation that runs on it, for a program that may run none:
    /// an open GPU takes hundreds of MB, of the program and of the card. When there is none, the
    /// operations run on the CPU, with [`AccelMode::Gpu`] too.
    pub fn lazy(mode: AccelMode) -> Self {
        Self {
            mode,
            gpu: Mutex::new(None),
            info: OnceLock::new(),
            init_error: OnceLock::new(),
            gpu_ops: AtomicU64::new(0),
            cpu_ops: AtomicU64::new(0),
            fallbacks: AtomicU64::new(0),
        }
    }

    /// Opens the GPU. `Auto` silently falls back to the CPU if no GPU can be opened; `Gpu` fails
    /// instead.
    pub fn new(mode: AccelMode) -> Result<Self> {
        let accel = Self::lazy(mode);
        if mode == AccelMode::Gpu {
            let g = accel
                .open()
                .map_err(|e| anyhow!("GPU requested but unavailable: {e}"))?;
            *accel.lock() = Some(g);
        } else {
            accel.gpu();
        }
        Ok(accel)
    }

    fn open(&self) -> scantailor_gpu::Result<Arc<GpuContext>> {
        let g = GpuContext::new()?;
        let _ = self.info.set(g.info().clone());
        Ok(Arc::new(g))
    }

    fn lock(&self) -> MutexGuard<'_, Option<Arc<GpuContext>>> {
        self.gpu.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The GPU, opened now if it is closed; `None` when the operations run on the CPU.
    fn gpu(&self) -> Option<Arc<GpuContext>> {
        if self.mode == AccelMode::Cpu {
            return None;
        }
        let mut gpu = self.lock();
        if gpu.is_none() && self.init_error.get().is_none() {
            match self.open() {
                Ok(g) => *gpu = Some(g),
                Err(e) => {
                    log::warn!("GPU unavailable, using the CPU: {e}");
                    let _ = self.init_error.set(e.to_string());
                }
            }
        }
        gpu.clone()
    }

    /// Closes the GPU, which gives its memory back, until an operation needs it. Those that are
    /// running on it finish first.
    pub fn release(&self) {
        let mut gpu = self.lock();
        let Some(g) = gpu.take() else {
            return;
        };
        // After an operation that failed, wgpu may panic here as well.
        match catch_unwind(AssertUnwindSafe(move || drop(g))) {
            Ok(()) => log::info!("GPU closed until it is needed"),
            Err(_) => log::warn!("the GPU failed while it was closed"),
        }
    }

    pub fn mode(&self) -> AccelMode {
        self.mode
    }

    /// The GPU that runs the operations, open or not. It is opened when it never was: it is not
    /// known before.
    pub fn gpu_info(&self) -> Option<&GpuInfo> {
        if self.info.get().is_none() {
            self.gpu();
        }
        // One that did not open again is no longer used.
        self.info.get().filter(|_| self.init_error.get().is_none())
    }

    /// Why no GPU is used, once one was looked for.
    pub fn init_error(&self) -> Option<&str> {
        self.init_error.get().map(String::as_str)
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
        if let Some(g) = self.gpu() {
            match gpu_op(&g) {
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
        self.binarize_within(gray, params, mask, OTSU_BOUNDS)
    }

    /// [`Accelerator::binarize`] with the adjusted threshold of Otsu's method within `bounds`.
    pub fn binarize_within(
        &self,
        gray: &GrayImage,
        params: &BinarizeParams,
        mask: Option<&BinaryImage>,
        bounds: (u8, u8),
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
                if (self.mode == AccelMode::Gpu || matches!(m, LocalMethod::Wolf { .. }))
                    && self.gpu().is_some() =>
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
                binarize::binarize_within(gray, params, mask, bounds)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// These tests run with a GPU and without: an operation that needs one either opens it or
    /// tells why it cannot.
    fn opened(accel: &Accelerator) -> bool {
        let open = accel.lock().is_some();
        assert_ne!(open, accel.init_error().is_some());
        open
    }

    fn untouched(accel: &Accelerator) -> bool {
        accel.lock().is_none() && accel.info.get().is_none() && accel.init_error().is_none()
    }

    fn page() -> GrayImage {
        let mut g = GrayImage::filled(64, 48, 220);
        for i in 0..48 {
            g.set(i, i, 30);
        }
        g
    }

    fn warp(accel: &Accelerator) -> GrayImage {
        accel.warp_gray(&page(), &Affine2::scale(1.5, 1.5), 40, 30, 255)
    }

    #[test]
    fn lazy_opens_the_gpu_when_it_is_used() {
        let accel = Accelerator::lazy(AccelMode::Auto);
        // Sauvola runs on the CPU unless the GPU is forced.
        let sauvola = BinarizeParams {
            method: ThresholdMethod::Sauvola,
            ..Default::default()
        };
        accel.binarize(&page(), &sauvola, None);
        accel.release();
        assert!(untouched(&accel), "{accel:?}");

        let first = warp(&accel);
        let gpu = opened(&accel);
        accel.release();
        assert!(accel.lock().is_none());
        // It is still known, and telling it does not open it again.
        assert_eq!(accel.gpu_info().is_some(), gpu);
        assert!(accel.lock().is_none());
        assert_eq!(warp(&accel), first);
        assert_eq!(opened(&accel), gpu);
        let s = accel.stats();
        assert_eq!(s.gpu_fallbacks, 0);
        assert_eq!((s.gpu_ops, s.cpu_ops), if gpu { (2, 1) } else { (0, 3) });
    }

    #[test]
    fn asking_for_the_gpu_opens_it() {
        let accel = Accelerator::lazy(AccelMode::Auto);
        let known = accel.gpu_info().is_some();
        assert_eq!(opened(&accel), known);
    }

    /// Threads that need the GPU at once share one.
    #[test]
    fn lazy_opens_one_gpu() {
        let accel = Accelerator::lazy(AccelMode::Auto);
        let gpus: Vec<_> = std::thread::scope(|s| {
            let threads: Vec<_> = (0..4).map(|_| s.spawn(|| accel.gpu())).collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        let shared = accel.lock().clone();
        for g in gpus {
            assert_eq!(g.map(|g| Arc::as_ptr(&g)), shared.as_ref().map(Arc::as_ptr));
        }
    }

    #[test]
    fn cpu_leaves_the_gpu_alone() {
        let accel = Accelerator::cpu();
        warp(&accel);
        assert!(accel.gpu_info().is_none() && untouched(&accel));
        assert_eq!(accel.stats().cpu_ops, 1);
    }
}
