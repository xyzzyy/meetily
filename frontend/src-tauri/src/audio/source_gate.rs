//! Keep each capture source in the live transcription input only while that
//! source has its own speech.
//!
//! Live transcription detects speech on the microphone + system mix. A headset
//! microphone can carry steady background noise near speech level for minutes
//! while the user is muted in the meeting app. In the mix, that noise hid the
//! other speakers from the speech detector: on one recorded meeting it kept 67%
//! of remote speech, and as little as 28% in some minutes. The same detector run
//! on the system source alone kept 94-97% of remote speech in all eight
//! recordings checked.
//!
//! Each source therefore gets its own detector. A source's audio enters the
//! transcription mix only inside that source's speech, including the detector's
//! padding. When both sources have speech (double talk, quick replies, a
//! microphone that hears the speakers), both stay in the mix, as before. The
//! saved recording and diarization stems are not gated.

use super::vad::{ContinuousVadProcessor, SpeechSegment};
use anyhow::Result;
use log::warn;
use std::collections::VecDeque;

/// How long the transcription input waits for each source's speech decision.
/// The live detector confirms speech once 250 ms of it have passed and starts
/// the segment 300 ms before the first speech frame, so a segment start is known
/// about 600 ms after its first sample. The extra 100 ms covers the detector's
/// 30 ms frame buffering.
pub(crate) const SOURCE_GATE_DELAY_MS: u32 = 700;

/// Speech intervals of one source, in samples at the pipeline rate.
struct SourceGate {
    detector: ContinuousVadProcessor,
    sample_rate: u32,
    /// Ended speech, in time order.
    spans: VecDeque<(usize, usize)>,
    /// Start of speech that has not ended yet.
    open_since: Option<usize>,
    /// After a detector error the source stays in the mix, as without gating.
    failed: bool,
    name: &'static str,
}

impl SourceGate {
    fn new(sample_rate: u32, redemption_ms: u32, name: &'static str) -> Result<Self> {
        Ok(Self {
            detector: ContinuousVadProcessor::new(sample_rate, redemption_ms)?,
            sample_rate,
            spans: VecDeque::new(),
            open_since: None,
            failed: false,
            name,
        })
    }

    fn samples_at(&self, ms: f64) -> usize {
        (ms * self.sample_rate as f64 / 1000.0).round().max(0.0) as usize
    }

    fn observe(&mut self, result: Result<Vec<SpeechSegment>>) {
        match result {
            Ok(segments) => {
                for segment in segments {
                    let span = (
                        self.samples_at(segment.start_timestamp_ms),
                        self.samples_at(segment.end_timestamp_ms),
                    );
                    self.spans.push_back(span);
                }
                self.open_since = self
                    .detector
                    .open_speech_start_ms()
                    .map(|ms| self.samples_at(ms));
            }
            Err(error) => {
                warn!(
                    "{} speech detection failed; keeping this source in the transcription mix: {error}",
                    self.name
                );
                self.failed = true;
            }
        }
    }

    fn push(&mut self, samples: &[f32]) {
        if !self.failed {
            let result = self.detector.process_audio(samples);
            self.observe(result);
        }
    }

    fn finish(&mut self) {
        if !self.failed {
            let result = self.detector.flush();
            self.observe(result);
        }
    }

    /// Whether the sample at `index` is inside this source's speech. Indexes
    /// must not decrease between calls.
    fn contains(&mut self, index: usize) -> bool {
        if self.failed {
            return true;
        }
        while self.spans.front().is_some_and(|&(_, end)| end <= index) {
            self.spans.pop_front();
        }
        self.spans
            .front()
            .is_some_and(|&(start, end)| start <= index && index < end)
            || self.open_since.is_some_and(|start| start <= index)
    }
}

/// Delays both sources until each one's speech decision is known, then
/// silences each source outside its own speech.
pub(crate) struct SourceGatedInput {
    microphone: SourceGate,
    system: SourceGate,
    pending_microphone: VecDeque<f32>,
    pending_system: VecDeque<f32>,
    received: usize,
    released: usize,
    delay: usize,
    finished: bool,
}

impl SourceGatedInput {
    pub(crate) fn new(sample_rate: u32, redemption_ms: u32) -> Result<Self> {
        Ok(Self {
            microphone: SourceGate::new(sample_rate, redemption_ms, "Microphone")?,
            system: SourceGate::new(sample_rate, redemption_ms, "System audio")?,
            pending_microphone: VecDeque::new(),
            pending_system: VecDeque::new(),
            received: 0,
            released: 0,
            delay: (sample_rate as u64 * SOURCE_GATE_DELAY_MS as u64 / 1000) as usize,
            finished: false,
        })
    }

    /// Add one aligned mixer window. Returns the gated microphone and system
    /// samples whose speech decision is now known, starting where the previous
    /// call stopped. Sample positions match the input timeline.
    pub(crate) fn push(&mut self, microphone: &[f32], system: &[f32]) -> (Vec<f32>, Vec<f32>) {
        if self.finished {
            return (Vec::new(), Vec::new());
        }
        let length = microphone.len().max(system.len());
        let padded = |samples: &[f32]| {
            let mut samples = samples.to_vec();
            samples.resize(length, 0.0);
            samples
        };
        let (microphone, system) = (padded(microphone), padded(system));
        self.microphone.push(&microphone);
        self.system.push(&system);
        self.pending_microphone.extend(microphone);
        self.pending_system.extend(system);
        self.received += length;
        self.release(self.received.saturating_sub(self.delay))
    }

    /// End both detectors and return every remaining sample. Later calls
    /// return nothing.
    pub(crate) fn finish(&mut self) -> (Vec<f32>, Vec<f32>) {
        if self.finished {
            return (Vec::new(), Vec::new());
        }
        self.finished = true;
        self.microphone.finish();
        self.system.finish();
        self.release(self.received)
    }

    fn release(&mut self, until: usize) -> (Vec<f32>, Vec<f32>) {
        let count = until.saturating_sub(self.released);
        let mut microphone = Vec::with_capacity(count);
        let mut system = Vec::with_capacity(count);
        for index in self.released..until {
            let mic = self.pending_microphone.pop_front().unwrap_or(0.0);
            let sys = self.pending_system.pop_front().unwrap_or(0.0);
            microphone.push(if self.microphone.contains(index) {
                mic
            } else {
                0.0
            });
            system.push(if self.system.contains(index) {
                sys
            } else {
                0.0
            });
        }
        self.released = until.max(self.released);
        (microphone, system)
    }
}
