use crate::summary::templates;
use serde::{Deserialize, Serialize};
use tauri::Runtime;
#[derive(Debug, Serialize, Deserialize)]
pub struct TemplateInfo {
    pub id: String,
    pub name: String,
    pub description: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TemplateDetails {
    pub id: String,
    pub name: String,
    pub description: String,
    pub sections: Vec<String>,
}

#[tauri::command]
pub async fn api_list_templates<R: Runtime>(
    _app: tauri::AppHandle<R>,
) -> Result<Vec<TemplateInfo>, String> {
    Ok(templates::list_templates()
        .into_iter()
        .map(|(id, name, description)| TemplateInfo {
            id,
            name,
            description,
        })
        .collect())
}

#[tauri::command]
pub async fn api_get_template_details<R: Runtime>(
    _app: tauri::AppHandle<R>,
    template_id: String,
) -> Result<TemplateDetails, String> {
    let template = templates::get_template(&template_id)?;
    Ok(TemplateDetails {
        id: template_id,
        name: template.name,
        description: template.description,
        sections: template
            .sections
            .into_iter()
            .map(|section| section.title)
            .collect(),
    })
}

#[tauri::command]
pub async fn api_validate_template<R: Runtime>(
    _app: tauri::AppHandle<R>,
    template_json: String,
) -> Result<String, String> {
    templates::validate_and_parse_template(&template_json).map(|template| template.name)
}
