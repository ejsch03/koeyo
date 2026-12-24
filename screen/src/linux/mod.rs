//! What sharing and watching take from Linux.
//!
//! The desktop says what's shared, and hands over its pictures through PipeWire (`capture.rs`).
//! What makes them smaller, or draws them, is OpenGL (`egl.rs`), and what encodes and decodes
//! them is VA-API (`va`), which AMD's and Intel's GPUs have. All three pass each other pictures
//! where they are in the GPU's memory.

mod convert;
pub mod decoder;
mod egl;
pub mod encoder;
pub mod gpu;
mod va;

#[cfg(test)]
pub mod testing;
