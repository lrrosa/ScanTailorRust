//! The processing stages, in ScanTailor's order: orientation (a plain rotation, see
//! [`crate::geometry`]), split pages, deskew, select content, margins and output.

pub mod color;
pub mod content;
pub mod deskew;
pub mod dewarp;
pub mod frame;
pub mod holes;
pub mod layout;
pub mod orientation;
pub mod output;
mod slots;
pub(crate) mod spine;
pub mod split;
pub mod vertlines;
