//! Processing pipeline of the ScanTailor Universal Rust port: the six stages of ScanTailor
//! (fix orientation, split pages, deskew, select content, margins, output), a project model
//! with per-image/per-page overrides, and GPU acceleration with a CPU fallback.

pub mod accel;
pub mod archive;
pub mod debug;
pub mod decode;
pub mod finereader;
pub mod geometry;
mod guard;
pub mod io;
mod memory;
pub mod ocr;
pub mod params;
pub mod pdf;
pub mod preview;
pub mod project;
pub mod sample;
pub mod specks;
pub mod stages;
mod tiff_in;

pub use accel::{AccelStats, Accelerator};
pub use io::{Dpi, InputImage, OutputFormat, OutputImage, SourceImage, TiffCompression};
pub use params::{
    AccelMode, ColorMode, ContentOptions, DEFAULT_DEPTH_PERCEPTION, DEFAULT_TEXT_COLORS,
    DEPTH_PERCEPTION_RANGE, DeskewOptions, Despeckling, DewarpCurves, DewarpMode,
    FULL_BOX_SENSITIVITY, HAlign, LayoutDirection, LayoutOptions, LayoutType, Margins, Mode,
    Orientation, OutputOptions, PictureShape, PictureZoneKind, Posterize, ProcessingOptions,
    SplitDetection, TextColor, ThresholdSettings, VAlign,
};
pub use pdf::info::{language_of_text, language_tag};
pub use pdf::write::{PdfBilevelCompression, PdfImageCompression, PdfOptions, PdfReport, PdfStep};
pub use project::{
    AspectOutlier, BatchError, BatchReport, BwZone, ImageAnalysis, ImageOverrides, InkOutside,
    OrientationSource, OutputFiles, OutputRecord, OutputStatus, PageAnalysis, PageId,
    PageOverrides, PagePlan, PipelineStage, Project, ProjectImage, SkewInfo, aspect_outliers,
};
pub use stages::split::{CutLine, SplitLayout, SubPage};

pub use scantailor_gpu as gpu;
pub use scantailor_imageproc as imageproc;
pub use scantailor_imageproc::filters::{Filter, FilterSetting};
pub use scantailor_imageproc::{BinarizeParams, DespeckleLevel, ThresholdMethod};
