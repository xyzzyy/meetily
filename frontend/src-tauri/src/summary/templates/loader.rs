use super::defaults;
use super::types::Template;
use log::{debug, info, warn};
use once_cell::sync::Lazy;
use std::path::PathBuf;
use std::sync::RwLock;

static BUNDLED_TEMPLATES_DIR: Lazy<RwLock<Option<PathBuf>>> = Lazy::new(|| RwLock::new(None));

/// Set the bundled templates directory path (called once at app startup)
pub fn set_bundled_templates_dir(path: PathBuf) {
    info!("Bundled templates directory set to: {:?}", path);
    if let Ok(mut dir) = BUNDLED_TEMPLATES_DIR.write() {
        *dir = Some(path);
    }
}

fn custom_dir() -> Option<PathBuf> {
    Some(dirs::data_dir()?.join("Meetily/templates"))
}

fn bundled_dir() -> Option<PathBuf> {
    BUNDLED_TEMPLATES_DIR.read().ok()?.clone()
}

fn read_template(dir: Option<PathBuf>, id: &str) -> Option<String> {
    let path = dir?.join(format!("{id}.json"));
    debug!("Checking for template at {path:?}");
    std::fs::read_to_string(path).ok()
}

// A malformed override must report its error instead of falling back.
pub fn get_template(id: &str) -> Result<Template, String> {
    let file = read_template(custom_dir(), id).or_else(|| read_template(bundled_dir(), id));
    let json = file
        .as_deref()
        .or_else(|| defaults::get_builtin_template(id))
        .ok_or_else(|| {
            format!(
                "Template '{id}' not found. Available templates: {}",
                list_template_ids().join(", ")
            )
        })?;
    validate_and_parse_template(json)
}

pub fn validate_and_parse_template(json_content: &str) -> Result<Template, String> {
    let template: Template = serde_json::from_str(json_content)
        .map_err(|e| format!("Failed to parse template JSON: {}", e))?;

    template.validate()?;

    Ok(template)
}

pub fn list_template_ids() -> Vec<String> {
    let mut ids: std::collections::BTreeSet<String> = defaults::BUILTINS
        .iter()
        .map(|(id, _)| id.to_string())
        .collect();
    for dir in [bundled_dir(), custom_dir()].into_iter().flatten() {
        match std::fs::read_dir(&dir) {
            Ok(entries) => {
                for entry in entries.flatten() {
                    if let Some(name) = entry.file_name().to_str().filter(|s| s.ends_with(".json"))
                    {
                        ids.insert(name.trim_end_matches(".json").to_owned());
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => warn!("Failed to read templates directory {dir:?}: {e}"),
        }
    }
    ids.into_iter().collect()
}

pub fn list_templates() -> Vec<(String, String, String)> {
    list_template_ids()
        .into_iter()
        .filter_map(|id| {
            get_template(&id)
                .inspect_err(|e| warn!("Failed to load template '{id}': {e}"))
                .ok()
                .map(|template| (id, template.name, template.description))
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
                .find_map(|dir| read_template(Some(dir.to_path_buf()), "a"))
        };
        assert_eq!(read().as_deref(), Some("bundled"));
        std::fs::write(custom.path().join("a.json"), "custom").unwrap();
        assert_eq!(read().as_deref(), Some("custom"));
    }
}
