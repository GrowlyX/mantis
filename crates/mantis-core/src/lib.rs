//! Mantis core: the board IR and everything deterministic that reads or writes it.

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
