//! Image processing primitives of the ScanTailor Universal Rust port.
//!
//! Every module names the C++ file(s) of `src/imageproc` (or `src/core`) it was ported from.
//! Pure CPU code, parallelized with rayon; `scantailor-gpu` offers accelerated versions of the
//! per-pixel heavy operations with the same semantics.

pub mod background;
pub mod binarize;
pub mod binary;
pub mod conncomp;
pub mod despeckle;
pub mod dewarp;
pub mod drawings;
pub mod filters;
pub mod gauss;
pub mod geom;
pub mod gray;
pub mod influence;
pub mod lone;
pub mod morphology;
pub mod pictures;
pub mod polynomial;
pub mod rasterize;
pub mod reduce;
pub mod scale;
pub mod sedm;
pub mod seedfill;
pub mod skew;
pub mod smooth;
pub mod span;
pub mod speckles;
pub mod textcolor;
pub mod transform;
pub mod whitespace;

pub use binarize::{BinarizeParams, ThresholdMethod};
pub use binary::{BWColor, BinaryImage, Connectivity};
pub use despeckle::DespeckleLevel;
pub use geom::{Affine2, LineF, PointF, Rect, RectF};
pub use gray::{GrayImage, RgbImage};
pub use polynomial::PolynomialSurface;
