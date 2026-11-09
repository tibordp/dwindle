//! dwindle's UI, independent of the device, so it builds and runs on the
//! Mac too:
//!
//! - `geom`, `surface`, `text`: whole-pixel geometry, grey surfaces and
//!   their rasterizer, rich text in font classes.
//! - `compositor`: the compositor's core, behind a `Panel` trait.
//! - `widget`, `component`, `widgets`, `runtime`: the toolkit, with
//!   components that keep their own state, and the runtime that runs one
//!   as an app.
//! - `theme`, `input`: the look, and what input looks like.
//! - `image`: pictures from PNG, JPEG, WebP and GIF files, in the panel's greys.
//! - `keyboard`: the on-screen keyboard.
//! - `gesture`: the swipe that opens the system sheet.
//!
//! See `docs/ui.md` for the design.

pub mod component;
pub mod compositor;
pub mod geom;
pub mod gesture;
pub mod image;
pub mod input;
pub mod keyboard;
pub mod runtime;
pub mod surface;
pub mod text;
pub mod theme;
pub mod widget;
pub mod widgets;
