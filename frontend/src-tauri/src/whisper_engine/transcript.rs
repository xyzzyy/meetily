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

    pub(super) fn finish(self) -> (String, f32) {
        // Mean decoder probability, not a calibrated probability of speech.
        let confidence = (self.probability_sum / self.tokens.max(1) as f64) as f32;
        // Whisper can split a loop across segments, so check the joined text.
        (shorten_loops(&self.text), confidence)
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

// A decoder loop repeats the same few words many times in a row, at any speed
// and with other text around it. People repeat themselves too, so shorten a run
// only at eight copies, a limit chosen from loops in real recordings.
// Keep one copy in case the decoder started looping after real speech.
const LOOP_COPIES: usize = 8;
const LOOP_WORDS: usize = 5;

fn shorten_loops(text: &str) -> String {
    let words = words(text);
    let mut result = String::with_capacity(text.len());
    let (mut copied, mut i) = (0, 0);
    while i < words.len() {
        let run = (1..=LOOP_WORDS).find_map(|width| {
            let same = words[i..]
                .iter()
                .zip(words.get(i + width..)?)
                .take_while(|(a, b)| a.0 == b.0)
                .count();
            let copies = same / width + 1;
            (copies >= LOOP_COPIES).then_some((width, copies))
        });
        let Some((width, copies)) = run else {
            i += 1;
            continue;
        };
        // Cut between the last words of the first and final copies, so that the
        // punctuation after the run stays.
        result.push_str(&text[copied..words[i + width - 1].1]);
        i += width * copies;
        copied = words[i - 1].1;
    }
    result.push_str(&text[copied..]);
    result
}

/// Each word without case and punctuation, with the byte offset of its end.
fn words(text: &str) -> Vec<(String, usize)> {
    let in_word = |c: char| c.is_alphanumeric() || matches!(c, '\'' | '’');
    let mut words = Vec::new();
    let mut end = 0;
    for part in text.split_inclusive(|c| !in_word(c)) {
        let word = part.trim_end_matches(|c| !in_word(c));
        if !word.is_empty() {
            words.push((word.to_lowercase(), end + word.len()));
        }
        end += part.len();
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(segments: &[&str]) -> String {
        let mut result = Transcript::default();
        for text in segments {
            result.push(text, std::iter::empty());
        }
        result.finish().0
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
            assert_eq!(render(&[text]), text);
        }
    }

    #[test]
    fn drops_only_complete_annotation_segments() {
        assert_eq!(
            render(&[" We agreed. ", "[Applause]", "(MUSIC)", " Next slide. "]),
            "We agreed. Next slide."
        );
        assert_eq!(
            render(&[
                "[Music playing]. (laughter)",
                "[Laughter and applause]",
                " "
            ]),
            ""
        );
        assert_eq!(render(&["We had", "had enough."]), "We had had enough.");
    }

    #[test]
    fn shortens_loops_of_up_to_five_words_anywhere_in_the_text() {
        for (text, expected) in [
            ("yeah ".repeat(50), "yeah"),
            (
                format!("So we agreed, {}", "you ".repeat(50)),
                "So we agreed, you",
            ),
            (
                format!("{}Next item.", "Merci  beaucoup. ".repeat(24)),
                "Merci  beaucoup. Next item.",
            ),
            (format!("Yes{}.", ", yes".repeat(7)), "Yes."),
            (format!("L’été{} fini", "，l’été".repeat(8)), "L’été fini"),
            ("நன்றி? ".repeat(24), "நன்றி?"),
            (
                format!(
                    "{}{}",
                    "no ".repeat(9),
                    "one two three four five. ".repeat(8)
                ),
                "no one two three four five.",
            ),
        ] {
            assert_eq!(render(&[&text]), expected);
        }
        assert_eq!(
            render(&["go go go", "go go go", "go go", "Done."]),
            "go Done."
        );
    }

    #[test]
    fn keeps_repeats_below_the_loop_limit() {
        for text in [
            "No, no, no, no.".to_string(),
            "yeah ".repeat(7),
            format!("Well, {}bye.", "thank you ".repeat(7)),
            "one two three four five six. ".repeat(8),
            "... - ".repeat(10),
        ] {
            assert_eq!(render(&[&text]), text.trim());
        }
    }

    #[test]
    fn confidence_weights_text_tokens_and_never_gates_speech() {
        assert_eq!(Transcript::default().finish(), (String::new(), 0.0));
        let mut result = Transcript::default();
        result.push("[Music]", [1.0].into_iter());
        result.push("Yes.", [0.0, f32::NAN].into_iter());
        result.push("We agree.", [0.5, 1.0].into_iter());
        assert_eq!(result.finish(), ("Yes. We agree.".into(), 0.5));
    }
}
