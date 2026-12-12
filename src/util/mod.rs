//! Small internal utility modules.

#![allow(dead_code)]

pub(crate) mod display_name;
pub(crate) mod mime;

#[cfg(target_os = "linux")]
pub(crate) mod file_url;
