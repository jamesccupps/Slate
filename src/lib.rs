//! Slate: a fast, simple text editor that handles huge files. The engine (`core`) and the syntax coloring
//! (`highlight`) are shared; each platform has its own window: `ui` on Windows (Win32 and Direct2D), `gtk` on Linux.

pub mod cli;
pub mod convert;
pub mod core;
pub mod edit;
pub mod editorconfig;
pub mod highlight;
pub mod links;
pub mod print;
pub mod settings;
pub mod shortcuts;
pub mod spell;
pub mod split;
pub mod structure;
pub mod theme;
#[cfg(test)]
mod fuzz;
#[cfg(target_os = "linux")]
pub mod gtk;
#[cfg(windows)]
pub mod ui;
