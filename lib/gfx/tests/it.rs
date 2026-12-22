//! Every integration test of stencil-gfx, linked into one binary: one link
//! of the crate and its dependencies instead of one per test file. nextest
//! still runs each test in a process of its own.

use stencil_gfx as gfx;

#[path = "support/device.rs"]
mod test_gpu;

mod cpu;
mod crowded;
mod custom;
mod d3d11_uploads;
mod fragment;
mod glass;
mod gles;
mod glyph_churn;
mod hlsl;
/// The loop caps every 2D module starts with, as the renderer declares them
/// (`gles`, `hlsl`).
#[path = "../src/limits.rs"]
mod limits;
mod metal_present;
mod msl;
mod native_effects;
#[cfg(feature = "custom-gpu")]
mod node;
mod offscreen;
mod sense;
