//! Every integration test of stencil-ui, linked into one binary: one link of
//! the crate and its dependencies instead of one per test file. nextest still
//! runs each test in a process of its own. `frame_allocs` installs the
//! binary's global allocator; it counts only on a thread that turns counting
//! on, so the other tests allocate as they would anywhere.

mod chrome_cases;
mod element_extension;
mod fit_rounds;
mod frame_allocs;
mod gradients;
mod grid_chrome;
mod markup;
mod registered_function;
mod registered_property;
mod render;
mod scoped_urls;
mod size_observer;
mod svg;
mod transform_chrome;
