//! Runs the shipped speech detection over a file of 16 kHz floats and prints the pieces it finds.
//! cargo run --release -- SOUND [silent]
// Copies of `frontend/src-tauri/src/audio/source_gate.rs` and `vad.rs` from the Rust app at 355c78d3,
// unchanged, so that this builds without the app.
#[path = "shipped/source_gate.rs"]
mod source_gate;
#[path = "shipped/vad.rs"]
mod vad;

pub(crate) fn ensure_onnx_runtime_available() -> anyhow::Result<()> { Ok(()) }

/// Resident memory in MB, on Linux. Other systems say 0.
fn memory_mb() -> u64 {
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else { return 0 };
    let line = status.lines().find(|l| l.starts_with("VmRSS")).unwrap();
    line.split_whitespace().nth(1).unwrap().parse::<u64>().unwrap() / 1024
}

fn main() {
    let mut args = std::env::args().skip(1);
    let bytes = std::fs::read(args.next().unwrap()).unwrap();
    let mut sound: Vec<f32> = bytes.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect();
    if args.next().is_some() { sound.fill(0.0) }
    let quiet = vec![0.0; 9600];
    // As the live pipeline sets them up, apart from the sample rate.
    let mut gate = source_gate::SourceGatedInput::new(16000, 500).unwrap();
    let mut detector = vad::ContinuousVadProcessor::new(16000, 500).unwrap();
    let before = memory_mb();
    let began = std::time::Instant::now();
    let mut pieces = Vec::new();
    let mix = |(a, b): (Vec<f32>, Vec<f32>)| a.iter().zip(&b).map(|(a, b)| a + b).collect::<Vec<f32>>();
    for window in sound.chunks(9600) {
        let mixed = mix(gate.push(window, &quiet[..window.len()]));
        pieces.extend(detector.process_audio(&mixed).unwrap());
    }
    pieces.extend(detector.process_audio(&mix(gate.finish())).unwrap());
    pieces.extend(detector.flush().unwrap());
    eprintln!("listener {} ms, {} pieces, memory grew {} MB", began.elapsed().as_millis(), pieces.len(), memory_mb() - before);
    for p in pieces { println!("piece {} {}", p.start_timestamp_ms / 1000.0, p.end_timestamp_ms / 1000.0) }
}
