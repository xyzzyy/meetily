//! Custom JSON templates override bundled resources and embedded defaults.

mod defaults;
mod loader;
mod types;

// Re-export public API
pub use loader::{
    get_template, list_template_ids, list_templates, set_bundled_templates_dir,
    validate_and_parse_template,
};
pub use types::{Template, TemplateSection};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_templates_are_valid_and_discoverable() {
        let ids = list_template_ids();
        assert!(!defaults::BUILTINS.is_empty());
        for &(id, json) in defaults::BUILTINS {
            let template = validate_and_parse_template(json).unwrap();
            assert!(!template.name.is_empty() && !template.description.is_empty());
            assert!(ids.iter().any(|key| key == id));
            assert_eq!(defaults::get_builtin_template(id), Some(json));
            get_template(id).unwrap();
        }
    }
}
