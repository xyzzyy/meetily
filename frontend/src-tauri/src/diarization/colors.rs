use std::collections::{HashMap, HashSet};

use once_cell::sync::Lazy;
use serde::Deserialize;

use crate::database::repositories::diarization::MeetingSpeaker;

#[derive(Deserialize)]
pub struct ColorChoice {
    pub value: String,
}

pub static PALETTE: Lazy<Vec<ColorChoice>> = Lazy::new(|| {
    serde_json::from_str(include_str!("../../../src/lib/speaker-colors.json"))
        .expect("The bundled speaker palette must be valid")
});

/// Live labelling's default colours: speaker, overlap and needs-review.
/// Older builds stored them as CSS names. None of these is a colour a speaker
/// was given, so they're replaced with a distinct palette colour.
pub const LIVE_SPEAKER_COLOR: &str = "#3b82f6";
pub const LIVE_OVERLAP_COLOR: &str = "#f97316";
pub const LIVE_REVIEW_COLOR: &str = "#6b7280";
const LIVE_DEFAULT_COLORS: [&str; 6] = [
    LIVE_SPEAKER_COLOR,
    LIVE_OVERLAP_COLOR,
    LIVE_REVIEW_COLOR,
    "blue",
    "orange",
    "gray",
];

/// A stored colour worth keeping: a `#rrggbb` value that isn't a live default.
fn is_assigned_color(color: &str) -> bool {
    color.len() == 7
        && color.starts_with('#')
        && color[1..].chars().all(|c| c.is_ascii_hexdigit())
        && !LIVE_DEFAULT_COLORS.contains(&color)
}

fn next_color(used: &HashSet<String>) -> String {
    if let Some(color) = PALETTE.iter().find(|color| !used.contains(&color.value)) {
        return color.value.clone();
    }
    // Larger meetings still need colours that are easy to tell apart. Golden-angle
    // steps spread the hues; the two dark shades stay readable as text.
    let used: Vec<[f32; 3]> = used.iter().filter_map(|color| rgb(color)).collect();
    let distance = |candidate: &[f32; 3]| {
        used.iter()
            .map(|other| {
                let squared: f32 = other.iter().zip(candidate).map(|(a, b)| (a - b).powi(2)).sum();
                squared.sqrt()
            })
            .fold(f32::INFINITY, f32::min)
    };
    let mut fallback = None;
    for n in 0..400 {
        let lightness = if n % 2 == 0 { 0.28 } else { 0.16 };
        let candidate = hsl(n as f32 * 137.508, 0.65, lightness);
        let distance = distance(&candidate);
        if distance >= MIN_COLOR_DISTANCE {
            return hex(&candidate);
        }
        if distance > 0.0 && fallback.is_none() {
            fallback = Some(hex(&candidate));
        }
    }
    fallback.unwrap_or_else(|| "#000000".into())
}

/// Closest two generated colours may be, as a distance in RGB (0-255 a channel).
const MIN_COLOR_DISTANCE: f32 = 25.0;

fn rgb(color: &str) -> Option<[f32; 3]> {
    let value = u32::from_str_radix(color.strip_prefix('#')?, 16).ok()?;
    Some([16, 8, 0].map(|shift| ((value >> shift) & 255) as f32))
}

fn hex(rgb: &[f32; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb[0] as u8, rgb[1] as u8, rgb[2] as u8)
}

fn hsl(hue: f32, saturation: f32, lightness: f32) -> [f32; 3] {
    let amplitude = saturation * lightness.min(1.0 - lightness);
    [0.0, 8.0, 4.0].map(|offset: f32| {
        let k = (offset + hue / 30.0) % 12.0;
        let channel = lightness - amplitude * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0);
        (channel * 255.0).round()
    })
}

pub fn apply_colors(speakers: &mut [MeetingSpeaker], choices: &HashMap<String, String>) {
    // Ignore live defaults and anything that isn't a hex colour.
    let mut reserved: HashSet<String> = speakers
        .iter()
        .filter_map(|speaker| {
            speaker
                .speaker_color
                .as_ref()
                .filter(|color| is_assigned_color(color))
                .cloned()
        })
        .collect();
    let mut used = HashSet::new();
    for speaker in speakers.iter_mut() {
        let color = speaker
            .speaker_color
            .as_ref()
            .filter(|color| is_assigned_color(color) && !used.contains(*color))
            .cloned()
            .unwrap_or_else(|| next_color(&reserved));
        reserved.insert(color.clone());
        used.insert(color.clone());
        speaker.speaker_color = Some(color);
    }
    // Apply choices after defaults, so changing one speaker leaves the other colors alone.
    let mut used: HashSet<String> = choices.values().cloned().collect();
    for speaker in speakers {
        if let Some(color) = choices.get(&speaker.speaker_id) {
            speaker.speaker_color = Some(color.clone());
        } else {
            let color = speaker.speaker_color.as_ref().unwrap();
            if used.contains(color) {
                speaker.speaker_color = Some(next_color(&used));
            }
            used.insert(speaker.speaker_color.clone().unwrap());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn speakers(count: usize) -> Vec<MeetingSpeaker> {
        (0..count)
            .map(|i| MeetingSpeaker {
                speaker_id: format!("s{i}"),
                speaker_label: format!("Speaker {i}"),
                speaker_color: Some("#3b82f6".into()),
                segment_count: 1,
                verified_segment_count: 0,
            })
            .collect()
    }

    #[test]
    fn replaces_legacy_blue_with_distinct_colors_even_for_large_meetings() {
        let mut rows = speakers(30);
        apply_colors(&mut rows, &HashMap::new());
        let colors: HashSet<_> = rows
            .iter()
            .map(|row| row.speaker_color.as_ref().unwrap())
            .collect();
        assert_eq!(colors.len(), rows.len());
    }

    #[test]
    fn speakers_beyond_the_palette_get_readable_colors_that_look_different() {
        let mut rows = speakers(PALETTE.len() + 20);
        apply_colors(&mut rows, &HashMap::new());
        let colors: Vec<_> = rows.iter().map(|row| row.speaker_color.clone().unwrap()).collect();
        for (index, color) in colors.iter().enumerate().skip(PALETTE.len()) {
            assert!(contrast_on_white(color) >= 4.5, "{color} has low contrast");
            for other in &colors[..index] {
                let (a, b) = (rgb(color).unwrap(), rgb(other).unwrap());
                let distance = a.iter().zip(b).map(|(a, b)| (a - b).powi(2)).sum::<f32>().sqrt();
                assert!(distance >= MIN_COLOR_DISTANCE, "{color} looks like {other}");
            }
        }
    }

    #[test]
    fn live_default_colors_and_names_get_palette_colors() {
        let mut rows = speakers(4);
        for (row, color) in rows.iter_mut().zip(["blue", "gray", LIVE_OVERLAP_COLOR, LIVE_REVIEW_COLOR]) {
            row.speaker_color = Some(color.into());
        }
        apply_colors(&mut rows, &HashMap::new());
        for row in &rows {
            let color = row.speaker_color.as_deref().unwrap();
            assert!(PALETTE.iter().any(|choice| choice.value == color), "{color} is not a palette colour");
        }
    }

    #[test]
    fn changing_one_color_keeps_other_defaults() {
        let mut before = speakers(8);
        apply_colors(&mut before, &HashMap::new());
        let mut after = speakers(8);
        apply_colors(
            &mut after,
            &HashMap::from([("s0".into(), PALETTE[12].value.clone())]),
        );
        assert_eq!(
            after[0].speaker_color.as_deref(),
            Some(PALETTE[12].value.as_str())
        );
        for i in 1..8 {
            assert_eq!(before[i].speaker_color, after[i].speaker_color);
        }
    }

    fn contrast_on_white(color: &str) -> f64 {
        let linear = |value: f32| {
            let value = value as f64 / 255.0;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        let [red, green, blue] = rgb(color).unwrap().map(linear);
        1.05 / (0.2126 * red + 0.7152 * green + 0.0722 * blue + 0.05)
    }

    #[test]
    fn palette_has_readable_text_contrast_on_white() {
        for color in PALETTE.iter() {
            assert!(contrast_on_white(&color.value) >= 4.5, "{} has low contrast", color.value);
        }
    }
}
