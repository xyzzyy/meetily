use super::defaults;
use super::types::{Template, TemplateInfo};
use std::path::{Path, PathBuf};
use log::{debug, info, warn};
use once_cell::sync::Lazy;
use std::sync::RwLock;

// Global storage for the bundled templates directory path
static BUNDLED_TEMPLATES_DIR: Lazy<RwLock<Option<PathBuf>>> = Lazy::new(|| RwLock::new(None));

/// Set the bundled templates directory path (called once at app startup)
pub fn set_bundled_templates_dir(path: PathBuf) {
    info!("Bundled templates directory set to: {:?}", path);
    if let Ok(mut dir) = BUNDLED_TEMPLATES_DIR.write() {
        *dir = Some(path);
    }
}

/// Get the user's custom templates directory path
///
/// Returns the platform-specific application data directory for custom templates:
/// - macOS: ~/Library/Application Support/Meetily/templates/
/// - Windows: %APPDATA%\Meetily\templates\
/// - Linux: ~/.local/share/Meetily/templates/
fn get_custom_templates_dir() -> Option<PathBuf> {
    Some(dirs::data_dir()?.join("Meetily").join("templates"))
}

/// Template directories, highest priority first
fn template_dirs() -> Vec<PathBuf> {
    let bundled = BUNDLED_TEMPLATES_DIR
        .read()
        .ok()
        .and_then(|dir| dir.clone());
    get_custom_templates_dir().into_iter().chain(bundled).collect()
}

fn read_template(dir: &Path, template_id: &str) -> Option<String> {
    let path = dir.join(format!("{}.json", template_id));
    match std::fs::read_to_string(&path) {
        Ok(content) => {
            info!("Loaded template '{}' from {:?}", template_id, path);
            Some(content)
        }
        Err(e) => {
            debug!("No template at {:?}: {}", path, e);
            None
        }
    }
}

/// Load and parse a template by identifier
///
/// This function implements a fallback strategy:
/// 1. Check user's custom templates directory
/// 2. Check bundled resources directory (app templates)
/// 3. Fall back to built-in embedded templates
/// 4. Return error if not found in any location
pub fn get_template(template_id: &str) -> Result<Template, String> {
    let json_content = template_dirs()
        .iter()
        .find_map(|dir| read_template(dir, template_id))
        .or_else(|| defaults::get_builtin_template(template_id).map(str::to_string))
        .ok_or_else(|| {
            format!(
                "Template '{}' not found. Available templates: {}",
                template_id,
                list_template_ids().join(", ")
            )
        })?;

    validate_and_parse_template(&json_content)
}

pub fn validate_and_parse_template(json_content: &str) -> Result<Template, String> {
    let template: Template = serde_json::from_str(json_content)
        .map_err(|e| format!("Failed to parse template JSON: {}", e))?;

    template.validate()?;

    Ok(template)
}

/// List the identifiers of all built-in, bundled, and custom templates
pub fn list_template_ids() -> Vec<String> {
    let mut ids: Vec<String> = defaults::BUILTIN_TEMPLATES
        .iter()
        .map(|(id, _)| id.to_string())
        .collect();

    for dir in template_dirs().iter().filter(|dir| dir.exists()) {
        match std::fs::read_dir(dir) {
            Ok(entries) => ids.extend(entries.flatten().filter_map(|entry| {
                Some(entry.file_name().to_str()?.strip_suffix(".json")?.to_string())
            })),
            Err(e) => warn!("Failed to read templates directory {:?}: {}", dir, e),
        }
    }

    ids.sort();
    ids.dedup();
    ids
}

/// List all available templates with their metadata. Invalid templates are left out.
pub fn list_templates() -> Vec<TemplateInfo> {
    list_template_ids()
        .into_iter()
        .filter_map(|id| match get_template(&id) {
            Ok(template) => Some(TemplateInfo {
                id,
                name: template.name,
                description: template.description,
            }),
            Err(e) => {
                warn!("Failed to load template '{}': {}", id, e);
                None
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_get_builtin_template() {
        let template = get_template("daily_standup");
        assert!(template.is_ok());

        let template = template.unwrap();
        assert_eq!(template.name, "Daily Standup");
        assert!(!template.sections.is_empty());
    }

    #[test]
    fn test_get_nonexistent_template() {
        let result = get_template("nonexistent_template");
        assert!(result.is_err());
    }

    #[test]
    fn test_list_template_ids() {
        let ids = list_template_ids();
        assert!(ids.contains(&"daily_standup".to_string()));
        assert!(ids.contains(&"standard_meeting".to_string()));
    }

    #[test]
    fn test_validate_invalid_json() {
        let result = validate_and_parse_template("invalid json");
        assert!(result.is_err());
    }

    #[test]
    fn the_first_directory_with_a_template_wins() {
        let (custom, bundled) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(bundled.path().join("a.json"), "bundled").unwrap();
        let read = || {
            [custom.path(), bundled.path()]
                .into_iter()
                .find_map(|dir| read_template(dir, "a"))
        };
        assert_eq!(read().as_deref(), Some("bundled"));
        std::fs::write(custom.path().join("a.json"), "custom").unwrap();
        assert_eq!(read().as_deref(), Some("custom"));
    }
}
