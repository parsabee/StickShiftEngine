// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! Why a [`WebGpuRenderer`](crate::WebGpuRenderer) could not be created.

use std::fmt;

/// Why a [`WebGpuRenderer`](crate::WebGpuRenderer) could not be created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebGpuError {
    /// No GPU adapter: the browser has no WebGPU (or it is turned off), or the
    /// machine has no GPU wgpu can use.
    NoAdapter(String),
    /// The adapter would not give a device with the features and limits the
    /// renderer needs.
    NoDevice(String),
    /// The canvas or window could not become a surface, or the surface offers
    /// no format to render into.
    Surface(String),
}

impl fmt::Display for WebGpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoAdapter(why) => write!(f, "no WebGPU adapter: {why}"),
            Self::NoDevice(why) => write!(f, "no WebGPU device: {why}"),
            Self::Surface(why) => write!(f, "no surface to render into: {why}"),
        }
    }
}

impl std::error::Error for WebGpuError {}
