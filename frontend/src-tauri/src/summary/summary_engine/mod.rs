// Built-in AI summary engine module
// Provides local LLM inference via llama-helper sidecar

pub mod client;
pub mod commands;
pub mod model_manager;
pub mod models;
pub mod sidecar;

pub use client::{force_shutdown_sidecar, generate_with_builtin};
pub use commands::ModelManagerState;
