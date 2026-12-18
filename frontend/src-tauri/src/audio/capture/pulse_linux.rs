// Native PipeWire/PulseAudio system-audio capture for Linux.
//
// Bypasses cpal's ALSA-only host entirely by talking to the PulseAudio client
// protocol directly (which PipeWire also implements via pipewire-pulse). This
// avoids the need to hand-register monitor sources as named ALSA pseudo-devices
// in ~/.asoundrc: sink descriptions and monitor sources come straight from the
// server's real metadata.
//
// Device enumeration (list_sinks, list_sources, default_source_name)
// is delegated to `pulse_enumerator.rs`, which keeps a single persistent
// libpulse connection on a dedicated thread instead of opening and destroying
// two fresh connections every 2 seconds for the whole meeting. See TECH-02
// for the rationale.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{anyhow, Result};
use libpulse_binding::sample::{Format, Spec};
use libpulse_binding::{context::{Context, FlagSet as ContextFlags, State as ContextState},
    mainloop::standard::{Mainloop, IterateResult}, stream::{Stream, FlagSet, State, PeekResult}};
use std::time::{Duration, Instant};
use log::{debug, warn};

use super::pulse_enumerator;

/// A PulseAudio sink, with the metadata needed to offer it as a "System Audio"
/// capture device: a real display description and its monitor source name.
#[derive(Debug, Clone)]
pub struct PulseSink {
    /// Exact PulseAudio sink name: the identity of the "System Audio" device.
    pub name: String,
    pub description: String,
    pub monitor_source_name: String,
}

/// A PulseAudio input source (microphone, line-in, …), excluding sink monitors.
#[derive(Debug, Clone)]
pub struct PulseSource {
    /// Human-readable description straight from the server — this is the exact
    /// string KDE's own audio settings show (e.g. "Ryzen HD Audio Controller
    /// Headset Mono Microphone").
    pub description: String,
    /// Real PulseAudio source name, e.g.
    /// "alsa_input.pci-0000_c1_00.6.HiFi__Headset__source".
    pub source_name: String,
}

/// Fixed capture format requested from the server. PulseAudio/PipeWire
/// transparently resamples and remixes the monitor source to this spec
/// server-side, so the rest of the pipeline (which expects 48kHz) never needs
/// to know the sink's native sample rate or channel count.
const CAPTURE_SAMPLE_RATE: u32 = 48000;

/// List all sinks (playback outputs) with their monitor source name, for use as
/// "System Audio" capture devices. Descriptions come straight from the server
/// and are refreshed on every call: a persistent connection does not cache
/// server state, it only avoids the repeated connect/handshake/disconnect churn
/// (see TECH-02).
pub fn list_sinks() -> Result<Vec<PulseSink>> {
    debug!("pulse_linux::list_sinks: requesting");
    let result = pulse_enumerator::list_sinks();
    if let Ok(ref sinks) = result {
        debug!("pulse_linux::list_sinks: got {} sink(s)", sinks.len());
    }
    result
}

/// The sink the server currently routes playback to (`default_sink_name`), or
/// `None` if the server reports no default or the sink has no monitor source.
pub fn default_sink() -> Result<Option<PulseSink>> {
    let Some(default_name) = pulse_enumerator::default_sink_name()? else {
        return Ok(None);
    };
    let sink = list_sinks()?.into_iter().find(|s| s.name == default_name);
    if sink.is_none() {
        warn!(
            "pulse_linux::default_sink: default sink '{}' not found in sink list",
            default_name
        );
    }
    Ok(sink)
}

/// Resolve a sink by its exact PulseAudio name. A missing sink is an error:
/// there is deliberately no fallback to another endpoint.
pub fn find_sink_by_name(name: &str) -> Result<PulseSink> {
    pick_sink(list_sinks()?, name)
}

fn pick_sink(sinks: Vec<PulseSink>, name: &str) -> Result<PulseSink> {
    sinks
        .into_iter()
        .find(|sink| sink.name == name)
        .ok_or_else(|| not_found_error(name))
}

fn not_found_error(name: &str) -> anyhow::Error {
    anyhow!("Audio device '{}' not found; select an available device", name)
}

/// List all real input sources (sink monitors excluded — those are offered as
/// "System Audio" devices via `list_sinks`).
pub fn list_sources() -> Result<Vec<PulseSource>> {
    debug!("pulse_linux::list_sources: requesting");
    let result = pulse_enumerator::list_sources();
    if let Ok(ref sources) = result {
        debug!("pulse_linux::list_sources: got {} source(s)", sources.len());
    }
    result
}

/// Resolve a source by its exact PulseAudio name. A missing source is an
/// error: there is deliberately no fallback to another endpoint.
pub fn find_source_by_name(name: &str) -> Result<PulseSource> {
    pick_source(list_sources()?, name)
}

fn pick_source(sources: Vec<PulseSource>, name: &str) -> Result<PulseSource> {
    sources
        .into_iter()
        .find(|source| source.source_name == name)
        .ok_or_else(|| not_found_error(name))
}

/// Exact name of the server's default input source, if any.
pub fn default_source_name() -> Result<Option<String>> {
    pulse_enumerator::default_source_name()
}

/// Exact name of the server's default sink, if any.
pub fn default_sink_name() -> Result<Option<String>> {
    pulse_enumerator::default_sink_name()
}

/// Capture configuration is Send; all libpulse objects are created and destroyed
/// on the capture worker because the standard mainloop is not Send.
pub struct PulseCapture {
    source: String,
    should_stop: Arc<AtomicBool>,
    should_finish: Arc<AtomicBool>,
    channels: u16,
}

pub const SERVER_UNAVAILABLE: &str = "Audio capture is unavailable. Ensure PulseAudio or PipeWire’s PulseAudio compatibility service is running.";

impl PulseCapture {
    pub fn new_system(source: &str) -> Result<Self> { Self::new(source, 2) }
    pub fn new_microphone(source: &str) -> Result<Self> { Self::new(source, 1) }
    fn new(source: &str, channels: u16) -> Result<Self> {
        Ok(Self { source: source.into(), channels, should_stop: Arc::new(AtomicBool::new(false)), should_finish: Arc::new(AtomicBool::new(false)) })
    }
    pub fn sample_rate(&self) -> u32 { CAPTURE_SAMPLE_RATE }
    pub fn channels(&self) -> u16 { self.channels }
    pub fn stop_handle(&self) -> Arc<AtomicBool> { self.should_stop.clone() }

    pub fn finish_handle(&self) -> Arc<AtomicBool> { self.should_finish.clone() }

    pub fn run(&self, on_samples: impl FnMut(&[f32])) -> Result<()> {
        self.run_ready(on_samples, || {})
    }

    pub fn run_ready(&self, mut on_samples: impl FnMut(&[f32]), ready: impl FnOnce()) -> Result<()> {
        self.run_timed_ready(|samples, _| on_samples(samples), ready)
    }

    pub(crate) fn run_timed_ready(&self, mut on_samples: impl FnMut(&[f32], u64), ready: impl FnOnce()) -> Result<()> {
        if self.should_stop.load(Ordering::Acquire) { return Ok(()); }
        // Declaration order ensures stream/context are dropped before mainloop.
        let mut mainloop = Mainloop::new().ok_or_else(|| anyhow!("Cannot create audio mainloop"))?;
        let mut context = Context::new(&mainloop, "Meetily").ok_or_else(|| anyhow!("Cannot create audio context"))?;
        context.connect(None, ContextFlags::NOAUTOSPAWN, None)
            .map_err(|e| anyhow!("{} ({})", SERVER_UNAVAILABLE, e))?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while context.get_state() != ContextState::Ready {
            if self.should_stop.load(Ordering::Acquire) { return Ok(()); }
            if matches!(context.get_state(), ContextState::Failed | ContextState::Terminated) || Instant::now() >= deadline {
                return Err(anyhow!(SERVER_UNAVAILABLE));
            }
            pump(&mut mainloop)?;
        }
        let spec = Spec { format: Format::FLOAT32NE, channels: self.channels as u8, rate: CAPTURE_SAMPLE_RATE };
        let mut stream = Stream::new(&mut context, "Capture", &spec, None)
            .ok_or_else(|| anyhow!("Cannot create audio stream"))?;
        let attributes = libpulse_binding::def::BufferAttr {
            maxlength: u32::MAX, tlength: u32::MAX, prebuf: u32::MAX, minreq: u32::MAX,
            fragsize: CAPTURE_SAMPLE_RATE / 50 * self.channels as u32 * 4,
        };
        stream.connect_record(Some(&self.source), Some(&attributes), FlagSet::DONT_MOVE)
            .map_err(|e| anyhow!("Cannot open audio device: {}", e))?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while stream.get_state() != State::Ready {
            if self.should_stop.load(Ordering::Acquire) { return Ok(()); }
            if matches!(stream.get_state(), State::Failed | State::Terminated) || Instant::now() >= deadline {
                return Err(anyhow!("Audio device did not become ready"));
            }
            pump(&mut mainloop)?;
        }
        if let Some(attributes) = stream.get_buffer_attr() {
            debug!("Linux capture negotiated fragment: {} bytes", attributes.fragsize);
        }
        ready();
        let frame_bytes = u64::from(self.channels) * 4;
        let mut consumed_bytes = 0u64;
        let mut finish_deadline = None;
        let timing_done = std::rc::Rc::new(std::cell::Cell::new(None));
        let mut timing_operation = None;
        let mut cutoff = None;
        let mut samples = Vec::new();
        while !self.should_stop.load(Ordering::Acquire) {
            pump(&mut mainloop)?;
            if self.should_stop.load(Ordering::Acquire) { break; }
            if context.get_state() != ContextState::Ready { return Err(anyhow!(SERVER_UNAVAILABLE)); }
            if stream.get_state() != State::Ready { return Err(anyhow!("Audio capture stopped unexpectedly")); }
            loop {
                if self.should_stop.load(Ordering::Acquire) { break; }
                if self.should_finish.load(Ordering::Acquire) {
                    if finish_deadline.is_none() {
                        finish_deadline = Some(Instant::now() + Duration::from_millis(250));
                        let done = timing_done.clone();
                        timing_operation = Some(stream.update_timing_info(Some(Box::new(move |success| done.set(Some(success))))));
                    }
                    if cutoff.is_none() {
                        match timing_done.get() {
                            Some(true) => {
                                let timing = stream.get_timing_info().ok_or_else(|| anyhow!("Capture closeout has no timing information"))?;
                                cutoff = Some(validate_cutoff(timing.write_index, timing.write_index_corrupt != 0, consumed_bytes, frame_bytes)?);
                            }
                            Some(false) => return Err(anyhow!("Could not obtain capture closeout timing")),
                            None => {}
                        }
                    }
                    if cutoff == Some(consumed_bytes) { break; }
                    if Instant::now() >= finish_deadline.unwrap() {
                        return Err(anyhow!("Timed out preserving queued audio during capture closeout"));
                    }
                    // Leave arrivals in libpulse's queue until the server cutoff is known.
                    if cutoff.is_none() { break; }
                }
                samples.clear();
                let bytes = match stream.peek().map_err(|e| anyhow!("Cannot read audio: {}", e))? {
                    PeekResult::Empty => break,
                    PeekResult::Hole(bytes) => {
                        let accepted = closeout_bytes(bytes, consumed_bytes, cutoff);
                        samples.resize(accepted / 4, 0.0);
                        bytes
                    }
                    PeekResult::Data(bytes) => {
                        let accepted = closeout_bytes(bytes.len(), consumed_bytes, cutoff);
                        samples.extend(bytes[..accepted].chunks_exact(4)
                            .map(|b| f32::from_ne_bytes([b[0], b[1], b[2], b[3]])));
                        bytes.len()
                    }
                };
                let first_frame = consumed_bytes / frame_bytes;
                consumed_bytes += closeout_bytes(bytes, consumed_bytes, cutoff) as u64;
                stream.discard().map_err(|e| anyhow!("Cannot release audio buffer: {}", e))?;
                if !self.should_stop.load(Ordering::Acquire) { on_samples(&samples, first_frame); }
            }
            if cutoff == Some(consumed_bytes) { break; }
        }
        drop(timing_operation);

        let _ = stream.disconnect();
        context.disconnect();
        Ok(())
    }
}

fn validate_cutoff(write_index: i64, corrupt: bool, consumed: u64, frame_bytes: u64) -> Result<u64> {
    if corrupt || write_index < 0 || write_index as u64 % frame_bytes != 0 || (write_index as u64) < consumed {
        return Err(anyhow!("Capture closeout received an invalid sample cutoff"));
    }
    Ok(write_index as u64)
}

fn closeout_bytes(available: usize, consumed: u64, cutoff: Option<u64>) -> usize {
    cutoff.map_or(available, |end| end.saturating_sub(consumed).min(available as u64) as usize)
}

fn pump(mainloop: &mut Mainloop) -> Result<()> {
    // Drain pending events without starving sample delivery and stop checks.
    for _ in 0..32 {
        match mainloop.iterate(false) {
            IterateResult::Success(0) => {
                std::thread::sleep(Duration::from_millis(10));
                return Ok(());
            }
            IterateResult::Success(_) => {}
            IterateResult::Err(_) | IterateResult::Quit(_) => {
                return Err(anyhow!("Audio server mainloop stopped"));
            }
        }
    }
    Ok(())
}
