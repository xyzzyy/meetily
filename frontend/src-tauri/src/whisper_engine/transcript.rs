//! Filter Whisper output before joining segments. Ordinary speech, including
//! repeated words and phrases, must survive even when the model is uncertain.

use once_cell::sync::Lazy;
use regex::Regex;

/// Minimum consecutive copies that trigger audio-backed loop verification.
/// Real recordings contain 4–6 copy decoder loops, while real speech can also
/// repeat short words (such as "no, no, no, no").
const SUSPECT_LOOP_COPIES: usize = 4;

/// At 8+ consecutive copies, shorten unconditionally even when audio cannot
/// split or rule out a slow loop over ongoing speech.
const HARD_LOOP_COPIES: usize = 8;

/// Maximum words per repeated unit. Covers single words up to full looped
/// Whisper clauses/sentences while keeping per-word loop checks bounded O(N).
const MAX_LOOP_WORDS: usize = 10;

/// Minimum audio-evidence confidence required to keep a 4–7 copy repeat.
const SPOKEN_REPEAT_MIN_CONFIDENCE: f32 = 0.5;

/// Percentage of the original non-loop words that a retry must keep, in order.
const RETRY_MIN_KEPT_PERCENT: usize = 85;

/// Matches Unicode words including letters, numbers, combining marks (such as
/// Indic virama/halant, Thai tone marks, and NFD accents), and internal apostrophes.
static WORD_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"[\p{L}\p{N}][\p{L}\p{N}\p{M}'’]*").expect("valid word regex"));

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

    pub(super) fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Whether the text has a repeat that needs audio evidence.
    pub(super) fn has_loop(&self) -> bool {
        find_loop(&words(&self.text), SUSPECT_LOOP_COPIES, |_| true).is_some()
    }

    /// Whether a re-decode has anything to fix.
    pub(super) fn needs_retry(&self, audio: &AudioLoopEvidence) -> bool {
        loop_to_shorten(&words(&self.text), Some(audio)).is_some()
    }

    /// Whether `retry` can replace this transcript. It must keep the words
    /// outside repeated runs in order, and have exactly the repeats that
    /// `finish_with_audio` would keep in this transcript.
    pub(super) fn accepts_retry(&self, retry: &Transcript, audio: &AudioLoopEvidence) -> bool {
        if retry.is_empty() || !self.needs_retry(audio) || retry.needs_retry(audio) {
            return false;
        }
        let retried = words(&retry.text);
        let retried_text = word_texts(&retried);

        let original = words(&self.text);
        let mut in_run = vec![false; original.len()];
        for run in loop_runs(&original) {
            in_run[run.range()].fill(true);
        }
        let non_loop: Vec<&str> = word_texts(&original)
            .into_iter()
            .zip(in_run)
            .filter_map(|(word, in_run)| (!in_run).then_some(word))
            .collect();
        if common_in_order(&non_loop, &retried_text) * 100 < non_loop.len() * RETRY_MIN_KEPT_PERCENT
        {
            return false;
        }

        repeats(&words(&shorten_loops(&self.text, Some(audio)))) == repeats(&retried)
    }

    #[cfg(test)]
    pub(super) fn finish(self) -> (String, f32) {
        self.finish_with_audio(None)
    }

    pub(super) fn finish_with_audio(self, evidence: Option<&AudioLoopEvidence>) -> (String, f32) {
        // Mean decoder probability, not a calibrated probability of speech.
        let confidence = (self.probability_sum / self.tokens.max(1) as f64) as f32;
        // Whisper can split a loop across segments, so check the joined text.
        let text = shorten_loops(&self.text, evidence);
        (text, confidence)
    }
}

/// Audio-level measurements used to judge whether a 4–7 copy repeat in a
/// Whisper transcript is backed by actual speech in the audio chunk.
#[derive(Debug, Clone, Copy)]
pub(super) struct AudioLoopEvidence {
    /// Active speech duration from Silero VAD when available.
    vad_speech_seconds: Option<f64>,
    /// Active duration estimated from the relative 20 ms RMS envelope.
    energy_speech_seconds: f64,
    /// Distinct speech-rate energy peaks in the smoothed envelope.
    burst_count: usize,
    /// Peak smoothed frame RMS (used only to detect very quiet speech that
    /// Silero VAD can miss).
    peak_rms: f32,
}

impl AudioLoopEvidence {
    /// Analyze 16 kHz mono PCM samples together with an optional Silero VAD
    /// active-speech duration.
    pub(super) fn analyze(audio_16k: &[f32], vad_speech_seconds: Option<f64>) -> Self {
        const SAMPLE_RATE: usize = 16_000;
        const FRAME_SAMPLES: usize = 320; // 20 ms
        const HOP_SAMPLES: usize = 160; // 10 ms (100 frames/sec)
        const MIN_PEAK_GAP_FRAMES: usize = 8; // 80 ms (~12 syllables/sec max)

        if audio_16k.is_empty() {
            return Self {
                vad_speech_seconds,
                energy_speech_seconds: 0.0,
                burst_count: 0,
                peak_rms: 0.0,
            };
        }

        let mut rms_frames = Vec::with_capacity(audio_16k.len() / HOP_SAMPLES + 1);
        let mut start = 0;
        while start < audio_16k.len() {
            let end = (start + FRAME_SAMPLES).min(audio_16k.len());
            let slice = &audio_16k[start..end];
            let mean_sq = slice
                .iter()
                .map(|&s| if s.is_finite() { s * s } else { 0.0 })
                .sum::<f32>()
                / slice.len() as f32;
            rms_frames.push(mean_sq.sqrt());
            if end == audio_16k.len() {
                break;
            }
            start += HOP_SAMPLES;
        }

        // 30 ms moving average smooths single-frame jitter while preserving
        // syllable-rate speech modulation (2–10 Hz).
        let smoothed: Vec<f32> = (0..rms_frames.len())
            .map(|i| {
                let lo = i.saturating_sub(1);
                let hi = (i + 1).min(rms_frames.len() - 1);
                let sum: f32 = rms_frames[lo..=hi].iter().sum();
                sum / (hi - lo + 1) as f32
            })
            .collect();

        let mut sorted = smoothed.clone();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let p10 = sorted[sorted.len() / 10];
        let p90 = sorted[(sorted.len() * 9) / 10];
        let peak_rms = *sorted.last().unwrap_or(&0.0);

        // Using p90.max(peak * 0.65) catches brief speech inside long hum
        // while keeping stationary noise/tones below the modulation cutoff.
        let active_level = p90.max(peak_rms * 0.65);
        let modulation = if p10 > 1e-7 {
            active_level / p10
        } else if active_level > 1e-7 {
            10.0
        } else {
            1.0
        };

        if modulation < 1.6 || peak_rms <= 1e-6 {
            return Self {
                vad_speech_seconds,
                energy_speech_seconds: 0.0,
                burst_count: 0,
                peak_rms,
            };
        }

        let active_threshold = p10 + (active_level - p10) * 0.25;
        let peak_threshold = p10 + (active_level - p10) * 0.30;
        let active_frames = smoothed.iter().filter(|&&v| v >= active_threshold).count();
        let energy_speech_seconds =
            active_frames as f64 * (HOP_SAMPLES as f64 / SAMPLE_RATE as f64);

        let mut burst_count = 0usize;
        let mut last_peak: Option<(usize, f32)> = None;
        let mut min_since_last_peak = f32::MAX;
        for (i, &val) in smoothed.iter().enumerate() {
            if val < min_since_last_peak {
                min_since_last_peak = val;
            }
            let prev = if i > 0 { smoothed[i - 1] } else { 0.0 };
            let next = if i + 1 < smoothed.len() {
                smoothed[i + 1]
            } else {
                0.0
            };
            let is_local_max = val >= prev && val >= next && (val > prev || val > next);
            if !is_local_max || val < peak_threshold {
                continue;
            }
            let separated = match last_peak {
                None => true,
                Some((prev_idx, prev_val)) => {
                    i >= prev_idx + MIN_PEAK_GAP_FRAMES
                        && min_since_last_peak <= prev_val.min(val) * 0.85
                }
            };
            if separated {
                burst_count += 1;
                last_peak = Some((i, val));
                min_since_last_peak = val;
            }
        }
        // Single flat-topped modulated plateau still counts as one burst.
        if burst_count == 0 && active_frames > 0 {
            burst_count = 1;
        }

        Self {
            vad_speech_seconds,
            energy_speech_seconds,
            burst_count,
            peak_rms,
        }
    }

    /// Confidence in [0.0, 1.0] that the audio supports a repeated run of
    /// `run_copies` copies inside a transcript of `total_words` words.
    pub(super) fn spoken_repeat_confidence(&self, total_words: usize, run_copies: usize) -> f32 {
        if total_words == 0 || run_copies == 0 {
            return 1.0;
        }
        // Prefer Silero VAD speech time when available. On very quiet modulated
        // audio (peak RMS < 0.01) that Silero can miss entirely or in part, use
        // the relative energy envelope if it is longer, so quiet speakers survive.
        let active_speech_seconds = match self.vad_speech_seconds {
            Some(vad_s) if self.peak_rms < 0.01 => vad_s.max(self.energy_speech_seconds),
            Some(vad_s) => vad_s,
            None => self.energy_speech_seconds,
        };

        if active_speech_seconds <= 0.0 {
            return 0.0;
        }

        // Normal speech is <= 5.5 words/sec; rapid repeats can reach ~7.5
        // words/sec; >= 10 words/sec of active speech is implausible.
        let words_per_second = total_words as f64 / active_speech_seconds;
        let rate_score = if words_per_second <= 5.5 {
            1.0
        } else if words_per_second >= 10.0 {
            0.0
        } else {
            ((10.0 - words_per_second) / (10.0 - 5.5)) as f32
        };

        // Allow up to two rapid copies per detected energy burst so fast spoken
        // repeats ("no no no no") are not penalized when syllables merge.
        let needed_bursts = (run_copies + 1) / 2;
        let burst_score = (self.burst_count as f32 / needed_bursts.max(1) as f32).min(1.0);

        rate_score.min(burst_score)
    }

    /// Whether the audio supports `run`. Every other loop counts as one spoken
    /// copy (`single_copies` words in total), so that an unsupported loop cannot
    /// raise the speaking rate for a separate, real repeat.
    fn supports(&self, single_copies: usize, run: &LoopRun) -> bool {
        let excess = run.width * (run.copies - 1);
        self.spoken_repeat_confidence(single_copies + excess, run.copies)
            >= SPOKEN_REPEAT_MIN_CONFIDENCE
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
        "blank_audio",
        "blank audio",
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

/// A run of `copies` consecutive copies of a `width`-word unit.
struct LoopRun {
    start: usize,
    width: usize,
    copies: usize,
}

impl LoopRun {
    /// The run of a `width`-word unit that starts at `start`, if the text has
    /// that many words. A unit without a repeat gives one copy.
    fn at(words: &[(String, usize)], start: usize, width: usize) -> Option<Self> {
        let same = words[start..]
            .iter()
            .zip(words.get(start + width..)?)
            .take_while(|(a, b)| a.0 == b.0)
            .count();
        Some(Self {
            start,
            width,
            copies: same / width + 1,
        })
    }

    fn range(&self) -> std::ops::Range<usize> {
        self.start..self.start + self.width * self.copies
    }
}

/// The first loop with `min_copies` or more that `matches`. Checks every start
/// and unit width, so that no loop can hide inside or behind another one.
/// Shorter units come first: a loop is judged after the loops inside its unit.
fn find_loop(
    words: &[(String, usize)],
    min_copies: usize,
    matches: impl Fn(&LoopRun) -> bool,
) -> Option<LoopRun> {
    (1..=MAX_LOOP_WORDS)
        .flat_map(|width| (0..words.len()).map(move |start| (start, width)))
        .filter_map(|(start, width)| LoopRun::at(words, start, width))
        .find(|run| run.copies >= min_copies && matches(run))
}

/// The next loop that must become one copy: any hard loop, then any shorter loop
/// that the audio does not support. This is the only rule for removing words.
fn loop_to_shorten(
    words: &[(String, usize)],
    evidence: Option<&AudioLoopEvidence>,
) -> Option<LoopRun> {
    find_loop(words, HARD_LOOP_COPIES, |_| true).or_else(|| {
        let audio = evidence?;
        find_loop(words, SUSPECT_LOOP_COPIES, |_| true)?;
        let single_copies = single_copy_len(words);
        find_loop(words, SUSPECT_LOOP_COPIES, |run| {
            !audio.supports(single_copies, run)
        })
    })
}

/// Number of words when every loop is one copy.
fn single_copy_len(words: &[(String, usize)]) -> usize {
    let mut words = words.to_vec();
    while let Some(run) = find_loop(&words, SUSPECT_LOOP_COPIES, |_| true) {
        words.drain(run.start + run.width..run.range().end);
    }
    words.len()
}

/// Non-overlapping repeated runs, from left to right.
fn loop_runs(words: &[(String, usize)]) -> Vec<LoopRun> {
    let mut runs = Vec::new();
    let mut start = 0;
    while start < words.len() {
        let run = (1..=MAX_LOOP_WORDS)
            .filter_map(|width| LoopRun::at(words, start, width))
            .find(|run| run.copies >= SUSPECT_LOOP_COPIES);
        start = run.as_ref().map_or(start + 1, |run| run.range().end);
        runs.extend(run);
    }
    runs
}

/// The words of each repeated run, from left to right.
fn repeats(words: &[(String, usize)]) -> Vec<Vec<&str>> {
    loop_runs(words)
        .iter()
        .map(|run| word_texts(&words[run.range()]))
        .collect()
}

fn word_texts(words: &[(String, usize)]) -> Vec<&str> {
    words.iter().map(|(word, _)| word.as_str()).collect()
}

/// Length of the longest common subsequence of two word lists.
fn common_in_order(a: &[&str], b: &[&str]) -> usize {
    let mut row = vec![0; b.len() + 1];
    for word in a {
        let mut diagonal = 0;
        for (j, other) in b.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = if word == other {
                diagonal + 1
            } else {
                above.max(row[j])
            };
            diagonal = above;
        }
    }
    row[b.len()]
}

/// Shorten loops until `loop_to_shorten` finds none. Each step removes words, so
/// this ends, and the result cannot contain a loop that the rule rejects.
fn shorten_loops(text: &str, evidence: Option<&AudioLoopEvidence>) -> String {
    let mut text = text.to_string();
    loop {
        let words = words(&text);
        let Some(run) = loop_to_shorten(&words, evidence) else {
            return text;
        };
        // Cut between the last words of the first and final copies, so that the
        // punctuation after the run stays.
        let first_end = words[run.start + run.width - 1].1;
        let last_end = words[run.range().end - 1].1;
        text.replace_range(first_end..last_end, "");
    }
}

/// Each word without case and surrounding punctuation, with the byte offset of its end.
fn words(text: &str) -> Vec<(String, usize)> {
    WORD_RE
        .find_iter(text)
        .map(|m| {
            let trimmed = m.as_str().trim_end_matches(|c| matches!(c, '\'' | '’'));
            (trimmed.to_lowercase(), m.start() + trimmed.len())
        })
        .collect()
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

    fn render_with_audio(segments: &[&str], audio: &[f32], vad_seconds: Option<f64>) -> String {
        let mut result = Transcript::default();
        for text in segments {
            result.push(text, std::iter::empty());
        }
        let evidence = AudioLoopEvidence::analyze(audio, vad_seconds);
        result.finish_with_audio(Some(&evidence)).0
    }

    /// Generate synthetic pulsed speech-like bursts at 16 kHz.
    fn speech_bursts(count: usize, burst_ms: usize, gap_ms: usize, amplitude: f32) -> Vec<f32> {
        let sr = 16_000usize;
        let burst_len = sr * burst_ms / 1000;
        let gap_len = sr * gap_ms / 1000;
        let mut samples = Vec::with_capacity(count * (burst_len + gap_len));
        for _ in 0..count {
            for n in 0..burst_len {
                let t = n as f32 / sr as f32;
                let env = (std::f32::consts::PI * n as f32 / burst_len as f32).sin();
                samples.push(amplitude * env * (2.0 * std::f32::consts::PI * 220.0 * t).sin());
            }
            samples.extend(std::iter::repeat(0.0_f32).take(gap_len));
        }
        samples
    }

    /// Generate a steady sine tone (stationary non-speech signal).
    fn steady_tone(seconds: f32, amplitude: f32) -> Vec<f32> {
        let sr = 16_000.0_f32;
        let len = (sr * seconds) as usize;
        (0..len)
            .map(|n| amplitude * (2.0 * std::f32::consts::PI * 440.0 * n as f32 / sr).sin())
            .collect()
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
            render(&[
                " We agreed. ",
                "[Applause]",
                "(MUSIC)",
                "[BLANK_AUDIO]",
                " Next slide. "
            ]),
            "We agreed. Next slide."
        );
        assert_eq!(
            render(&[
                "[Music playing]. (laughter)",
                "[Laughter and applause]",
                "[blank audio]",
                " "
            ]),
            ""
        );
        assert_eq!(render(&["We had", "had enough."]), "We had had enough.");
    }

    #[test]
    fn keeps_combining_marks_inside_words() {
        assert_eq!(
            words("நன்றி வணக்கம் நண்பா")
                .into_iter()
                .map(|(w, _)| w)
                .collect::<Vec<_>>(),
            vec!["நன்றி", "வணக்கம்", "நண்பா"]
        );
        assert_eq!(
            words("มา ม่า ม้า")
                .into_iter()
                .map(|(w, _)| w)
                .collect::<Vec<_>>(),
            vec!["มา", "ม่า", "ม้า"]
        );
        // Different Thai tones must not collapse into a false loop.
        let tones = "ม่า ม้า ".repeat(5);
        assert_eq!(render(&[&tones]), tones.trim());
        // A 3-word Tamil loop now stays within MAX_LOOP_WORDS and shortens cleanly.
        let tamil_loop = "நன்றி வணக்கம் நண்பா. ".repeat(8);
        assert_eq!(render(&[&tamil_loop]), "நன்றி வணக்கம் நண்பா.");
        // NFD accented text stays one word and preserves its combining accent.
        let nfd_loop = format!("L'e\u{0301}te\u{0301}{} fini", ", l'e\u{0301}te\u{0301}".repeat(8));
        assert_eq!(render(&[&nfd_loop]), "L'e\u{0301}te\u{0301} fini");
    }

    #[test]
    fn shortens_loops_up_to_ten_words_anywhere_in_the_text() {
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
                "Please like and subscribe to my channel. ".repeat(8),
                "Please like and subscribe to my channel.",
            ),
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
    fn keeps_repeats_below_the_loop_limit_without_audio_evidence() {
        for text in [
            "No, no, no, no.".to_string(),
            "yeah ".repeat(7),
            format!("Well, {}bye.", "thank you ".repeat(7)),
            "one two three four five six seven eight nine ten eleven. ".repeat(8),
            "... - ".repeat(10),
        ] {
            assert_eq!(render(&[&text]), text.trim());
        }
    }

    #[test]
    fn audio_evidence_keeps_real_spoken_repeats_and_shortens_unsupported_loops() {
        // Real spoken "No, no, no, no." (4 bursts over ~1.4s): keep.
        let spoken_four = speech_bursts(4, 220, 120, 0.2);
        assert_eq!(
            render_with_audio(&["No, no, no, no."], &spoken_four, Some(1.1)),
            "No, no, no, no."
        );

        // Real quiet spoken repeat missed by Silero VAD: relative envelope keeps it.
        let quiet_four = speech_bursts(4, 220, 120, 0.003);
        assert_eq!(
            render_with_audio(&["No, no, no, no."], &quiet_four, Some(0.0)),
            "No, no, no, no."
        );

        // 5-copy Whisper loop over a steady tone (no speech): shorten to one copy.
        let tone = steady_tone(4.0, 0.2);
        assert_eq!(
            render_with_audio(&["you you you you you"], &tone, Some(0.0)),
            "you"
        );

        // 5-copy phrase loop (10 words) inside only 0.6s of real speech: implausible rate -> shorten.
        let brief_speech = speech_bursts(2, 220, 80, 0.2);
        assert_eq!(
            render_with_audio(
                &["Thank you. Thank you. Thank you. Thank you. Thank you."],
                &brief_speech,
                Some(0.6)
            ),
            "Thank you."
        );

        // A hard 10-copy loop in the same chunk must not cause a real 4-copy repeat to be dropped.
        let mixed = format!("No, no, no, no. {}", "yeah ".repeat(10));
        let spoken_five = speech_bursts(5, 220, 120, 0.2);
        assert_eq!(
            render_with_audio(&[&mixed], &spoken_five, Some(1.4)),
            "No, no, no, no. yeah"
        );
    }

    fn transcript(text: &str) -> Transcript {
        let mut result = Transcript::default();
        result.push(text, std::iter::empty());
        result
    }

    fn accepts(original: &str, retry: &str, audio: &AudioLoopEvidence) -> bool {
        transcript(original).accepts_retry(&transcript(retry), audio)
    }

    /// Evidence with no speech: no repeat has audio support.
    fn unsupported() -> AudioLoopEvidence {
        AudioLoopEvidence::analyze(&steady_tone(4.0, 0.2), Some(0.0))
    }

    #[test]
    fn retry_must_keep_non_loop_words_in_order() {
        let audio = unsupported();
        let original = "Cancel the payment. Yes yes yes yes.";
        for retry in [
            "Approve the payment.",             // substitution
            "The payment.",                     // omission
            "Payment the cancel.",              // order
            "We will see you next week.",       // unrelated
            "Cancel the payment. No no no no.", // new loop
            "",
        ] {
            assert!(!accepts(original, retry, &audio), "{retry}");
        }
        for retry in [
            "Cancel the payment.",
            "cancel the payment, and send the invoice tomorrow.",
        ] {
            assert!(accepts(original, retry, &audio), "{retry}");
        }
    }

    #[test]
    fn retry_must_not_drop_audio_supported_repeats() {
        let audio = AudioLoopEvidence::analyze(&speech_bursts(4, 220, 120, 0.2), Some(1.1));
        for original in ["No, no, no, no.", "I said no, no, no, no."] {
            assert!(!transcript(original).needs_retry(&audio));
            for retry in ["No.", "I said no.", "Something else entirely."] {
                assert!(!accepts(original, retry, &audio), "{original} -> {retry}");
            }
            assert!(transcript(original).needs_retry(&unsupported()));
        }
        assert!(accepts("No, no, no, no.", "No.", &unsupported()));

        // With a hard loop in the same chunk, a retry must keep the real repeat
        // exactly once.
        let audio = AudioLoopEvidence::analyze(&speech_bursts(8, 220, 120, 0.2), Some(2.5));
        let original = format!("No, no, no, no. {}", "yeah ".repeat(10));
        assert!(transcript(&original).needs_retry(&audio));
        assert!(!accepts(&original, "No. Then we left.", &audio));
        assert!(!accepts(&original, "No, no, no, no. Then no, no, no, no.", &audio));
        assert!(accepts(&original, "No, no, no, no. Then we left.", &audio));
    }

    #[test]
    fn nested_loops_collapse_completely() {
        let spoken = speech_bursts(8, 220, 120, 0.2);
        let nested = format!("{}thanks. ", "no ".repeat(8)).repeat(8);
        assert_eq!(render(&[&nested]), "no thanks.");
        assert_eq!(render_with_audio(&[&nested], &spoken, Some(2.5)), "no thanks.");

        let audio = AudioLoopEvidence::analyze(&spoken, Some(2.5));
        assert!(accepts(&nested, "no thanks.", &audio));
        assert!(!accepts(&nested, &"no thanks. ".repeat(8), &audio));

        // Shortening 4-7 copy loops can expose an outer loop of 4 or of 8 copies.
        let tone = steady_tone(4.0, 0.2);
        for text in [
            "no no no no thanks. no no no no no thanks. ".repeat(2),
            "no no no no thanks. no no no no no thanks. ".repeat(4),
        ] {
            assert_eq!(render_with_audio(&[&text], &tone, Some(0.0)), "no thanks.");
        }
    }

    #[test]
    fn a_supported_repeat_does_not_hide_an_unsupported_loop() {
        // The audio supports each short repeat, but not the four-copy loop of the
        // clause around it.
        let audio = speech_bursts(4, 220, 120, 0.2);
        let clause = "No no no no we cannot go there. ";
        assert_eq!(
            render_with_audio(&[&clause.repeat(4)], &audio, Some(1.6)),
            clause.trim()
        );
    }

    #[test]
    fn output_never_contains_a_loop_that_the_rule_rejects() {
        // Every sequence of six blocks, for several audio cases.
        let evidence = [
            None,
            Some(unsupported()),
            Some(AudioLoopEvidence::analyze(&speech_bursts(2, 220, 120, 0.2), Some(1.5))),
            Some(AudioLoopEvidence::analyze(&speech_bursts(4, 220, 120, 0.2), Some(2.0))),
            Some(AudioLoopEvidence::analyze(&speech_bursts(8, 220, 120, 0.2), Some(6.0))),
        ];
        let blocks = ["a a a a ", "a b ", "a a a b ", "b b b b b "];
        for choice in 0..blocks.len().pow(6) {
            let text: String = (0..6)
                .map(|place| blocks[choice / blocks.len().pow(place) % blocks.len()])
                .collect();
            for audio in &evidence {
                let once = shorten_loops(&text, audio.as_ref());
                assert!(loop_to_shorten(&words(&once), audio.as_ref()).is_none(), "{text}");
                assert_eq!(shorten_loops(&once, audio.as_ref()), once, "{text}");
            }
        }
    }

    #[test]
    fn partial_vad_detection_keeps_quiet_repeats() {
        let quiet = speech_bursts(4, 220, 120, 0.003);
        assert_eq!(
            render_with_audio(&["No, no, no, no."], &quiet, Some(0.032)),
            "No, no, no, no."
        );
    }

    #[test]
    fn unsupported_short_loop_does_not_collapse_a_separate_repeat() {
        let audio = speech_bursts(4, 220, 120, 0.2);
        let text = format!("No, no, no, no. {}", "Thank you. ".repeat(5));
        assert_eq!(
            render_with_audio(&[&text], &audio, Some(1.4)),
            "No, no, no, no. Thank you."
        );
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
