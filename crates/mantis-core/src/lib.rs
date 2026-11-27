//! Mantis core: the board IR and everything deterministic that reads or writes it.

// Geometry indexes several arrays by axis in one loop, `Pt::add` reads better than an
// operator at the call sites that use it, and the board's tables are clearer inline.
#![allow(clippy::needless_range_loop, clippy::should_implement_trait, clippy::type_complexity)]

pub mod blocks;
pub mod board;
pub mod check;
pub mod easyeda;
pub mod footprint;
pub mod geom;
pub mod mech;
pub mod model3d;
pub mod parts;
pub mod place;
pub mod route;
pub mod sexpr;
pub mod wires;
pub mod silk;

pub use board::Board;
pub use parts::Library;
