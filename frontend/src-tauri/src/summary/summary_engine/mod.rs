// Built-in AI summary engine module
// Provides local LLM inference via llama-helper sidecar

pub mod client;
pub mod commands;
pub mod model_manager;
pub mod models;
pub mod sidecar;

// Re-export commonly used types
pub use client::{force_shutdown_sidecar, generate_with_builtin, shutdown_sidecar_gracefully};
pub use commands::*;
pub use model_manager::{ModelInfo, ModelStatus};
pub use models::{get_available_models, get_model_by_name, ModelDef};
