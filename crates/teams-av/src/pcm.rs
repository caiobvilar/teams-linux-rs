//! Bounded PCM I/O for application-owned devices. WebRTC decodes each remote
//! stream and its native mixer combines the 10 ms frames for one speaker clock.
use crate::{
    error::{Error, Result},
    rtc::{
        audio_frame::AudioFrame,
        audio_source::native::NativeAudioSource,
        audio_stream::native::NativeAudioStream,
        audio_track::RtcAudioTrack,
        native::{
            apm::AudioProcessingModule,
            audio_mixer::{AudioMixer, AudioMixerSource},
        },
    },
};
use futures_util::{FutureExt, StreamExt};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc as std_mpsc,
    },
    time::Duration,
};
use tokio::{
    sync::{Notify, mpsc},
    task::JoinHandle,
    time::{MissedTickBehavior, interval},
};

const PLAYBACK_RATE: u32 = 48_000;
const PLAYBACK_SAMPLES: usize = 480;
// 160 ms jitter cushion per remote track so scheduling bursts never drop speech.
const MAX_QUEUED_FRAMES: usize = 16;
const MAX_TRACKS: usize = 16;
// Approximate acoustic round-trip pipeline latency (~60 ms playback + 20 ms capture).
// WebRTC AEC3 refines this delay estimate adaptively once frames flow.
const ESTIMATED_AUDIO_DELAY_MS: i32 = 80;
type Frames = Arc<Mutex<VecDeque<Vec<i16>>>>;

struct GateState {
    enabled: bool,
    revision: u64,
}

/// The UI can cut the native track synchronously; stale queued microphone
/// frames are discarded before a new unmute revision is accepted.
#[derive(Clone)]
pub struct MicrophoneGate {
    track: RtcAudioTrack,
    source: NativeAudioSource,
    state: Arc<Mutex<GateState>>,
}
impl MicrophoneGate {
    pub(crate) fn new(track: RtcAudioTrack, source: NativeAudioSource) -> Self {
        track.set_enabled(false);
        Self {
            track,
            source,
            state: Arc::new(Mutex::new(GateState {
                enabled: false,
                revision: 0,
            })),
        }
    }
    pub fn set_enabled(&self, enabled: bool) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let Some(revision) = state.revision.checked_add(1) else {
            state.enabled = false;
            self.track.set_enabled(false);
            self.source.clear_buffer();
            return false;
        };
        state.revision = revision;
        if !enabled {
            self.track.set_enabled(false);
        }
        self.source.clear_buffer();
        if enabled {
            self.track.set_enabled(true);
        }
        let applied = self.track.enabled() == enabled;
        state.enabled = enabled && applied;
        applied
    }
    pub fn enabled(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .enabled
    }
    fn revision(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .revision
    }
    fn send(&self, samples: Vec<i16>, revision: u64) -> Result<()> {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if !state.enabled || state.revision != revision {
            return Ok(());
        }
        let sample_rate = self.source.sample_rate();
        let frame = AudioFrame {
            samples_per_channel: samples.len() as u32,
            data: samples.into(),
            sample_rate,
            num_channels: 1,
        };
        // The source is configured for direct 10 ms frames, which complete
        // synchronously. Never wait on a future while holding the mute lock.
        match self.source.capture_frame(&frame).now_or_never() {
            Some(Ok(())) => Ok(()),
            _ => Err(Error::Engine),
        }
    }
}

struct MixerInput {
    id: i32,
    frames: Frames,
}
impl AudioMixerSource for MixerInput {
    fn ssrc(&self) -> i32 {
        self.id
    }
    fn preferred_sample_rate(&self) -> u32 {
        PLAYBACK_RATE
    }
    fn get_audio_frame_with_info(&self, sample_rate: u32) -> Option<AudioFrame<'_>> {
        if sample_rate != PLAYBACK_RATE {
            return None;
        }
        let samples = self
            .frames
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .pop_front()?;
        if samples.len() != PLAYBACK_SAMPLES {
            return None;
        }
        Some(AudioFrame {
            data: samples.into(),
            sample_rate,
            num_channels: 1,
            samples_per_channel: PLAYBACK_SAMPLES as u32,
        })
    }
}
enum MixerCommand {
    Add(MixerInput),
    Remove(i32),
}

fn frames_pending(sources: &[(i32, Frames)]) -> bool {
    sources.iter().any(|(_, frames)| {
        !frames
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_empty()
    })
}

#[derive(Debug)]
enum SpeakerQueue {
    Queued,
    Retry(Vec<i16>),
    Closed,
}

fn queue_speaker(speaker: &std_mpsc::SyncSender<Vec<i16>>, frame: Vec<i16>) -> SpeakerQueue {
    match speaker.try_send(frame) {
        Ok(()) => SpeakerQueue::Queued,
        Err(std_mpsc::TrySendError::Full(frame)) => SpeakerQueue::Retry(frame),
        Err(std_mpsc::TrySendError::Disconnected(_)) => SpeakerQueue::Closed,
    }
}

pub struct PcmBridge {
    commands: mpsc::UnboundedSender<MixerCommand>,
    frame_ready: Arc<Notify>,
    capture_stop: Arc<AtomicBool>,
    capture: Option<std::thread::JoinHandle<()>>,
    mixer: JoinHandle<()>,
    readers: Vec<JoinHandle<()>>,
    next_id: i32,
    failed: Arc<AtomicBool>,
    volume: Arc<AtomicU8>,
    microphone_level: Arc<AtomicU8>,
}

// Map post-APM RMS from -55 dBFS to 0 dBFS onto a 0..=100 meter.
fn pcm_level(samples: &[i16]) -> u8 {
    if samples.is_empty() {
        return 0;
    }
    let energy = samples
        .iter()
        .map(|&sample| f64::from(sample).powi(2))
        .sum::<f64>()
        / samples.len() as f64;
    if energy == 0.0 {
        return 0;
    }
    let dbfs = 20.0 * (energy.sqrt() / 32768.0).log10();
    (((dbfs + 55.0) / 55.0).clamp(0.0, 1.0) * 100.0).round() as u8
}

impl PcmBridge {
    /// Channels are supplied by the app; this never opens physical devices.
    pub fn start(
        gate: MicrophoneGate,
        microphone: std_mpsc::Receiver<Vec<i16>>,
        speaker: std_mpsc::SyncSender<Vec<i16>>,
    ) -> Self {
        let failed = Arc::new(AtomicBool::new(false));
        let volume = Arc::new(AtomicU8::new(100));
        let microphone_level = Arc::new(AtomicU8::new(0));
        let frame_ready = Arc::new(Notify::new());
        let capture_stop = Arc::new(AtomicBool::new(false));
        // Full WebRTC APM (AEC3 + AGC2 + high-pass filter + noise suppression)
        // shared between far-end playback (reverse stream) and near-end capture.
        let apm = Arc::new(Mutex::new(AudioProcessingModule::new(
            true, true, true, true,
        )));
        let capture_failed = failed.clone();
        let capture_apm = apm.clone();
        let capture_level = microphone_level.clone();
        let capture_stop_flag = capture_stop.clone();
        // Run capture on a dedicated hardware-clocked OS thread driven directly by
        // incoming PCM frames (no second monotonic interval clock to drift against
        // ALSA/PipeWire or chop 20 ms chunks at a fixed queue ceiling).
        let capture_body = move || {
            let mut revision = gate.revision();
            let sample_rate = gate.source.sample_rate();
            let ten_ms = sample_rate as usize / 100;
            let mut level_frames = 0u8;
            // Discard stale frames buffered during the pre-connect handshake so
            // capture starts at minimum latency instead of riding a full queue.
            while microphone.try_recv().is_ok() {}
            while !capture_stop_flag.load(Ordering::Acquire) {
                let current = gate.revision();
                if revision != current {
                    revision = current;
                    capture_level.store(0, Ordering::Relaxed);
                    while microphone.try_recv().is_ok() {}
                }
                let samples = match microphone.recv_timeout(Duration::from_millis(25)) {
                    Ok(samples) => samples,
                    Err(std_mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(std_mpsc::RecvTimeoutError::Disconnected) => {
                        capture_failed.store(true, Ordering::Release);
                        break;
                    }
                };
                let current = gate.revision();
                if revision != current {
                    revision = current;
                    capture_level.store(0, Ordering::Relaxed);
                    while microphone.try_recv().is_ok() {}
                    continue;
                }
                if samples.len() != ten_ms && samples.len() != ten_ms * 2 {
                    capture_failed.store(true, Ordering::Release);
                    break;
                }
                for chunk in samples.chunks_exact(ten_ms) {
                    let mut frame = chunk.to_vec();
                    {
                        let mut guard = capture_apm
                            .lock()
                            .unwrap_or_else(|error| error.into_inner());
                        let _ = guard.set_stream_delay_ms(ESTIMATED_AUDIO_DELAY_MS);
                        let _ = guard.process_stream(&mut frame, sample_rate as i32, 1);
                    }
                    level_frames = level_frames.wrapping_add(1);
                    if level_frames % 2 == 0 {
                        let level = if gate.enabled() {
                            pcm_level(&frame)
                        } else {
                            0
                        };
                        let previous = capture_level.load(Ordering::Relaxed);
                        capture_level.store(
                            level.max(previous.saturating_sub(12)),
                            Ordering::Relaxed,
                        );
                    }
                    if gate.send(frame, revision).is_err() {
                        capture_failed.store(true, Ordering::Release);
                        break;
                    }
                }
                if capture_failed.load(Ordering::Acquire) {
                    break;
                }
            }
            capture_level.store(0, Ordering::Relaxed);
        };
        let capture = std::thread::Builder::new()
            .name("teams-webrtc-cap".into())
            .spawn(capture_body)
            .ok();
        if capture.is_none() {
            failed.store(true, Ordering::Release);
        }
        let (commands, mut receive) = mpsc::unbounded_channel();
        let mixer_failed = failed.clone();
        let speaker_volume = volume.clone();
        let mixer_ready = frame_ready.clone();
        let mixer_apm = apm;
        let mixer = tokio::spawn(async move {
            let mut mixer = AudioMixer::new();
            let mut sources: Vec<(i32, Frames)> = Vec::new();
            let mut active = 0usize;
            let mut output = Vec::with_capacity(PLAYBACK_SAMPLES * 2);
            let mut held: Option<Vec<i16>> = None;
            let mut idle_tick = interval(Duration::from_millis(10));
            idle_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                // Drain queued mixer control commands without blocking playback.
                while let Ok(command) = receive.try_recv() {
                    match command {
                        MixerCommand::Add(input) => {
                            if active == 0 {
                                output.clear();
                            }
                            sources.push((input.id, input.frames.clone()));
                            mixer.add_source(input);
                            active += 1;
                        }
                        MixerCommand::Remove(id) => {
                            sources.retain(|(source_id, _)| *source_id != id);
                            mixer.remove_source(id);
                            active = active.saturating_sub(1);
                        }
                    }
                }
                if held.is_none() && active > 0 && frames_pending(&sources) {
                    let samples = mixer.mix(1);
                    if samples.len() != PLAYBACK_SAMPLES {
                        mixer_failed.store(true, Ordering::Release);
                        break;
                    }
                    let gain = i32::from(speaker_volume.load(Ordering::Acquire).min(100));
                    let scaled: Vec<i16> = samples
                        .iter()
                        .map(|sample| ((i32::from(*sample) * gain) / 100) as i16)
                        .collect();
                    {
                        let mut reverse = scaled.clone();
                        let mut guard = mixer_apm
                            .lock()
                            .unwrap_or_else(|error| error.into_inner());
                        let _ = guard.process_reverse_stream(
                            &mut reverse,
                            PLAYBACK_RATE as i32,
                            1,
                        );
                    }
                    output.extend_from_slice(&scaled);
                    if output.len() == PLAYBACK_SAMPLES * 2 {
                        let frame = std::mem::replace(
                            &mut output,
                            Vec::with_capacity(PLAYBACK_SAMPLES * 2),
                        );
                        match queue_speaker(&speaker, frame) {
                            SpeakerQueue::Queued => {}
                            SpeakerQueue::Retry(frame) => held = Some(frame),
                            SpeakerQueue::Closed => {
                                mixer_failed.store(true, Ordering::Release);
                                break;
                            }
                        }
                    }
                    continue;
                }
                tokio::select! {
                    biased;
                    Some(command) = receive.recv() => match command {
                        MixerCommand::Add(input) => {
                            if active == 0 { output.clear(); }
                            sources.push((input.id, input.frames.clone()));
                            mixer.add_source(input);
                            active += 1;
                        }
                        MixerCommand::Remove(id) => {
                            sources.retain(|(source_id, _)| *source_id != id);
                            mixer.remove_source(id);
                            active = active.saturating_sub(1);
                        }
                    },
                    _ = tokio::time::sleep(Duration::from_millis(2)), if held.is_some() => {
                        let frame = held.take().expect("held frame");
                        match queue_speaker(&speaker, frame) {
                            SpeakerQueue::Queued => {}
                            SpeakerQueue::Retry(frame) => held = Some(frame),
                            SpeakerQueue::Closed => {
                                mixer_failed.store(true, Ordering::Release);
                                break;
                            }
                        }
                    },
                    _ = mixer_ready.notified(), if held.is_none() && active > 0 => {},
                    _ = idle_tick.tick(), if held.is_none() && active == 0 => {
                        let mut silence = vec![0i16; PLAYBACK_SAMPLES];
                        {
                            let mut guard = mixer_apm
                                .lock()
                                .unwrap_or_else(|error| error.into_inner());
                            let _ = guard.process_reverse_stream(
                                &mut silence,
                                PLAYBACK_RATE as i32,
                                1,
                            );
                        }
                        output.extend_from_slice(&silence);
                        if output.len() == PLAYBACK_SAMPLES * 2 {
                            let frame = std::mem::replace(&mut output, Vec::with_capacity(PLAYBACK_SAMPLES * 2));
                            match queue_speaker(&speaker, frame) {
                                SpeakerQueue::Queued => {}
                                SpeakerQueue::Retry(frame) => held = Some(frame),
                                SpeakerQueue::Closed => {
                                    mixer_failed.store(true, Ordering::Release);
                                    break;
                                }
                            }
                        }
                    },
                }
            }
        });
        Self {
            commands,
            frame_ready,
            capture_stop,
            capture,
            mixer,
            readers: Vec::new(),
            next_id: 0,
            failed,
            volume,
            microphone_level,
        }
    }

    pub fn microphone_level_handle(&self) -> Arc<AtomicU8> {
        self.microphone_level.clone()
    }

    pub fn add_remote_track(&mut self, track: RtcAudioTrack) -> Result<()> {
        self.readers.retain(|reader| !reader.is_finished());
        if self.readers.len() >= MAX_TRACKS {
            return Err(Error::Engine);
        }
        self.next_id = self.next_id.checked_add(1).ok_or(Error::Engine)?;
        let id = self.next_id;
        let frames: Frames = Arc::new(Mutex::new(VecDeque::new()));
        self.commands
            .send(MixerCommand::Add(MixerInput {
                id,
                frames: frames.clone(),
            }))
            .map_err(|_| Error::Engine)?;
        let commands = self.commands.clone();
        let ready = self.frame_ready.clone();
        self.readers.push(tokio::spawn(async move {
            let mut stream = NativeAudioStream::new(track, PLAYBACK_RATE as i32, 1);
            while let Some(frame) = stream.next().await {
                if frame.data.len() != PLAYBACK_SAMPLES {
                    continue;
                }
                {
                    let mut queue = frames.lock().unwrap_or_else(|error| error.into_inner());
                    if queue.len() == MAX_QUEUED_FRAMES {
                        queue.pop_front();
                    }
                    queue.push_back(frame.data.into_owned());
                }
                ready.notify_one();
            }
            let _ = commands.send(MixerCommand::Remove(id));
        }));
        Ok(())
    }

    pub fn set_volume(&self, percent: u8) {
        self.volume.store(percent.min(100), Ordering::Release);
    }
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }
    pub async fn stop(mut self) {
        self.abort();
        if let Some(capture) = self.capture.take() {
            let _ = tokio::task::spawn_blocking(move || {
                let _ = capture.join();
            })
            .await;
        }
        let _ = (&mut self.mixer).await;
        for reader in &mut self.readers {
            let _ = reader.await;
        }
    }
    fn abort(&self) {
        self.capture_stop.store(true, Ordering::Release);
        self.mixer.abort();
        for reader in &self.readers {
            reader.abort();
        }
    }
}
impl Drop for PcmBridge {
    fn drop(&mut self) {
        self.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_mixer_combines_remote_frames_and_removes_a_source() {
        let one: Frames = Arc::new(Mutex::new(VecDeque::new()));
        let two: Frames = Arc::new(Mutex::new(VecDeque::new()));
        let mut mixer = AudioMixer::new();
        mixer.add_source(MixerInput {
            id: 1,
            frames: one.clone(),
        });
        mixer.add_source(MixerInput {
            id: 2,
            frames: two.clone(),
        });
        for _ in 0..4 {
            one.lock().unwrap().push_back(vec![1_000; PLAYBACK_SAMPLES]);
            two.lock().unwrap().push_back(vec![2_000; PLAYBACK_SAMPLES]);
        }
        let both = mixer
            .mix(1)
            .iter()
            .map(|sample| i64::from(sample.abs()))
            .sum::<i64>();
        assert_eq!(mixer.mix(1).len(), PLAYBACK_SAMPLES);
        mixer.remove_source(2);
        let single = mixer
            .mix(1)
            .iter()
            .map(|sample| i64::from(sample.abs()))
            .sum::<i64>();
        assert!(both > single, "both {both}, single {single}");
    }
    #[test]
    fn native_mixer_keeps_the_playback_clock_when_a_track_has_no_frame() {
        let frames: Frames = Arc::new(Mutex::new(VecDeque::new()));
        let mut mixer = AudioMixer::new();
        mixer.add_source(MixerInput { id: 1, frames });
        assert_eq!(mixer.mix(1).len(), PLAYBACK_SAMPLES);
    }

    #[test]
    fn speaker_queue_retries_when_full_without_dropping() {
        let (sender, _receiver) = std_mpsc::sync_channel(1);
        assert!(matches!(queue_speaker(&sender, vec![1]), SpeakerQueue::Queued));
        match queue_speaker(&sender, vec![7, 8]) {
            SpeakerQueue::Retry(frame) => assert_eq!(frame, vec![7, 8]),
            other => panic!("the full frame must be retried, got a drop path: {other:?}"),
        }
    }

    #[test]
    fn aec3_attenuates_far_end_echo_on_capture() {
        let mut apm = AudioProcessingModule::new(true, false, true, false);
        let mut rng = 0x1234_5678u32;
        let mut next_sample = || -> i16 {
            rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
            ((rng >> 16) as i16) / 4
        };
        let delay_frames = 4usize; // 40 ms acoustic echo delay
        let mut ring: VecDeque<Vec<i16>> = VecDeque::new();
        let mut input_energy = 0f64;
        let mut output_energy = 0f64;
        for step in 0..160 {
            let mut far: Vec<i16> = (0..PLAYBACK_SAMPLES).map(|_| next_sample()).collect();
            ring.push_back(far.clone());
            apm.process_reverse_stream(&mut far, PLAYBACK_RATE as i32, 1)
                .unwrap();
            let mut near = if ring.len() > delay_frames {
                ring.pop_front().unwrap().into_iter().map(|s| s / 2).collect()
            } else {
                vec![0i16; PLAYBACK_SAMPLES]
            };
            let before: f64 = near.iter().map(|&s| f64::from(s).powi(2)).sum();
            apm.set_stream_delay_ms((delay_frames * 10) as i32).unwrap();
            apm.process_stream(&mut near, PLAYBACK_RATE as i32, 1)
                .unwrap();
            let after: f64 = near.iter().map(|&s| f64::from(s).powi(2)).sum();
            if step >= 100 {
                input_energy += before;
                output_energy += after;
            }
        }
        assert!(
            output_energy < input_energy * 0.25,
            "AEC3 did not attenuate echo enough: in={input_energy:.0}, out={output_energy:.0}"
        );
    }

    #[test]
    fn full_apm_preserves_near_end_speech_when_far_end_is_silent() {
        let mut apm = AudioProcessingModule::new(true, true, true, true);
        let mut out_peak = 0i32;
        let mut out_energy = 0f64;
        for step in 0..80 {
            let mut far = vec![0i16; PLAYBACK_SAMPLES];
            apm.process_reverse_stream(&mut far, PLAYBACK_RATE as i32, 1)
                .unwrap();
            // Speech-band harmonic signal (220 Hz + 440 Hz + 880 Hz).
            let mut near: Vec<i16> = (0..PLAYBACK_SAMPLES)
                .map(|i| {
                    let t = ((step * PLAYBACK_SAMPLES + i) as f64) / f64::from(PLAYBACK_RATE);
                    let s = (2.0 * std::f64::consts::PI * 220.0 * t).sin() * 0.5
                        + (2.0 * std::f64::consts::PI * 440.0 * t).sin() * 0.3
                        + (2.0 * std::f64::consts::PI * 880.0 * t).sin() * 0.2;
                    (s * 6000.0) as i16
                })
                .collect();
            apm.set_stream_delay_ms(ESTIMATED_AUDIO_DELAY_MS).unwrap();
            apm.process_stream(&mut near, PLAYBACK_RATE as i32, 1)
                .unwrap();
            if step >= 20 {
                for &sample in &near {
                    out_peak = out_peak.max(i32::from(sample).abs());
                    out_energy += f64::from(sample).powi(2);
                }
            }
        }
        assert!(
            out_peak > 1000 && out_energy > 1e8,
            "full APM unexpectedly crushed near-end speech: peak={out_peak}, energy={out_energy:.0}"
        );
    }

    #[tokio::test]
    async fn capture_drains_stale_startup_frames_and_accepts_10ms_without_drops() {
        let engine = crate::engine::Engine::prepare().await.unwrap();
        let gate = engine.microphone_gate();
        let (mic_tx, mic_rx) = std_mpsc::sync_channel(32);
        let (speaker_tx, _speaker_rx) = std_mpsc::sync_channel(16);
        // Simulate 160 ms of stale pre-connect frames already buffered before PcmBridge starts.
        for _ in 0..16 {
            mic_tx.try_send(vec![9_000; PLAYBACK_SAMPLES]).unwrap();
        }
        let bridge = PcmBridge::start(gate.clone(), mic_rx, speaker_tx);
        // Wait briefly for the capture thread to drain stale pre-connect frames.
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(bridge.microphone_level_handle().load(Ordering::Relaxed), 0);
        assert!(gate.set_enabled(true));
        // Push 20 consecutive 10 ms speech frames (200 ms) — all must be accepted with zero errors.
        for step in 0..20 {
            let samples: Vec<i16> = (0..PLAYBACK_SAMPLES)
                .map(|i| {
                    let t = ((step * PLAYBACK_SAMPLES + i) as f64) / f64::from(PLAYBACK_RATE);
                    (8_000.0 * (2.0 * std::f64::consts::PI * 300.0 * t).sin()) as i16
                })
                .collect();
            mic_tx.send(samples).unwrap();
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(!bridge.failed(), "10 ms capture frames caused bridge failure");
        assert!(
            bridge.microphone_level_handle().load(Ordering::Relaxed) > 0,
            "post-APM level did not advance on 10 ms capture frames"
        );
        bridge.stop().await;
    }
}
