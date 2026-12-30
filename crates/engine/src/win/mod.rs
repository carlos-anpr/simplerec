//! Windows implementation: Windows Graphics Capture, Direct3D 11, Media Foundation and WASAPI.

pub mod audio;
pub mod capture;
pub(crate) mod duplication;
pub mod encoder;
pub(crate) mod mf;
mod nv12;
mod preview;

pub mod sys;
