//! The region picker (its model and its sheet), and the screenshot editor
//! that annotates a held selection or a file (its state, its draw path and
//! the file's sheet). The capture family that drives them lives in
//! `wayland::capture_host` and `wayland::capture_edit`.

pub mod draw;
pub mod editor;
pub mod file;
pub mod marks;
pub mod picker;
