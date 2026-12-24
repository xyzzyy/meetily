//! The Blood port also drops wasted work. These Rust versions drop the same work, so the benchmark
//! can separate the language from the algorithm. The app does not use them.
use ebur128::{EbuR128, Mode};

/// Shipped behaviour without the unused true-peak meter, and recomputing the gain only when a new
/// 100 ms loudness block exists.
pub struct LoudnessNormalizer {
    meter: EbuR128,
    gain: f32,
    pending: Vec<f32>,
    limit: f32,
    block: usize,
    frames: usize,
    blocks: usize,
}

impl LoudnessNormalizer {
    pub fn new(rate: u32) -> Self {
        Self {
            meter: EbuR128::new(1, rate, Mode::I).unwrap(),
            gain: 1.0,
            pending: Vec::with_capacity(512),
            limit: 10_f32.powf(-1.0 / 20.0),
            block: (rate as usize + 5) / 10,
            frames: 0,
            blocks: 0,
        }
    }

    pub fn normalize_loudness(&mut self, samples: &[f32]) -> Vec<f32> {
        let mut out = Vec::with_capacity(samples.len());
        let mut rest = samples;
        while !rest.is_empty() {
            let (now, later) = rest.split_at(rest.len().min(512 - self.pending.len()));
            rest = later;
            self.pending.extend_from_slice(now);
            // The sample that completes a 512-sample block already gets the new gain.
            let old = if self.pending.len() == 512 { now.len() - 1 } else { now.len() };
            apply(&now[..old], self.gain, self.limit, &mut out);
            if self.pending.len() == 512 {
                self.meter.add_frames_f32(&self.pending).unwrap();
                self.frames += 512;
                self.pending.clear();
                let blocks = self.frames / self.block;
                if blocks != self.blocks {
                    self.blocks = blocks;
                    let lufs = self.meter.loudness_global().unwrap();
                    if lufs.is_finite() && lufs < 0.0 {
                        self.gain = 10_f32.powf((-23.0 - lufs) as f32 / 20.0);
                    }
                }
                apply(&now[old..], self.gain, self.limit, &mut out);
            }
        }
        out
    }
}

fn apply(samples: &[f32], gain: f32, limit: f32, out: &mut Vec<f32>) {
    out.extend(samples.iter().map(|s| {
        let x = s * gain;
        let size = x.abs();
        if size > limit { x * (limit / size) } else { x }
    }));
}

/// Same chunks as the shipped `chunk_text`, walking the text once instead of re-measuring it from
/// the start for every chunk.
pub fn chunk_text(text: &str, chunk_tokens: usize, overlap_tokens: usize) -> Vec<String> {
    if text.is_empty() || chunk_tokens == 0 { return vec![]; }
    let per_token = 1.0 / 0.35;
    let size = (chunk_tokens as f64 * per_token).ceil() as usize;
    let overlap = (overlap_tokens as f64 * per_token).ceil() as usize;
    if text.chars().count() <= size { return vec![text.to_string()]; }
    let forward = |from: usize, n: usize| text[from..].char_indices().nth(n).map_or(text.len(), |(i, _)| from + i);
    let mut chunks = Vec::new();
    let mut start = 0;
    loop {
        let limit = forward(start, size);
        let mut end = limit;
        if limit < text.len() {
            let slice = &text[start..limit];
            let min_end = forward(start, overlap);
            let fits = |end: &usize| start + *end > min_end;
            if let Some(b) = slice.rfind(". ").map(|i| i + 2).filter(fits)
                .or_else(|| slice.rfind(' ').map(|i| i + 1).filter(fits)) { end = start + b; }
        }
        chunks.push(text[start..end].to_string());
        if end >= text.len() { break; }
        let back = if overlap == 0 { end } else { text[..end].char_indices().rev().nth(overlap - 1).map_or(0, |(i, _)| i) };
        start = back.max(forward(start, 1));
    }
    chunks
}
