//! Filter Whisper output before joining segments. Ordinary speech, including
//! repeated words and phrases, must survive even when the model is uncertain.

#[derive(Default)]
pub(super) struct Transcript {
    text: String,
    probability_sum: f64,
    tokens: usize,
}

impl Transcript {
    pub(super) fn push(&mut self, segment: &str, probabilities: impl Iterator<Item = f32>) {
        let text = segment.trim();
        if text.is_empty() || annotations_only(text) {
            return;
        }
        if !self.text.is_empty() {
            self.text.push(' ');
        }
        self.text.push_str(text);
        for p in probabilities.filter(|p| (0.0..=1.0).contains(p)) {
            self.probability_sum += f64::from(p);
            self.tokens += 1;
        }
    }

    pub(super) fn finish(mut self, seconds: f64) -> (String, f32) {
        // Use the whole audio duration as a conservative bound. Whisper can
        // split a loop across segments and token timestamps are disabled.
        if let Some(end) = loop_prefix(&self.text, seconds) {
            self.text.truncate(end);
        }
        // Mean decoder probability, not a calibrated probability of speech.
        let confidence = (self.probability_sum / self.tokens.max(1) as f64) as f32;
        (self.text, confidence)
    }
}

fn annotations_only(mut text: &str) -> bool {
    const LABELS: &[&str] = &[
        "applause",
        "laughter",
        "laughter and applause",
        "music",
        "music playing",
        "silence",
        "background noise",
    ];
    while !text.is_empty() {
        let close = match text.as_bytes()[0] {
            b'[' => ']',
            b'(' => ')',
            _ => return false,
        };
        let Some((label, rest)) = text[1..].split_once(close) else {
            return false;
        };
        if !LABELS
            .iter()
            .any(|known| label.trim().eq_ignore_ascii_case(known))
        {
            return false;
        }
        text = rest.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '.' | ',' | '!'));
    }
    true
}

// Only shorten an exact loop covering the entire output. Require both four
// copies and an implausible rate (>10 whitespace-delimited words per second).
// Keep one copy in case the decoder started looping after real speech.
fn loop_prefix(text: &str, seconds: f64) -> Option<usize> {
    let count = text.split_whitespace().count();
    if count < 4 || count as f64 <= seconds * 10.0 {
        return None;
    }
    let words: Vec<_> = text.split_whitespace().collect();
    for width in 1..=5.min(count / 4) {
        if count % width == 0 && words[width..] == words[..count - width] {
            let mut end = 0;
            for word in &words[..width] {
                end += text[end..].len() - text[end..].trim_start().len() + word.len();
            }
            return Some(end);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(segments: &[&str], seconds: f64) -> String {
        let mut result = Transcript::default();
        for text in segments {
            result.push(text, std::iter::empty());
        }
        result.finish(seconds).0
    }

    #[test]
    fn preserves_spoken_phrases_repetitions_and_non_ascii_text() {
        for text in [
            "Thanks for watching.",
            "Thank you for watching.",
            "Like and subscribe.",
            "Thanks for watching. Thanks for watching. Thanks for watching.",
            "Let's give a round of applause to the team.",
            "We had had enough.",
            "I think that that works.",
            "very very important",
            "one two one two three",
            "I like it. It is good.",
            "I met John. John was late.",
            "Um.",
            "Ah!",
            "Applause",
            "Thank - thank you for watching",
            "好好学习",
            "はいはい",
            "نعم نعم",
            "Merci d’avoir regardé.",
            "[The room burst into laughter]",
            "[Music] We voted.",
            "(laughter continues)",
            "We need [music] here.",
            "[Music",
            "[laughter)",
            "(inaudible)",
        ] {
            assert_eq!(render(&[text], 5.0), text);
        }
    }

    #[test]
    fn drops_only_complete_annotation_segments() {
        assert_eq!(
            render(
                &[" We agreed. ", "[Applause]", "(MUSIC)", " Next slide. "],
                3.0
            ),
            "We agreed. Next slide."
        );
        assert_eq!(
            render(
                &[
                    "[Music playing]. (laughter)",
                    "[Laughter and applause]",
                    " "
                ],
                2.0
            ),
            ""
        );
        assert_eq!(
            render(&["We had", "had enough."], 2.0),
            "We had had enough."
        );
    }

    #[test]
    fn requires_both_an_exact_loop_and_an_excessive_rate() {
        let phrase = "Merci  beaucoup. ";
        let repeated = phrase.repeat(12);
        assert_eq!(render(&[&repeated], 1.0), phrase.trim());
        assert_eq!(render(&[&repeated], 8.0), repeated.trim());
        assert_eq!(
            render(&[&repeated, "Done."], 1.0),
            format!("{repeated}Done.")
        );
        assert_eq!(
            render(&["go go go go", "go go go go", "go go go go"], 1.0),
            "go"
        );
        assert_eq!(render(&["no no no"], 0.1), "no no no");
    }

    #[test]
    fn confidence_weights_text_tokens_and_never_gates_speech() {
        assert_eq!(Transcript::default().finish(1.0), (String::new(), 0.0));
        let mut result = Transcript::default();
        result.push("[Music]", [1.0].into_iter());
        result.push("Yes.", [0.0, f32::NAN].into_iter());
        result.push("We agree.", [0.5, 1.0].into_iter());
        assert_eq!(result.finish(2.0), ("Yes. We agree.".into(), 0.5));
    }
}
