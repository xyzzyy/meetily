/// Templates embedded in the binary, as (identifier, JSON content).
/// They are the fallback when no custom or bundled file exists.
pub const BUILTIN_TEMPLATES: &[(&str, &str)] = &[
    ("daily_standup", include_str!("../../../templates/daily_standup.json")),
    ("standard_meeting", include_str!("../../../templates/standard_meeting.json")),
];

pub fn get_builtin_template(id: &str) -> Option<&'static str> {
    BUILTIN_TEMPLATES
        .iter()
        .find(|(builtin_id, _)| *builtin_id == id)
        .map(|(_, content)| *content)
}
