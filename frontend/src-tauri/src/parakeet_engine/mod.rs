//! Parakeet (NVIDIA NeMo) speech recognition through ONNX Runtime.

pub mod commands;
pub mod model;
pub mod parakeet_engine;

pub use parakeet_engine::{DownloadProgress, ModelInfo, ModelStatus, ParakeetEngine, QuantizationType};
