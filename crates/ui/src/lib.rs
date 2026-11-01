//! dwindle's UI, independent of the device, so it builds and runs on the
//! Mac too: whole-pixel geometry, grey surfaces and their rasterizer, text
//! in font classes, and the compositor's core behind a `Panel` trait. See
//! `docs/ui.md` for the design.

pub mod compositor;
pub mod geom;
pub mod surface;
pub mod text;
