use crate::summary::templates::{self, TemplateInfo};

/// Lists all available templates
///
/// Returns templates from both built-in (embedded) and custom (user data directory) sources.
/// Templates are automatically discovered - no code changes needed to add new templates.
#[tauri::command]
pub async fn api_list_templates() -> Result<Vec<TemplateInfo>, String> {
    Ok(templates::list_templates())
}
