//! Times the app's shipped Rust functions. `blood/core/bench/main.blood` runs the same cases on the
//! same generated input and prints the same checksums.
mod improved;
mod shipped;
mod signal;

use shipped::*;
use signal::{checksum, checksum_f32, checksum_text, Signal};
use std::hint::black_box;
use std::time::Instant;

const RATE: usize = 48_000;
const CALLBACK: usize = 480;
const WINDOW: usize = 28_800;

/// Runs `f` with fresh `setup` state each time and prints `name median_ns min_ns checksum`.
fn case<S, T>(only: &str, name: &str, runs: usize, mut setup: impl FnMut() -> S, mut f: impl FnMut(S) -> T, sum: impl Fn(&T) -> u64) {
    if !only.is_empty() && !name.starts_with(only) { return; }
    let warmup = if runs > 3 { 2 } else { 0 };
    let mut times = Vec::new();
    let mut check = 0;
    for i in 0..runs + warmup {
        let state = setup();
        let start = Instant::now();
        let out = black_box(f(black_box(state)));
        let ns = start.elapsed().as_nanos() as u64;
        if i >= warmup { times.push(ns); }
        check = sum(&out);
    }
    times.sort_unstable();
    println!("{name}\t{}\t{}\t{check:016x}", times[times.len() / 2], times[0]);
}

fn normalize_shipped(input: &[f32]) -> Vec<f32> {
    let mut n = LoudnessNormalizer::new(1, RATE as u32).unwrap();
    let mut out = Vec::with_capacity(input.len());
    for block in input.chunks(CALLBACK) { out.extend_from_slice(&n.normalize_loudness(block)); }
    out
}

fn normalize_improved(input: &[f32]) -> Vec<f32> {
    let mut n = improved::LoudnessNormalizer::new(RATE as u32);
    let mut out = Vec::with_capacity(input.len());
    for block in input.chunks(CALLBACK) { out.extend_from_slice(&n.normalize_loudness(block)); }
    out
}

/// Capture callbacks to mixed recording audio plus the two 16 kHz VAD feeds.
fn live_path(mic: &[f32], system: &[f32], mut normalize: impl FnMut(&[f32]) -> Vec<f32>) -> [Vec<f32>; 3] {
    use shipped::ring_desktop::AudioMixerRingBuffer;
    let mut hp = HighPassFilter::new(RATE as u32, 80.0);
    let mut ring = AudioMixerRingBuffer::new(RATE as u32);
    let mut mixer = ProfessionalAudioMixer::new(RATE as u32);
    let vad = ContinuousVadProcessor { sample_rate: RATE as u32 };
    let mut out = [Vec::with_capacity(mic.len()), Vec::with_capacity(mic.len() / 3), Vec::with_capacity(mic.len() / 3)];
    for (m, s) in mic.chunks(CALLBACK).zip(system.chunks(CALLBACK * 2)) {
        let filtered = hp.process(m);
        ring.add_samples(DeviceType::Microphone, normalize(&filtered));
        ring.add_samples(DeviceType::System, audio_to_mono(s, 2));
        while let Some((mw, sw)) = ring.extract_window() {
            out[0].extend_from_slice(&mixer.mix_window(&mw, &sw));
            out[1].extend_from_slice(&vad.resample_to_16k(&mw).unwrap());
            out[2].extend_from_slice(&vad.resample_to_16k(&sw).unwrap());
        }
    }
    out
}

fn main() {
    let only = std::env::args().nth(1).unwrap_or_default();
    let only = only.as_str();
    let minute = Signal::new(1).speech(60 * RATE);
    let minute2 = Signal::new(2).speech(60 * RATE);
    let stereo = Signal::new(3).speech(120 * RATE);
    let sum = |v: &Vec<f32>| checksum_f32(v);

    if only == "dump" {
        // Raw little-endian samples, for comparing the one case that isn't bit-identical.
        let bytes: Vec<u8> = normalize_shipped(&minute).iter().flat_map(|x| x.to_le_bytes()).collect();
        std::fs::write(std::env::args().nth(2).expect("dump needs a path"), bytes).unwrap();
        return;
    }

    case(only, "highpass_60s", 15, || HighPassFilter::new(RATE as u32, 80.0), |mut f| {
        let mut out = Vec::with_capacity(minute.len());
        for b in minute.chunks(CALLBACK) { out.extend_from_slice(&f.process(b)); }
        out
    }, sum);
    case(only, "mono_downmix_60s", 15, || (), |_| {
        let mut out = Vec::with_capacity(minute.len());
        for b in stereo.chunks(CALLBACK * 2) { out.extend_from_slice(&audio_to_mono(b, 2)); }
        out
    }, sum);
    case(only, "loudness_shipped_60s", 9, || (), |_| normalize_shipped(&minute), sum);
    case(only, "loudness_improved_60s", 9, || (), |_| normalize_improved(&minute), sum);
    case(only, "mix_60s", 15, || (), |_| {
        let mut m = ProfessionalAudioMixer::new(RATE as u32);
        let mut out = Vec::with_capacity(minute.len());
        for (a, b) in minute.chunks(WINDOW).zip(minute2.chunks(WINDOW)) { out.extend_from_slice(&m.mix_window(a, b)); }
        out
    }, sum);
    case(only, "resample_16k_60s", 15, || ContinuousVadProcessor { sample_rate: RATE as u32 }, |v| {
        let mut out = Vec::with_capacity(minute.len() / 3);
        for b in minute.chunks(WINDOW) { out.extend_from_slice(&v.resample_to_16k(b).unwrap()); }
        out
    }, sum);
    case(only, "ring_desktop_60s", 15, || shipped::ring_desktop::AudioMixerRingBuffer::new(RATE as u32), |mut ring| {
        let mut out = Vec::with_capacity(2 * minute.len());
        for (a, b) in minute.chunks(CALLBACK).zip(minute2.chunks(CALLBACK)) {
            ring.add_samples(DeviceType::Microphone, a.to_vec());
            ring.add_samples(DeviceType::System, b.to_vec());
            while let Some((m, s)) = ring.extract_window() { out.extend_from_slice(&m); out.extend_from_slice(&s); }
        }
        out
    }, sum);
    case(only, "ring_linux_60s", 15, || shipped::ring_linux::AudioMixerRingBuffer::new(RATE as u32), |mut ring| {
        let mut out = Vec::with_capacity(2 * minute.len());
        for (i, (a, b)) in minute.chunks(CALLBACK).zip(minute2.chunks(CALLBACK)).enumerate() {
            let at = (i * CALLBACK) as u64;
            ring.add_samples_at(DeviceType::Microphone, a.to_vec(), at);
            ring.add_samples_at(DeviceType::System, b.to_vec(), at);
            while let Some((m, s)) = ring.extract_aligned(false) { out.extend_from_slice(&m); out.extend_from_slice(&s); }
        }
        out
    }, sum);
    case(only, "live_path_shipped_60s", 9, || LoudnessNormalizer::new(1, RATE as u32).unwrap(),
        |mut n| live_path(&minute, &stereo, |b| n.normalize_loudness(b)),
        |o| checksum(o.iter().map(|v| checksum_f32(v))));
    case(only, "live_path_improved_60s", 9, || improved::LoudnessNormalizer::new(RATE as u32),
        |mut n| live_path(&minute, &stereo, |b| n.normalize_loudness(b)),
        |o| checksum(o.iter().map(|v| checksum_f32(v))));

    let transcript = Signal::new(4).transcript(1_000_000);
    let markdown = Signal::new(5).markdown(200_000);
    let texts = |v: &Vec<String>| checksum(v.iter().map(|s| checksum_text(s)));
    case(only, "token_count_1mb", 25, || (), |_| rough_token_count(&transcript), |n| *n as u64);
    case(only, "chunk_text_1mb", 15, || (), |_| chunk_text(&transcript, 3700, 100), texts);
    case(only, "chunk_improved_1mb", 15, || (), |_| improved::chunk_text(&transcript, 3700, 100), texts);
    case(only, "clean_markdown_200kb", 25, || (), |_| clean_llm_markdown_detailed(&markdown).markdown, |s| checksum_text(s));

    // Hours of audio, so only when asked for by name.
    if only.starts_with("long") {
        for minutes in [30usize, 120] {
            let audio = Signal::new(6).speech(minutes * 60 * RATE);
            case(only, &format!("long_shipped_{minutes}min"), 3, || (), |_| normalize_shipped(&audio), sum);
            case(only, &format!("long_improved_{minutes}min"), 3, || (), |_| normalize_improved(&audio), sum);
        }
    }
}
