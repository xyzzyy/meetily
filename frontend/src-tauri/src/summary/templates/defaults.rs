pub const BUILTINS: &[(&str, &str)] = &[
    (
        "daily_standup",
        include_str!("../../../templates/daily_standup.json"),
    ),
    (
        "standard_meeting",
        include_str!("../../../templates/standard_meeting.json"),
    ),
];

pub fn get_builtin_template(id: &str) -> Option<&'static str> {
    BUILTINS
        .iter()
        .find(|(key, _)| *key == id)
        .map(|(_, json)| *json)
}
