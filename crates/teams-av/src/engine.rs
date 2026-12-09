//! A single libwebrtc peer owns the microphone and negotiated camera slots.
//! The caller owns device capture, signaling, authorization, and UI.
use crate::{
    error::{Error, Result},
    sdp,
};
use libwebrtc::{
    audio_source::native::NativeAudioSource,
    peer_connection_factory::native::PeerConnectionFactoryExt,
    prelude::*,
    rtp_parameters::{DegradationPreference, Priority},
    video_source::native::NativeVideoSource,
};
use rand::Rng;
use tokio::sync::mpsc;

const RECEIVE_SLOTS: usize = 9;
const MAX_SDP_BYTES: usize = 256 * 1024;
const DEFAULT_SHARE_MAX_BITRATE: u64 = 3_000_000;
const MIN_SHARE_BITRATE: u64 = 1_200_000;
const DEFAULT_CAMERA_MAX_BITRATE: u64 = 2_500_000;

/// Camera slots after our own line, plus the presentation slot when it has a stream id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReceivePlan {
    pub cameras: Vec<(String, u32)>,
    pub screen: Option<(String, u32)>,
}

/// A received track and its negotiated MID. No participant identity is guessed.
pub struct IncomingTrack {
    pub mid: Option<String>,
    pub track: MediaStreamTrack,
}

#[derive(Default)]
pub struct AudioMetrics {
    pub packets: u64,
    pub lost: u64,
    pub concealed_samples: u64,
    pub jitter_micros: u64,
    pub packets_sent: u64,
    pub bytes_sent: u64,
}

/// Closing a partially initialized peer is as important as closing a joined one.
struct OwnedPeer(PeerConnection);
impl Drop for OwnedPeer {
    fn drop(&mut self) {
        self.0.on_track(None);
        self.0.on_ice_candidate(None);
        self.0.close();
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct SourceIds {
    camera: Option<u32>,
    share: Option<u32>,
}

fn update_source_ids(
    target: &std::sync::Mutex<SourceIds>,
    teams_sdp: &str,
    lines: &[sdp::SignaledLine],
) {
    let Ok(streams) = sdp::stream_lines(teams_sdp, lines) else {
        return;
    };
    let camera = streams
        .iter()
        .find(|line| line.role == sdp::LineRole::MainVideo && line.source_stream_id.is_some())
        .and_then(|line| line.source_stream_id);
    let share = streams
        .iter()
        .find(|line| line.role == sdp::LineRole::ScreenShare && line.source_stream_id.is_some())
        .and_then(|line| line.source_stream_id);
    let mut guard = target.lock().unwrap_or_else(|e| e.into_inner());
    if camera.is_some() {
        guard.camera = camera;
    }
    if share.is_some() {
        guard.share = share;
    }
}

/// A cloned signaling handle; dropping it does not own or close the call.
#[derive(Clone)]
pub struct Negotiator {
    peer: PeerConnection,
    plan: std::sync::Arc<std::sync::Mutex<sdp::OfferPlan>>,
    source_ids: std::sync::Arc<std::sync::Mutex<SourceIds>>,
}
impl Negotiator {
    #[cfg(feature = "test-support")]
    pub async fn add_candidate(&self, candidate: IceCandidate) -> Result<()> {
        self.peer
            .add_ice_candidate(candidate)
            .await
            .map_err(|_| Error::Engine)
    }
    pub async fn answer_offer(&self, teams_offer: &str) -> Result<String> {
        self.answer_keeping(teams_offer, None).await
    }

    /// `keep_share` is our own presentation mid while we are sending it.
    /// Every other share line in the answer stays receive-only.
    pub async fn answer_keeping(&self, teams_offer: &str, keep_share: Option<&str>) -> Result<String> {
        if teams_offer.len() > MAX_SDP_BYTES {
            return Err(Error::Engine);
        }
        let remote = sdp::from_teams_offer(teams_offer)?;
        let offer = SessionDescription::parse(&remote.browser_sdp, SdpType::Offer)
            .map_err(|_| Error::Engine)?;
        self.peer
            .set_remote_description(offer)
            .await
            .map_err(|_| Error::Engine)?;
        let answer = self
            .peer
            .create_answer(AnswerOptions::default())
            .await
            .map_err(|_| Error::Engine)?;
        let mut browser_answer = answer.to_string();
        let plan = remote.plan();
        for mid in &plan.screen_share_mids {
            if keep_share == Some(mid.as_str()) {
                continue;
            }
            browser_answer = sdp::stop_sending_on(&browser_answer, mid);
        }
        let local = SessionDescription::parse(&browser_answer, SdpType::Answer)
            .map_err(|_| Error::Engine)?;
        self.peer
            .set_local_description(local)
            .await
            .map_err(|_| Error::Engine)?;
        *self.plan.lock().unwrap_or_else(|e| e.into_inner()) = plan;
        update_source_ids(&self.source_ids, teams_offer, &remote.lines);
        let mut numbers = || rand::thread_rng().gen_range(1..=u32::MAX - 100);
        Ok(sdp::to_teams_answer(&browser_answer, &remote, &mut numbers)?.sdp)
    }
}

struct PendingShareReoffer {
    offer: sdp::SignaledOffer,
    browser_offer: String,
    plan: sdp::OfferPlan,
    prev_share: Option<RtpTransceiver>,
    prev_direction: Option<RtpTransceiverDirection>,
    added_transceiver: bool,
    stopping: bool,
}

#[derive(Debug, Default)]
struct CandidateTracker {
    total: std::sync::atomic::AtomicUsize,
    relay_udp: std::sync::atomic::AtomicUsize,
    relay_tcp: std::sync::atomic::AtomicUsize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CandidateCounts {
    pub total: usize,
    pub relay_udp: usize,
    pub relay_tcp: usize,
}

impl CandidateTracker {
    fn record(&self, candidate: &IceCandidate) {
        use std::sync::atomic::Ordering;
        self.total.fetch_add(1, Ordering::Relaxed);
        let text = candidate.candidate();
        let mut parts = text.split_whitespace();
        let transport = parts.nth(2).unwrap_or_default();
        let is_relay = text
            .split_whitespace()
            .zip(text.split_whitespace().skip(1))
            .any(|(k, v)| k.eq_ignore_ascii_case("typ") && v.eq_ignore_ascii_case("relay"));
        if is_relay {
            if transport.eq_ignore_ascii_case("udp") {
                self.relay_udp.fetch_add(1, Ordering::Relaxed);
            } else if transport.eq_ignore_ascii_case("tcp") {
                self.relay_tcp.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    fn snapshot(&self) -> CandidateCounts {
        use std::sync::atomic::Ordering;
        CandidateCounts {
            total: self.total.load(Ordering::Relaxed),
            relay_udp: self.relay_udp.load(Ordering::Relaxed),
            relay_tcp: self.relay_tcp.load(Ordering::Relaxed),
        }
    }
}

pub struct Engine {
    factory: PeerConnectionFactory,
    peer: OwnedPeer,
    /// Kept alive so the meeting offer retains its data m-line.
    #[allow(dead_code)]
    data_channel: Option<DataChannel>,
    audio_source: NativeAudioSource,
    microphone_gate: crate::pcm::MicrophoneGate,
    camera: Option<RtpTransceiver>,
    camera_source: Option<NativeVideoSource>,
    camera_size: Option<(u32, u32)>,
    share: Option<RtpTransceiver>,
    share_source: Option<NativeVideoSource>,
    share_size: Option<(u32, u32)>,
    send_filter: crate::send_control::RequestFilter,
    send_limits: Option<Vec<crate::send_control::SendLimit>>,
    share_send_limits: Option<Vec<crate::send_control::SendLimit>>,
    source_ids: std::sync::Arc<std::sync::Mutex<SourceIds>>,
    offer: sdp::SignaledOffer,
    browser_offer: String,
    plan: std::sync::Arc<std::sync::Mutex<sdp::OfferPlan>>,
    pending_share_reoffer: Option<PendingShareReoffer>,
    screen_mid: String,
    remote_plan: Option<ReceivePlan>,
    incoming: Option<mpsc::Receiver<IncomingTrack>>,
    candidates: Option<mpsc::Receiver<IceCandidate>>,
    candidate_overflow: std::sync::Arc<std::sync::atomic::AtomicBool>,
    candidate_tracker: std::sync::Arc<CandidateTracker>,
}

impl Engine {
    /// Prepare a local peer with no ICE servers. Useful for isolated tests.
    pub async fn prepare() -> Result<Self> {
        Self::prepare_with_ice(Vec::new()).await
    }

    /// A caller may supply validated TURN credentials from the active session.
    /// No OS audio or camera device is opened by preparation.
    pub async fn prepare_with_ice(ice_servers: Vec<IceServer>) -> Result<Self> {
        Self::prepare_with_audio_rate(ice_servers, 48_000).await
    }

    /// Match the explicit PCM capture clock owned by the caller.
    pub async fn prepare_with_audio_rate(
        ice_servers: Vec<IceServer>,
        sample_rate: u32,
    ) -> Result<Self> {
        Self::prepare_layout(ice_servers, sample_rate, RECEIVE_SLOTS).await
    }

    /// `receive_slots` is 9 for a meeting gallery and 0 for a direct call.
    /// A direct call keeps one camera line and one screen line, the same shape
    /// the other native client uses for one person.
    pub async fn prepare_layout(
        ice_servers: Vec<IceServer>,
        sample_rate: u32,
        receive_slots: usize,
    ) -> Result<Self> {
        if !matches!(sample_rate, 8_000 | 48_000) {
            return Err(Error::Engine);
        }
        let factory = PeerConnectionFactory::default();
        let mut config = RtcConfiguration::default();
        if !ice_servers.is_empty() {
            config.ice_transport_type = IceTransportsType::Relay;
        }
        config.ice_servers = ice_servers;
        let peer = OwnedPeer(
            factory
                .create_peer_connection(config)
                .map_err(|_| Error::Engine)?,
        );
        let (candidate_tx, candidates) = mpsc::channel(256);
        let candidate_overflow = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let overflow = candidate_overflow.clone();
        let candidate_tracker = std::sync::Arc::new(CandidateTracker::default());
        let tracker = candidate_tracker.clone();
        // Install before set_local_description; gathering may start immediately.
        peer.0.on_ice_candidate(Some(Box::new(move |candidate| {
            tracker.record(&candidate);
            if candidate_tx.try_send(candidate).is_err() {
                overflow.store(true, std::sync::atomic::Ordering::Release);
            }
        })));
        let (track_tx, incoming) = mpsc::channel(32);
        peer.0.on_track(Some(Box::new(move |event| {
            let _ = track_tx.try_send(IncomingTrack {
                mid: event.transceiver.mid(),
                track: event.track,
            });
        })));

        // Created before the media lines; libwebrtc still places it after them.
        let data_channel = peer
            .0
            .create_data_channel("main-channel", DataChannelInit::default())
            .map_err(|_| Error::Engine)?;

        // Direct 10 ms frames avoid replaying buffered speech across a mute.
        let audio_source = NativeAudioSource::new(AudioSourceOptions::default(), sample_rate, 1, 0);
        let audio_track = factory.create_audio_track("microphone", audio_source.clone());
        let microphone_gate =
            crate::pcm::MicrophoneGate::new(audio_track.clone(), audio_source.clone());
        peer.0
            .add_transceiver(
                MediaStreamTrack::Audio(audio_track.clone()),
                RtpTransceiverInit {
                    direction: RtpTransceiverDirection::SendRecv,
                    stream_ids: vec!["microphone".into()],
                    send_encodings: Vec::new(),
                },
            )
            .map_err(|_| Error::Engine)?;

        let sending = h264(factory.get_rtp_sender_capabilities(MediaType::Video).codecs);
        let receiving = h264(
            factory
                .get_rtp_receiver_capabilities(MediaType::Video)
                .codecs,
        );
        if !sending
            .iter()
            .any(|codec| codec.mime_type.eq_ignore_ascii_case("video/h264"))
            || !receiving
                .iter()
                .any(|codec| codec.mime_type.eq_ignore_ascii_case("video/h264"))
        {
            return Err(Error::Engine);
        }
        let camera = add_video(
            &peer.0,
            RtpTransceiverDirection::SendRecv,
            Some("camera"),
            sending.clone(),
            receive_slots > 0,
        )?;
        for _ in 0..receive_slots {
            add_video(
                &peer.0,
                RtpTransceiverDirection::RecvOnly,
                None,
                receiving.clone(),
                false,
            )?;
        }
        // The presentation line stays recvonly until the user picks a screen.
        let share = add_video(
            &peer.0,
            RtpTransceiverDirection::SendRecv,
            Some("screen"),
            sending,
            false,
        )?;

        let browser = peer
            .0
            .create_offer(OfferOptions {
                offer_to_receive_audio: true,
                offer_to_receive_video: true,
                ..OfferOptions::default()
            })
            .await
            .map_err(|_| Error::Engine)?;
        let browser_offer = browser.to_string();
        peer.0
            .set_local_description(browser)
            .await
            .map_err(|_| Error::Engine)?;
        let screen_mid = (receive_slots + 2).to_string();
        let plan = sdp::OfferPlan {
            screen_share_mids: vec![screen_mid.clone()],
            ..Default::default()
        };
        // The SDP adapter reserves 100 SSRCs for simulcast. Leave headroom so
        // a random value cannot overflow that range.
        let mut numbers = || rand::thread_rng().gen_range(1..=u32::MAX - 100);
        let offer = sdp::to_teams_offer(&browser_offer, &plan, &mut numbers)?;
        Ok(Self {
            factory,
            peer,
            data_channel: Some(data_channel),
            audio_source,
            microphone_gate,
            camera: Some(camera),
            camera_source: None,
            camera_size: None,
            share: Some(share),
            share_source: None,
            share_size: None,
            send_filter: Default::default(),
            send_limits: None,
            share_send_limits: None,
            source_ids: std::sync::Arc::new(std::sync::Mutex::new(SourceIds::default())),
            offer,
            browser_offer,
            plan: std::sync::Arc::new(std::sync::Mutex::new(plan)),
            pending_share_reoffer: None,
            screen_mid,
            remote_plan: None,
            incoming: Some(incoming),
            candidates: Some(candidates),
            candidate_overflow,
            candidate_tracker,
        })
    }

    /// Answer an incoming Teams SDP offer (1:1 direct or mixer) as the callee.
    ///
    /// Sets the translated remote offer, attaches our microphone track, keeps
    /// screen-share and gallery slots receive-only, and sets our local answer.
    /// Returns `(Engine, signaled_teams_answer_sdp)`.
    pub async fn prepare_answer(
        ice_servers: Vec<IceServer>,
        sample_rate: u32,
        teams_offer: &str,
        accept_video: bool,
    ) -> Result<(Self, String)> {
        if !matches!(sample_rate, 8_000 | 48_000) || teams_offer.len() > MAX_SDP_BYTES {
            return Err(Error::Engine);
        }
        let remote = sdp::from_teams_offer(teams_offer)?;
        let remote_plan_meta = remote.plan();
        let factory = PeerConnectionFactory::default();
        let mut config = RtcConfiguration::default();
        if !ice_servers.is_empty() {
            config.ice_transport_type = IceTransportsType::Relay;
        }
        config.ice_servers = ice_servers;
        let peer = OwnedPeer(
            factory
                .create_peer_connection(config)
                .map_err(|_| Error::Engine)?,
        );
        let (candidate_tx, candidates) = mpsc::channel(256);
        let candidate_overflow = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let overflow = candidate_overflow.clone();
        let candidate_tracker = std::sync::Arc::new(CandidateTracker::default());
        let tracker = candidate_tracker.clone();
        peer.0.on_ice_candidate(Some(Box::new(move |candidate| {
            tracker.record(&candidate);
            if candidate_tx.try_send(candidate).is_err() {
                overflow.store(true, std::sync::atomic::Ordering::Release);
            }
        })));
        let (track_tx, incoming) = mpsc::channel(32);
        peer.0.on_track(Some(Box::new(move |event| {
            let _ = track_tx.try_send(IncomingTrack {
                mid: event.transceiver.mid(),
                track: event.track,
            });
        })));

        let offer = SessionDescription::parse(&remote.browser_sdp, SdpType::Offer)
            .map_err(|_| Error::Engine)?;
        peer.0
            .set_remote_description(offer)
            .await
            .map_err(|_| Error::Engine)?;

        let audio_source = NativeAudioSource::new(AudioSourceOptions::default(), sample_rate, 1, 0);
        let audio_track = factory.create_audio_track("microphone", audio_source.clone());
        let microphone_gate =
            crate::pcm::MicrophoneGate::new(audio_track.clone(), audio_source.clone());

        let sending = h264(factory.get_rtp_sender_capabilities(MediaType::Video).codecs);
        let receiving = h264(
            factory
                .get_rtp_receiver_capabilities(MediaType::Video)
                .codecs,
        );

        let primary_camera_mid = remote
            .lines
            .iter()
            .find(|line| line.role == sdp::LineRole::MainVideo)
            .and_then(|line| line.browser_mids.first())
            .cloned();
        // Prefer a non-folded ScreenShare line when present. Otherwise pick
        // the carrier mid (.last()), never a synthetic folded sub-mid like "3-0":
        // remote presentation stream ids and Teams signaling always use the carrier.
        let primary_share_mid = remote
            .lines
            .iter()
            .find(|line| line.role == sdp::LineRole::ScreenShare && line.browser_mids.len() == 1)
            .or_else(|| {
                remote
                    .lines
                    .iter()
                    .find(|line| line.role == sdp::LineRole::ScreenShare)
            })
            .and_then(|line| line.browser_mids.last())
            .cloned();
        let mut camera = None;
        let mut share = None;
        let mut audio_attached = false;

        for transceiver in peer.0.transceivers() {
            let mid = transceiver.mid();
            match transceiver.receiver().track() {
                Some(MediaStreamTrack::Audio(_)) if !audio_attached => {
                    transceiver
                        .sender()
                        .set_track(Some(MediaStreamTrack::Audio(audio_track.clone())))
                        .map_err(|_| Error::Engine)?;
                    let _ = transceiver.set_direction(RtpTransceiverDirection::SendRecv);
                    audio_attached = true;
                }
                Some(MediaStreamTrack::Video(_)) => {
                    let is_share = mid
                        .as_deref()
                        .is_some_and(|m| remote_plan_meta.screen_share_mids.iter().any(|s| s == m));
                    let is_folded = mid
                        .as_deref()
                        .is_some_and(|m| is_folded_mid(&remote_plan_meta, m));
                    let is_primary_camera = mid.is_some() && mid == primary_camera_mid;
                    let is_primary_share = mid.is_some() && mid == primary_share_mid;
                    if is_primary_camera {
                        if !sending.is_empty() {
                            let _ = transceiver.set_codec_preferences(sending.clone());
                        }
                        let dir = if is_folded {
                            RtpTransceiverDirection::RecvOnly
                        } else {
                            // Keep negotiated current_direction=SendRecv (no track attached
                            // until the user enables camera) so turning camera on mid-call
                            // sends frames immediately via UpdateMediaDescriptions.
                            let _ = accept_video;
                            RtpTransceiverDirection::SendRecv
                        };
                        let _ = transceiver.set_direction(dir);
                        camera = Some(transceiver);
                    } else if is_share || is_primary_share {
                        if is_primary_share && !is_folded {
                            if !sending.is_empty() {
                                let _ = transceiver.set_codec_preferences(sending.clone());
                            }
                            // Non-folded presentation line stays SendRecv (with no track
                            // until the user shares screen) so libwebrtc encodes H.264
                            // immediately when start_share() attaches the screen track.
                            let _ = transceiver.set_direction(RtpTransceiverDirection::SendRecv);
                        } else {
                            if !receiving.is_empty() {
                                let _ = transceiver.set_codec_preferences(receiving.clone());
                            }
                            let _ = transceiver.set_direction(RtpTransceiverDirection::RecvOnly);
                        }
                        if is_primary_share {
                            share = Some(transceiver);
                        }
                    } else {
                        if !receiving.is_empty() {
                            let _ = transceiver.set_codec_preferences(receiving.clone());
                        }
                        let _ = transceiver.set_direction(RtpTransceiverDirection::RecvOnly);
                    }
                }
                _ => {}
            }
        }
        if !audio_attached {
            return Err(Error::Engine);
        }

        let answer = peer
            .0
            .create_answer(AnswerOptions::default())
            .await
            .map_err(|_| Error::Engine)?;
        let mut browser_answer = answer.to_string();
        for mid in &remote_plan_meta.screen_share_mids {
            let keep_local_share =
                !is_folded_mid(&remote_plan_meta, mid) && primary_share_mid.as_deref() == Some(mid.as_str());
            if !keep_local_share {
                browser_answer = sdp::stop_sending_on(&browser_answer, mid);
            }
        }
        for line in &remote.lines {
            if line.role == sdp::LineRole::MainVideo {
                for mid in &line.browser_mids {
                    let keep_local_camera =
                        !is_folded_mid(&remote_plan_meta, mid) && primary_camera_mid.as_deref() == Some(mid.as_str());
                    if !keep_local_camera {
                        browser_answer = sdp::stop_sending_on(&browser_answer, mid);
                    }
                }
            }
        }
        let local = SessionDescription::parse(&browser_answer, SdpType::Answer)
            .map_err(|_| Error::Engine)?;
        peer.0
            .set_local_description(local)
            .await
            .map_err(|_| Error::Engine)?;

        let mut numbers = || rand::thread_rng().gen_range(1..=u32::MAX - 100);
        let signaled = sdp::to_teams_answer(&browser_answer, &remote, &mut numbers)?;
        let signaled_sdp = signaled.sdp.clone();

        let streams = sdp::stream_lines(teams_offer, &remote.lines).unwrap_or_default();
        let slot = |line: &sdp::StreamLine| Some((line.browser_mid.clone(), line.source_stream_id?));
        let main_videos: Vec<_> = streams
            .iter()
            .filter(|line| line.role == sdp::LineRole::MainVideo)
            .collect();
        let skip = usize::from(main_videos.len() > 1);
        let receive_plan = ReceivePlan {
            cameras: main_videos.into_iter().skip(skip).filter_map(slot).collect(),
            screen: streams
                .iter()
                .find(|line| line.role == sdp::LineRole::ScreenShare)
                .and_then(slot),
        };
        let source_ids = std::sync::Arc::new(std::sync::Mutex::new(SourceIds::default()));
        update_source_ids(&source_ids, teams_offer, &remote.lines);
        let screen_mid = primary_share_mid.unwrap_or_default();

        Ok((
            Self {
                factory,
                peer,
                data_channel: None,
                audio_source,
                microphone_gate,
                camera,
                camera_source: None,
                camera_size: None,
                share,
                share_source: None,
                share_size: None,
                send_filter: Default::default(),
                send_limits: None,
                share_send_limits: None,
                source_ids,
                offer: signaled,
                browser_offer: browser_answer,
                plan: std::sync::Arc::new(std::sync::Mutex::new(remote_plan_meta)),
                pending_share_reoffer: None,
                screen_mid,
                remote_plan: Some(receive_plan),
                incoming: Some(incoming),
                candidates: Some(candidates),
                candidate_overflow,
                candidate_tracker,
            },
            signaled_sdp,
        ))
    }

    pub fn initial_receive_plan(&self) -> Option<ReceivePlan> {
        self.remote_plan.clone()
    }

    pub fn signaled_offer(&self) -> &str {
        &self.offer.sdp
    }
    #[cfg(feature = "test-support")]
    pub fn browser_offer_for_fixture(&self) -> &str {
        &self.browser_offer
    }

    pub fn camera_mid(&self) -> Option<String> {
        self.camera.as_ref().and_then(RtpTransceiver::mid)
    }

    pub fn share_mid(&self) -> Option<String> {
        self.share.as_ref().and_then(RtpTransceiver::mid)
    }

    /// True when our outbound screen-share transceiver is negotiated to send
    /// (`SendRecv` or `SendOnly`) in libwebrtc.
    pub fn share_can_send(&self) -> bool {
        let Some(share) = &self.share else {
            return false;
        };
        if share.mid().is_none() {
            return false;
        }
        matches!(
            share.current_direction(),
            Some(RtpTransceiverDirection::SendRecv | RtpTransceiverDirection::SendOnly)
        )
    }

    /// Numeric code for libwebrtc's negotiated `share.current_direction()`:
    /// 0=none, 1=SendRecv, 2=RecvOnly, 3=SendOnly, 4=Inactive, 5=Stopped.
    pub fn share_direction_code(&self) -> usize {
        match self.share.as_ref().and_then(|s| s.current_direction()) {
            Some(RtpTransceiverDirection::SendRecv) => 1,
            Some(RtpTransceiverDirection::RecvOnly) => 2,
            Some(RtpTransceiverDirection::SendOnly) => 3,
            Some(RtpTransceiverDirection::Inactive) => 4,
            Some(RtpTransceiverDirection::Stopped) => 5,
            None => 0,
        }
    }

    pub fn sharing(&self) -> bool {
        self.share_source.is_some()
    }

    /// Prepare a client-initiated Teams SDP re-offer that promotes the existing
    /// `applicationsharing-video` transceiver (folded carrier or non-folded) to
    /// `sendrecv` with a real screen track + real SSRC (official Teams `b6`
    /// format `a=x-multi-stream:<N> <REAL_SSRC> 99` when folded), or creates a
    /// new transceiver only if the call had no presentation m-line at all.
    pub async fn prepare_share_reoffer(&mut self, width: u32, height: u32) -> Result<String> {
        if !(2..=1920).contains(&width)
            || !(2..=1920).contains(&height)
            || width % 2 != 0
            || height % 2 != 0
            || self.pending_share_reoffer.is_some()
        {
            return Err(Error::Engine);
        }
        let source = NativeVideoSource::new(VideoResolution { width, height }, false);
        let track = self.factory.create_video_track("screen", source.clone());
        let sending = h264(self.factory.get_rtp_sender_capabilities(MediaType::Video).codecs);
        let prev_share = self.share.clone();
        let prev_direction = prev_share.as_ref().map(RtpTransceiver::direction);
        let (target_share, added_transceiver) = if let Some(transceiver) = self.share.clone() {
            if !sending.is_empty() {
                let _ = transceiver.set_codec_preferences(sending);
            }
            transceiver
                .set_direction(RtpTransceiverDirection::SendRecv)
                .map_err(|_| Error::Engine)?;
            transceiver
                .sender()
                .set_track(Some(MediaStreamTrack::Video(track)))
                .map_err(|_| Error::Engine)?;
            (transceiver, false)
        } else {
            let transceiver = add_video(
                &self.peer.0,
                RtpTransceiverDirection::SendRecv,
                Some("screen"),
                sending,
                false,
            )?;
            transceiver
                .sender()
                .set_track(Some(MediaStreamTrack::Video(track)))
                .map_err(|_| Error::Engine)?;
            (transceiver, true)
        };
        let browser = match self
            .peer
            .0
            .create_offer(OfferOptions {
                offer_to_receive_audio: true,
                offer_to_receive_video: true,
                ..OfferOptions::default()
            })
            .await
        {
            Ok(offer) => offer,
            Err(_) => {
                let _ = target_share.sender().set_track(None);
                if let Some(dir) = prev_direction {
                    let _ = target_share.set_direction(dir);
                }
                return Err(Error::Engine);
            }
        };
        let browser_offer = browser.to_string();
        if self.peer.0.set_local_description(browser).await.is_err() {
            let _ = target_share.sender().set_track(None);
            if let Some(dir) = prev_direction {
                let _ = target_share.set_direction(dir);
            }
            return Err(Error::Engine);
        }
        let Some(new_mid) = target_share.mid() else {
            let _ = target_share.sender().set_track(None);
            if let Some(dir) = prev_direction {
                let _ = target_share.set_direction(dir);
            }
            if let Ok(rollback) = SessionDescription::parse("", SdpType::Rollback) {
                let _ = self.peer.0.set_local_description(rollback).await;
            }
            return Err(Error::Engine);
        };
        let mut next_plan = self.plan.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if !next_plan.screen_share_mids.iter().any(|m| m == &new_mid) {
            next_plan.screen_share_mids.push(new_mid);
        }
        let mut numbers = || rand::thread_rng().gen_range(1..=u32::MAX - 100);
        let offer = match sdp::to_teams_offer(&browser_offer, &next_plan, &mut numbers) {
            Ok(offer) => offer,
            Err(error) => {
                let _ = target_share.sender().set_track(None);
                if let Some(dir) = prev_direction {
                    let _ = target_share.set_direction(dir);
                }
                if let Ok(rollback) = SessionDescription::parse("", SdpType::Rollback) {
                    let _ = self.peer.0.set_local_description(rollback).await;
                }
                return Err(error);
            }
        };
        let teams_sdp = offer.sdp.clone();
        self.share = Some(target_share);
        self.share_source = Some(source);
        self.share_size = Some((width, height));
        self.pending_share_reoffer = Some(PendingShareReoffer {
            offer,
            browser_offer,
            plan: next_plan,
            prev_share,
            prev_direction,
            added_transceiver,
            stopping: false,
        });
        let _ = self.configure_share_sender(1.0, Some(15.0), Some(DEFAULT_SHARE_MAX_BITRATE));
        Ok(teams_sdp)
    }

    /// Prepare a client-initiated Teams SDP re-offer that stops sending screen
    /// share (`recvonly`, no track attached) on a 1:1 call after a `ScreenSharer`
    /// re-offer so the remote peer exits ScreenViewer mode cleanly.
    pub async fn prepare_share_stop_reoffer(&mut self) -> Result<String> {
        if self.pending_share_reoffer.is_some() {
            return Err(Error::Engine);
        }
        let share = self.share.clone().ok_or(Error::Engine)?;
        let prev_direction = Some(share.direction());
        let _ = share.sender().set_track(None);
        share
            .set_direction(RtpTransceiverDirection::RecvOnly)
            .map_err(|_| Error::Engine)?;
        self.share_source = None;
        self.share_size = None;
        let browser = match self
            .peer
            .0
            .create_offer(OfferOptions {
                offer_to_receive_audio: true,
                offer_to_receive_video: true,
                ..OfferOptions::default()
            })
            .await
        {
            Ok(offer) => offer,
            Err(_) => {
                if let Some(dir) = prev_direction {
                    let _ = share.set_direction(dir);
                }
                return Err(Error::Engine);
            }
        };
        let browser_offer = browser.to_string();
        if self.peer.0.set_local_description(browser).await.is_err() {
            if let Some(dir) = prev_direction {
                let _ = share.set_direction(dir);
            }
            return Err(Error::Engine);
        }
        let next_plan = self.plan.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut numbers = || rand::thread_rng().gen_range(1..=u32::MAX - 100);
        let offer = match sdp::to_teams_offer(&browser_offer, &next_plan, &mut numbers) {
            Ok(offer) => offer,
            Err(error) => {
                if let Some(dir) = prev_direction {
                    let _ = share.set_direction(dir);
                }
                if let Ok(rollback) = SessionDescription::parse("", SdpType::Rollback) {
                    let _ = self.peer.0.set_local_description(rollback).await;
                }
                return Err(error);
            }
        };
        let teams_sdp = offer.sdp.clone();
        self.pending_share_reoffer = Some(PendingShareReoffer {
            offer,
            browser_offer,
            plan: next_plan,
            prev_share: Some(share),
            prev_direction,
            added_transceiver: false,
            stopping: true,
        });
        Ok(teams_sdp)
    }

    /// Apply Teams' `MediaAnswer` to an in-flight `prepare_share_reoffer` or
    /// `prepare_share_stop_reoffer`.
    pub async fn apply_share_reoffer_answer(&mut self, teams_sdp: &str) -> Result<()> {
        if teams_sdp.len() > MAX_SDP_BYTES {
            return Err(Error::Engine);
        }
        let pending = self.pending_share_reoffer.take().ok_or(Error::Engine)?;
        let answer_sdp =
            match sdp::to_browser_answer(teams_sdp, &pending.offer, &pending.browser_offer) {
                Ok(sdp) => sdp,
                Err(error) => {
                    self.pending_share_reoffer = Some(pending);
                    return Err(error);
                }
            };
        let answer = match SessionDescription::parse(&answer_sdp, SdpType::Answer) {
            Ok(answer) => answer,
            Err(_) => {
                self.pending_share_reoffer = Some(pending);
                return Err(Error::Engine);
            }
        };
        if self.peer.0.set_remote_description(answer).await.is_err() {
            self.pending_share_reoffer = Some(pending);
            return Err(Error::Engine);
        }
        self.offer = pending.offer;
        self.browser_offer = pending.browser_offer;
        *self.plan.lock().unwrap_or_else(|e| e.into_inner()) = pending.plan;
        update_source_ids(&self.source_ids, teams_sdp, &self.offer.lines);
        if !pending.stopping {
            if let Some(limits) = self.share_send_limits.clone() {
                let _ = self.apply_share_limits(&limits);
            } else {
                let _ =
                    self.configure_share_sender(1.0, Some(15.0), Some(DEFAULT_SHARE_MAX_BITRATE));
            }
        }
        Ok(())
    }

    /// Roll back an in-flight `prepare_share_reoffer` after rejection, timeout,
    /// or user cancellation so the peer connection stays stable.
    pub async fn rollback_share_reoffer(&mut self) {
        let Some(pending) = self.pending_share_reoffer.take() else {
            return;
        };
        if let Some(share) = &self.share {
            let _ = share.sender().set_track(None);
            if pending.added_transceiver {
                let _ = share.set_direction(RtpTransceiverDirection::Inactive);
            } else if let Some(dir) = pending.prev_direction {
                let _ = share.set_direction(dir);
            }
        }
        if let Ok(rollback) = SessionDescription::parse("", SdpType::Rollback) {
            let _ = self.peer.0.set_local_description(rollback).await;
        }
        self.share = pending.prev_share;
        self.share_source = None;
        self.share_size = None;
    }

    /// Attach a raw screen source. The caller already scaled the frame to an even size.
    pub fn start_share(&mut self, width: u32, height: u32) -> Result<()> {
        if !(2..=1920).contains(&width) || !(2..=1920).contains(&height) || width % 2 != 0 || height % 2 != 0 {
            return Err(Error::Engine);
        }
        if self.share.is_none() {
            return Err(Error::Engine);
        }
        if self.share_size == Some((width, height)) && self.share_source.is_some() {
            return Ok(());
        }
        let _ = self.stop_share();
        // Keep is_screencast=false: OpenH264 rejects WebRTC's SPS/PPS strategy
        // in screen-content mode and stalls at 0 fps on damage-driven Wayland frames.
        let source = NativeVideoSource::new(VideoResolution { width, height }, false);
        let track = self.factory.create_video_track("screen", source.clone());
        let share = self.share.as_ref().ok_or(Error::Engine)?;
        share
            .set_direction(RtpTransceiverDirection::SendRecv)
            .map_err(|_| Error::Engine)?;
        share
            .sender()
            .set_track(Some(MediaStreamTrack::Video(track)))
            .map_err(|_| Error::Engine)?;
        self.share_source = Some(source);
        self.share_size = Some((width, height));
        if let Some(limits) = self.share_send_limits.clone() {
            let _ = self.apply_share_limits(&limits);
        } else {
            let _ = self.configure_share_sender(1.0, Some(15.0), Some(DEFAULT_SHARE_MAX_BITRATE));
        }
        Ok(())
    }

    pub fn share_sender(&self) -> Option<RtpSender> {
        self.share.as_ref().map(RtpTransceiver::sender)
    }

    /// Briefly nudging scale triggers a fresh IDR keyframe in libwebrtc once
    /// Teams acknowledges `UpdateMediaDescriptions` for screen sharing.
    pub fn nudge_share_keyframe(&self) -> Result<()> {
        if self.share_source.is_none() {
            return Ok(());
        }
        let _ = self.configure_share_sender(
            crate::send_control::KEYFRAME_NUDGE,
            Some(15.0),
            Some(DEFAULT_SHARE_MAX_BITRATE),
        );
        self.configure_share_sender(1.0, Some(15.0), Some(DEFAULT_SHARE_MAX_BITRATE))
    }

    fn configure_share_sender(
        &self,
        scale_down_by: f64,
        max_framerate: Option<f64>,
        max_bitrate: Option<u64>,
    ) -> Result<()> {
        let sender = self.share.as_ref().ok_or(Error::Engine)?.sender();
        let mut parameters = sender.parameters();
        // Keep screen text crisp at native resolution: adapt framerate instead
        // of letting libwebrtc's webcam-mode QualityScaler downscale to 360p.
        parameters.set_degradation_preference(DegradationPreference::MaintainResolution);
        for encoding in &mut parameters.encodings {
            encoding.active = true;
            encoding.priority = Priority::High;
            encoding.scale_resolution_down_by = Some(scale_down_by.clamp(1.0, 16.0));
            if let Some(fps) = max_framerate {
                encoding.max_framerate = Some(fps.clamp(1.0, 60.0));
            }
            if let Some(bitrate) = max_bitrate {
                encoding.max_bitrate = Some(bitrate.min(50_000_000));
            }
        }
        sender.set_parameters(parameters).map_err(|_| Error::Engine)
    }

    pub fn push_share(&self, buffer: I420Buffer) -> bool {
        let Some(source) = &self.share_source else {
            return false;
        };
        let mut frame = VideoFrame::new(VideoRotation::VideoRotation0, buffer);
        frame.timestamp_us = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_micros() as i64;
        source.capture_frame(&frame)
    }

    pub fn stop_share(&mut self) -> Result<()> {
        if let Some(share) = &self.share {
            let _ = share.sender().set_track(None);
            // Keep non-folded share transceivers SendRecv (with no track
            // attached) so a subsequent server renegotiation does not downgrade
            // current_direction to RecvOnly before the next Share click.
            let is_folded = share.mid().is_some_and(|mid| {
                let plan = self.plan.lock().unwrap_or_else(|e| e.into_inner());
                is_folded_mid(&plan, &mid)
            });
            if is_folded {
                let _ = share.set_direction(RtpTransceiverDirection::RecvOnly);
            }
        }
        self.share_source = None;
        self.share_size = None;
        Ok(())
    }
    pub fn camera_sender(&self) -> Option<RtpSender> {
        self.camera.as_ref().map(RtpTransceiver::sender)
    }
    pub fn negotiator(&self) -> Negotiator {
        Negotiator {
            peer: self.peer.0.clone(),
            plan: self.plan.clone(),
            source_ids: self.source_ids.clone(),
        }
    }

    /// Mixer-assigned receiving slot, derived from the actual answer.
    pub fn screen_mid(&self) -> &str {
        &self.screen_mid
    }

    /// People slots are the main-video lines after our own camera.
    /// The screen slot is the presentation line, when it carries a stream id.
    pub fn receive_plan(&self, answer: &str) -> Result<ReceivePlan> {
        let streams = sdp::stream_lines(answer, &self.offer.lines)?;
        let slot = |line: &sdp::StreamLine| Some((line.browser_mid.clone(), line.source_stream_id?));
        Ok(ReceivePlan {
            cameras: streams
                .iter()
                .filter(|line| line.role == sdp::LineRole::MainVideo)
                .skip(1)
                .filter_map(slot)
                .collect(),
            screen: streams
                .iter()
                .find(|line| line.role == sdp::LineRole::ScreenShare)
                .and_then(slot),
        })
    }

    pub fn first_remote_camera_slot(&self, answer: &str) -> Result<Option<(String, u32)>> {
        Ok(self.receive_plan(answer)?.cameras.into_iter().next())
    }

    /// Take exactly once so one owner collects the candidates for signaling.
    pub fn take_candidates(&mut self) -> Option<mpsc::Receiver<IceCandidate>> {
        self.candidates.take()
    }

    pub fn candidate_overflowed(&self) -> bool {
        self.candidate_overflow
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// The caller decompresses a bounded Teams answer before applying it.
    pub async fn apply_answer(&self, teams_sdp: &str) -> Result<()> {
        if teams_sdp.len() > MAX_SDP_BYTES {
            return Err(Error::Engine);
        }
        let answer = sdp::to_browser_answer(teams_sdp, &self.offer, &self.browser_offer)?;
        let answer =
            SessionDescription::parse(&answer, SdpType::Answer).map_err(|_| Error::Engine)?;
        self.peer
            .0
            .set_remote_description(answer)
            .await
            .map_err(|_| Error::Engine)?;
        update_source_ids(&self.source_ids, teams_sdp, &self.offer.lines);
        Ok(())
    }

    pub fn audio_source(&self) -> NativeAudioSource {
        self.audio_source.clone()
    }

    pub fn microphone_gate(&self) -> crate::pcm::MicrophoneGate {
        self.microphone_gate.clone()
    }

    pub fn connection_state(&self) -> PeerConnectionState {
        self.peer.0.connection_state()
    }

    pub fn ice_connection_state(&self) -> libwebrtc::peer_connection::IceConnectionState {
        self.peer.0.ice_connection_state()
    }

    pub fn ice_gathering_state(&self) -> libwebrtc::peer_connection::IceGatheringState {
        self.peer.0.ice_gathering_state()
    }

    pub fn candidate_counts(&self) -> CandidateCounts {
        self.candidate_tracker.snapshot()
    }

    /// Aggregate counters only; no SDP, addresses, SSRCs, or identities.
    pub async fn audio_metrics(&self) -> Result<AudioMetrics> {
        let mut result = AudioMetrics::default();
        for stat in self.peer.0.get_stats().await.map_err(|_| Error::Engine)? {
            match stat {
                libwebrtc::stats::RtcStats::InboundRtp(stream) if stream.stream.kind == "audio" => {
                    result.packets = result
                        .packets
                        .saturating_add(stream.received.packets_received);
                    result.lost = result
                        .lost
                        .saturating_add(stream.received.packets_lost.max(0) as u64);
                    result.concealed_samples = result
                        .concealed_samples
                        .saturating_add(stream.inbound.concealed_samples);
                    if stream.received.jitter.is_finite() && stream.received.jitter > 0.0 {
                        result.jitter_micros = result
                            .jitter_micros
                            .max((stream.received.jitter * 1_000_000.0) as u64);
                    }
                }
                libwebrtc::stats::RtcStats::OutboundRtp(stream) if stream.stream.kind == "audio" => {
                    result.packets_sent = result
                        .packets_sent
                        .saturating_add(stream.sent.packets_sent);
                    result.bytes_sent = result
                        .bytes_sent
                        .saturating_add(stream.sent.bytes_sent);
                }
                _ => {}
            }
        }
        Ok(result)
    }

    pub fn set_microphone_enabled(&self, enabled: bool) -> bool {
        self.microphone_gate.set_enabled(enabled)
    }

    pub fn start_camera(&mut self, width: u32, height: u32) -> Result<NativeVideoSource> {
        if self.camera_source.is_some()
            || self.camera.is_none()
            || width == 0
            || height == 0
            || width > 4096
            || height > 4096
        {
            return Err(Error::Engine);
        }
        let source = NativeVideoSource::new(VideoResolution { width, height }, false);
        let track = self.factory.create_video_track("camera", source.clone());
        let camera = self.camera.as_ref().ok_or(Error::Engine)?;
        let _ = camera.set_direction(RtpTransceiverDirection::SendRecv);
        camera
            .sender()
            .set_track(Some(MediaStreamTrack::Video(track)))
            .map_err(|_| Error::Engine)?;
        self.camera_source = Some(source.clone());
        self.camera_size = Some((width, height));
        if self.send_limits.is_some() {
            if self.apply_camera_limits().is_err() {
                let _ = self.stop_camera();
                return Err(Error::Engine);
            }
        } else {
            let sender = camera.sender();
            let mut parameters = sender.parameters();
            parameters.set_degradation_preference(DegradationPreference::Balanced);
            for encoding in &mut parameters.encodings {
                encoding.max_framerate = Some(30.0);
                encoding.max_bitrate = Some(DEFAULT_CAMERA_MAX_BITRATE);
            }
            let _ = sender.set_parameters(parameters);
        }
        Ok(source)
    }

    /// Applies only explicit mixer/peer VDCLC limits routed by `x-source-streamid`
    /// so camera thumbnail limits (e.g. PiP when the peer opens Chat) never
    /// downscale an active screen share.
    pub fn handle_camera_control(&mut self, body: &serde_json::Value) -> Result<()> {
        let Some(request) = crate::send_control::parse_request(body) else {
            return Ok(());
        };
        let Some(limits) = self.send_filter.admit(&request) else {
            return Ok(());
        };
        let ids = *self.source_ids.lock().unwrap_or_else(|e| e.into_inner());
        let req_id = request.source_id.and_then(|id| u32::try_from(id).ok());
        let is_share = match (req_id, ids.camera, ids.share) {
            (Some(id), _, Some(share_id)) if id == share_id => true,
            (Some(id), Some(cam_id), _) if id == cam_id => false,
            _ => {
                // Fallback when SDP lacked x-source-streamid: never let a small
                // single-layer camera thumbnail limit downscale an active share.
                let is_simulcast =
                    limits.len() > 1 || limits.iter().any(|l| l.rid.is_some());
                let large_share = limits
                    .iter()
                    .any(|l| l.max_fs.is_some_and(|fs| fs > 3600));
                !is_simulcast && (large_share || self.camera_source.is_none())
            }
        };
        if is_share {
            self.share_send_limits = Some(limits.clone());
            if self.share_source.is_some() {
                let _ = self.apply_share_limits(&limits);
            }
        } else {
            self.send_limits = Some(limits);
            if self.camera_source.is_some() {
                self.apply_camera_limits()?;
            }
        }
        Ok(())
    }

    fn apply_share_limits(&self, limits: &[crate::send_control::SendLimit]) -> Result<()> {
        let Some(share) = &self.share else {
            return Ok(());
        };
        let sender = share.sender();
        let rids: Vec<String> = sender
            .parameters()
            .encodings
            .into_iter()
            .map(|encoding| encoding.rid)
            .collect();
        let plans = crate::send_control::plan_layers(limits, self.share_size, &rids);
        let Some(plan) = plans.first() else {
            return Ok(());
        };
        let scale = plan.limits.map_or(1.0, |limit| limit.scale_down_by);
        let fps = plan.limits.and_then(|limit| limit.max_framerate).or(Some(15.0));
        let bitrate = plan
            .limits
            .and_then(|limit| limit.max_bitrate)
            .map(|rate| rate.max(MIN_SHARE_BITRATE))
            .or(Some(DEFAULT_SHARE_MAX_BITRATE));
        if plan.keyframe {
            let _ = self.configure_share_sender(scale * crate::send_control::KEYFRAME_NUDGE, fps, bitrate);
        }
        self.configure_share_sender(scale, fps, bitrate)
    }

    fn apply_camera_limits(&self) -> Result<()> {
        let Some(limits) = &self.send_limits else {
            return Ok(());
        };
        let Some(camera) = &self.camera else {
            return Ok(());
        };
        let sender = camera.sender();
        let rids: Vec<String> = sender
            .parameters()
            .encodings
            .into_iter()
            .map(|encoding| encoding.rid)
            .collect();
        let plans = crate::send_control::plan_layers(limits, self.camera_size, &rids);
        let apply = |nudge: f64| -> Result<()> {
            let mut parameters = sender.parameters();
            parameters.set_degradation_preference(DegradationPreference::Balanced);
            for encoding in &mut parameters.encodings {
                if let Some(plan) = plans.iter().find(|plan| plan.rid == encoding.rid) {
                    encoding.active = plan.active;
                    if let Some(limit) = &plan.limits {
                        encoding.scale_resolution_down_by = Some(
                            (limit.scale_down_by * if plan.keyframe { nudge } else { 1.0 })
                                .clamp(1.0, 16.0),
                        );
                        encoding.max_framerate =
                            limit.max_framerate.map(|fps| fps.clamp(1.0, 60.0));
                        encoding.max_bitrate = limit.max_bitrate.map(|rate| rate.min(50_000_000));
                    }
                }
            }
            sender.set_parameters(parameters).map_err(|_| Error::Engine)
        };
        if plans.iter().any(|plan| plan.keyframe) {
            apply(crate::send_control::KEYFRAME_NUDGE)?;
        }
        apply(1.0)
    }

    /// Detach synchronously. A stale producer can no longer publish its frames.
    pub fn stop_camera(&mut self) -> Result<()> {
        if let Some(camera) = &self.camera {
            let sender = camera.sender();
            // Fail closed even if detaching the sender is rejected.
            if let Some(track) = sender.track() {
                track.set_enabled(false);
            }
            sender.set_track(None).map_err(|_| Error::Engine)?;
        }
        self.camera_source = None;
        self.camera_size = None;
        Ok(())
    }

    pub fn take_incoming(&mut self) -> Option<mpsc::Receiver<IncomingTrack>> {
        self.incoming.take()
    }
}

fn is_folded_mid(plan: &sdp::OfferPlan, mid: &str) -> bool {
    plan.fold_groups
        .iter()
        .any(|group| group.iter().any(|member| member == mid))
}

fn h264(codecs: Vec<RtpCodecCapability>) -> Vec<RtpCodecCapability> {
    codecs
        .into_iter()
        .filter(|codec| {
            matches!(
                codec.mime_type.to_ascii_lowercase().as_str(),
                "video/h264" | "video/rtx"
            )
        })
        .collect()
}

fn add_video(
    peer: &PeerConnection,
    direction: RtpTransceiverDirection,
    stream: Option<&str>,
    codecs: Vec<RtpCodecCapability>,
    simulcast: bool,
) -> Result<RtpTransceiver> {
    let encodings = if simulcast {
        [("1", 4.0), ("2", 2.0), ("3", 1.0)]
            .into_iter()
            .map(|(rid, scale)| RtpEncodingParameters {
                rid: rid.into(),
                scale_resolution_down_by: Some(scale),
                scalability_mode: Some("L1T1".into()),
                ..Default::default()
            })
            .collect()
    } else {
        Vec::new()
    };
    let transceiver = peer
        .add_transceiver_for_media(
            MediaType::Video,
            RtpTransceiverInit {
                direction,
                stream_ids: stream.into_iter().map(str::to_owned).collect(),
                send_encodings: encodings,
            },
        )
        .map_err(|_| Error::Engine)?;
    transceiver
        .set_codec_preferences(codecs)
        .map_err(|_| Error::Engine)?;
    Ok(transceiver)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;
    use libwebrtc::{
        audio_stream::native::NativeAudioStream, video_stream::native::NativeVideoStream,
    };
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    use tokio::time::{interval, timeout};

    #[tokio::test]
    async fn detached_camera_reports_no_track() {
        let mut engine = Engine::prepare().await.unwrap();
        assert!(engine.camera_sender().unwrap().track().is_none());
        let source = engine.start_camera(160, 120).unwrap();
        assert!(engine.camera_sender().unwrap().track().is_some());
        engine.stop_camera().unwrap();
        assert!(engine.camera_sender().unwrap().track().is_none());
        drop(source);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn engine_sends_audio_and_camera_after_a_translated_answer_and_stops_camera() {
        let mut engine = Engine::prepare().await.unwrap();
        let mut candidates = engine.take_candidates().unwrap();
        let receiver = engine
            .factory
            .create_peer_connection(RtcConfiguration::default())
            .unwrap();
        let (return_candidate, mut from_receiver) = mpsc::unbounded_channel::<IceCandidate>();
        receiver.on_ice_candidate(Some(Box::new(move |candidate| {
            let _ = return_candidate.send(candidate);
        })));
        let (remote_track, mut tracks) = mpsc::unbounded_channel();
        receiver.on_track(Some(Box::new(move |event| {
            let _ = remote_track.send(event.track);
        })));
        let offer = SessionDescription::parse(&engine.browser_offer, SdpType::Offer).unwrap();
        receiver.set_remote_description(offer).await.unwrap();
        let return_audio = NativeAudioSource::new(AudioSourceOptions::default(), 48_000, 1, 0);
        let return_track = engine
            .factory
            .create_audio_track("synthetic-return", return_audio.clone());
        receiver
            .add_track(
                MediaStreamTrack::Audio(return_track),
                &["remote-microphone"],
            )
            .unwrap();
        let answer = receiver
            .create_answer(AnswerOptions::default())
            .await
            .unwrap();
        receiver
            .set_local_description(answer.clone())
            .await
            .unwrap();
        let mut number = || rand::thread_rng().gen_range(1..=u32::MAX - 100);
        let answer = sdp::to_teams_offer(
            &answer.to_string(),
            &sdp::OfferPlan {
                screen_share_mids: vec!["11".into()],
                ..Default::default()
            },
            &mut number,
        )
        .unwrap();
        // This peer only receives video. The mixer-style translation of an
        // offer normally adds placeholder SSRC 1 to receive-only lines; an
        // answer cannot pretend every non-sending line sends that same SSRC.
        let mut synthetic_answer = sdp::parse(&answer.sdp).unwrap();
        for line in &mut synthetic_answer.media {
            if matches!(line.direction(), Some("recvonly" | "inactive")) {
                line.attributes.retain(|attribute| {
                    !matches!(
                        attribute.name.as_str(),
                        "x-ssrc-range" | "ssrc" | "ssrc-group"
                    )
                });
            }
        }
        let synthetic_answer = sdp::write(&synthetic_answer);
        engine.apply_answer(&synthetic_answer).await.unwrap();

        let local = engine.peer.0.clone();
        let remote = receiver.clone();
        let relay = tokio::spawn(async move {
            loop {
                tokio::select! {
                    Some(candidate) = candidates.recv() => { let _ = remote.add_ice_candidate(candidate).await; }
                    Some(candidate) = from_receiver.recv() => { let _ = local.add_ice_candidate(candidate).await; }
                    else => break,
                }
            }
        });
        let gate = engine.microphone_gate();
        let (mic_sender, mic_receiver) = std::sync::mpsc::sync_channel(8);
        let (speaker_sender, speaker_receiver) = std::sync::mpsc::sync_channel(8);
        let mut audio_bridge =
            crate::pcm::PcmBridge::start(gate.clone(), mic_receiver, speaker_sender);
        gate.set_enabled(true);
        let return_task = tokio::spawn(async move {
            let mut tick = interval(Duration::from_millis(10));
            let mut phase = 0usize;
            loop {
                tick.tick().await;
                let data: Vec<i16> = (0..480)
                    .map(|i| {
                        let t = (phase + i) as f32 / 48_000.0;
                        (8_000.0 * (t * 330.0 * std::f32::consts::TAU).sin()) as i16
                    })
                    .collect();
                phase += 480;
                let frame = AudioFrame {
                    data: data.into(),
                    sample_rate: 48_000,
                    num_channels: 1,
                    samples_per_channel: 480,
                };
                if return_audio.capture_frame(&frame).await.is_err() {
                    break;
                }
            }
        });
        let mut incoming = engine.take_incoming().unwrap();
        timeout(Duration::from_secs(5), async {
            loop {
                if let MediaStreamTrack::Audio(track) = incoming.recv().await.unwrap().track {
                    audio_bridge.add_remote_track(track).unwrap();
                    break;
                }
            }
        })
        .await
        .expect("incoming audio track");
        let audio_task = tokio::spawn(async move {
            let mut tick = interval(Duration::from_millis(20));
            let mut phase = 0usize;
            loop {
                tick.tick().await;
                let data = (0..960)
                    .map(|i| {
                        let t = (phase + i) as f32 / 48_000.0;
                        (8_000.0 * (t * 440.0 * std::f32::consts::TAU).sin()) as i16
                    })
                    .collect::<Vec<_>>();
                phase += 960;
                if let Err(std::sync::mpsc::TrySendError::Disconnected(_)) =
                    mic_sender.try_send(data)
                {
                    break;
                }
            }
        });
        engine
            .handle_camera_control(&serde_json::json!({"controlVideoStreaming": {
                "sequenceNumber": 1, "controlInfo": {"sourceId": 1, "fmtParamsList": [
                    {"rid":"1", "max-fs":1200, "max-fps":3000, "max-br":1000},
                    {"rid":"2", "max-fs":1200, "max-fps":3000, "max-br":1000},
                    {"rid":"3", "max-fs":1200, "max-fps":3000, "max-br":1000}
                ]}
            }}))
            .unwrap();
        let video = engine.start_camera(320, 240).unwrap();
        let video_task = tokio::spawn(async move {
            let mut ticker = interval(Duration::from_millis(33));
            let mut tick = 0u8;
            loop {
                ticker.tick().await;
                let mut buffer = I420Buffer::new(320, 240);
                let (y, u, v) = buffer.data_mut();
                y.fill(80 + tick % 80);
                u.fill(128);
                v.fill(128);
                let mut frame = VideoFrame::new(VideoRotation::VideoRotation0, buffer);
                frame.timestamp_us = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_micros() as i64;
                video.capture_frame(&frame);
                tick = tick.wrapping_add(1);
            }
        });
        let mut audio_stream = None;
        let mut video_stream = None;
        timeout(Duration::from_secs(15), async {
            while audio_stream.is_none() || video_stream.is_none() {
                match tracks.recv().await.unwrap() {
                    MediaStreamTrack::Audio(track) => {
                        audio_stream = Some(NativeAudioStream::new(track, 48_000, 1))
                    }
                    MediaStreamTrack::Video(track) if video_stream.is_none() => {
                        video_stream = Some(NativeVideoStream::new(track))
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("the negotiated tracks arrive");
        let mut audio_stream = audio_stream.unwrap();
        let mut video_stream = video_stream.unwrap();
        timeout(Duration::from_secs(20), async {
            let audio = async {
                for _ in 0..100 {
                    let frame = audio_stream.next().await.unwrap();
                    if frame.data.iter().any(|sample| sample.unsigned_abs() > 500) {
                        return;
                    }
                }
                panic!("no audible synthetic samples")
            };
            let video = async {
                for _ in 0..3 {
                    let _ = video_stream.next().await.unwrap();
                }
            };
            tokio::join!(audio, video);
        })
        .await
        .expect("audio and video are decoded");
        timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(frame) = speaker_receiver.try_recv() {
                    if frame.iter().any(|sample| sample.unsigned_abs() > 500) {
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("remote audio crosses the native mixer into the speaker channel");
        timeout(Duration::from_secs(3), async {
            loop {
                let audio = engine.audio_metrics().await.unwrap();
                let video = engine.camera_sender().unwrap().get_stats().await.unwrap().into_iter().any(|stat| {
                    matches!(stat, libwebrtc::stats::RtcStats::OutboundRtp(stream) if stream.sent.packets_sent > 0)
                });
                if audio.packets > 0 && video { break; }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.expect("aggregate audio reception and camera packet counters advance");
        assert!(gate.set_enabled(false));
        tokio::time::sleep(Duration::from_millis(400)).await;
        timeout(Duration::from_secs(2), async {
            for _ in 0..10 {
                let frame = audio_stream.next().await.unwrap();
                assert!(
                    frame.data.iter().all(|sample| sample.unsigned_abs() < 500),
                    "muted audio leaked"
                );
            }
        })
        .await
        .expect("muted stream remains live");
        assert!(gate.set_enabled(true));
        timeout(Duration::from_secs(2), async {
            loop {
                if audio_stream
                    .next()
                    .await
                    .unwrap()
                    .data
                    .iter()
                    .any(|sample| sample.unsigned_abs() > 500)
                {
                    break;
                }
            }
        })
        .await
        .expect("new speech resumes after unmute");
        let reoffer = receiver
            .create_offer(OfferOptions::default())
            .await
            .unwrap();
        // This synthetic peer's add_track sets its preferred direction to
        // sendonly. A mixer that still wants our audio offers sendrecv.
        let mut reoffer = sdp::parse(&reoffer.to_string()).unwrap();
        for line in &mut reoffer.media {
            if line.kind == "audio" {
                for attr in &mut line.attributes {
                    if attr.name == "sendonly" {
                        attr.name = "sendrecv".into();
                    }
                }
            }
        }
        let raw_reoffer = sdp::write(&reoffer);
        receiver
            .set_local_description(SessionDescription::parse(&raw_reoffer, SdpType::Offer).unwrap())
            .await
            .unwrap();
        let mut numbers = || rand::thread_rng().gen_range(1..=u32::MAX - 100);
        let signaled = sdp::to_teams_offer(
            &raw_reoffer,
            &sdp::OfferPlan {
                screen_share_mids: vec!["11".into()],
                ..Default::default()
            },
            &mut numbers,
        )
        .unwrap();
        let mut reoffer = sdp::parse(&signaled.sdp).unwrap();
        for line in &mut reoffer.media {
            if matches!(line.direction(), Some("recvonly" | "inactive")) {
                line.attributes.retain(|attribute| {
                    !matches!(
                        attribute.name.as_str(),
                        "x-ssrc-range" | "ssrc" | "ssrc-group"
                    )
                });
            }
        }
        let teams_answer = engine
            .negotiator()
            .answer_offer(&sdp::write(&reoffer))
            .await
            .expect("renegotiation answer");
        let browser_answer =
            sdp::to_browser_answer(&teams_answer, &signaled, &raw_reoffer).unwrap();
        receiver
            .set_remote_description(
                SessionDescription::parse(&browser_answer, SdpType::Answer).unwrap(),
            )
            .await
            .expect("renegotiation applied by remote");
        if timeout(Duration::from_secs(2), audio_stream.next())
            .await
            .is_err()
        {
            let sender_audio = engine
                .peer
                .0
                .transceivers()
                .into_iter()
                .next()
                .map(|line| (line.direction(), line.current_direction()));
            let receiver_audio = receiver
                .transceivers()
                .into_iter()
                .next()
                .map(|line| (line.direction(), line.current_direction()));
            panic!(
                "renegotiation audio stalled: peers {:?}/{:?}, audio {:?}/{:?}",
                engine.connection_state(),
                receiver.connection_state(),
                sender_audio,
                receiver_audio
            );
        }
        engine.stop_camera().unwrap();
        // Drop any queued frame, then require a quiet interval while the stale
        // producer keeps submitting pictures to its old source.
        timeout(Duration::from_secs(3), async {
            loop {
                if timeout(Duration::from_millis(300), video_stream.next())
                    .await
                    .is_err()
                {
                    break;
                }
            }
        })
        .await
        .expect("detached camera stops producing remote pictures");
        assert!(
            timeout(Duration::from_secs(2), audio_stream.next())
                .await
                .unwrap()
                .is_some()
        );
        assert!(!audio_bridge.failed());
        audio_task.abort();
        return_task.abort();
        video_task.abort();
        relay.abort();
        audio_bridge.stop().await;
        audio_stream.close();
        video_stream.close();
        receiver.close();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn repeated_camera_teardown_releases_threads_and_descriptors() {
        fn counts() -> (usize, usize) {
            (
                std::fs::read_dir("/proc/self/task").unwrap().count(),
                std::fs::read_dir("/proc/self/fd").unwrap().count(),
            )
        }
        async fn cycle() {
            let mut engine = Engine::prepare().await.unwrap();
            let source = engine.start_camera(160, 120).unwrap();
            engine.stop_camera().unwrap();
            drop(source);
            assert!(engine.start_camera(0, 120).is_err());
            drop(engine);
        }
        cycle().await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        let baseline = counts();
        for _ in 0..5 {
            cycle().await;
        }
        tokio::time::sleep(Duration::from_millis(700)).await;
        let after = counts();
        assert!(
            after.0 <= baseline.0 + 3,
            "threads: {baseline:?} -> {after:?}"
        );
        assert!(
            after.1 <= baseline.1 + 3,
            "descriptors: {baseline:?} -> {after:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn one_to_one_screen_share_delivers_h264_frames_after_answer() {
        let mut engine = Engine::prepare_layout(Vec::new(), 48_000, 0).await.unwrap();
        let mut candidates = engine.take_candidates().unwrap();
        let receiver = engine
            .factory
            .create_peer_connection(RtcConfiguration::default())
            .unwrap();
        let (return_candidate, mut from_receiver) = mpsc::unbounded_channel::<IceCandidate>();
        receiver.on_ice_candidate(Some(Box::new(move |candidate| {
            let _ = return_candidate.send(candidate);
        })));
        let (remote_track, mut tracks) = mpsc::unbounded_channel();
        receiver.on_track(Some(Box::new(move |event| {
            let _ = remote_track.send((event.transceiver.mid(), event.track));
        })));
        let offer = SessionDescription::parse(&engine.browser_offer, SdpType::Offer).unwrap();
        receiver.set_remote_description(offer).await.unwrap();
        let answer = receiver
            .create_answer(AnswerOptions::default())
            .await
            .unwrap();
        receiver
            .set_local_description(answer.clone())
            .await
            .unwrap();
        let mut number = || rand::thread_rng().gen_range(1..=u32::MAX - 100);
        let answer = sdp::to_teams_offer(
            &answer.to_string(),
            &sdp::OfferPlan {
                screen_share_mids: vec!["2".into()],
                ..Default::default()
            },
            &mut number,
        )
        .unwrap();
        let mut synthetic_answer = sdp::parse(&answer.sdp).unwrap();
        for line in &mut synthetic_answer.media {
            if matches!(line.direction(), Some("recvonly" | "inactive")) {
                line.attributes.retain(|attribute| {
                    !matches!(
                        attribute.name.as_str(),
                        "x-ssrc-range" | "ssrc" | "ssrc-group"
                    )
                });
            }
        }
        engine
            .apply_answer(&sdp::write(&synthetic_answer))
            .await
            .unwrap();

        let local = engine.peer.0.clone();
        let remote = receiver.clone();
        let relay = tokio::spawn(async move {
            loop {
                tokio::select! {
                    Some(c) = candidates.recv() => { let _ = remote.add_ice_candidate(c).await; }
                    Some(c) = from_receiver.recv() => { let _ = local.add_ice_candidate(c).await; }
                    else => break,
                }
            }
        });

        engine.start_share(320, 240).unwrap();
        engine.nudge_share_keyframe().unwrap();
        let mut share_stream = None;
        timeout(Duration::from_secs(10), async {
            while share_stream.is_none() {
                if let Some((mid, MediaStreamTrack::Video(track))) = tracks.recv().await {
                    if mid.as_deref() == Some("2") {
                        share_stream = Some(NativeVideoStream::new(track));
                    }
                }
            }
        })
        .await
        .expect("remote peer receives screen share track on mid 2");
        let mut share_stream = share_stream.unwrap();
        let mut decoded_bright = false;
        let mut tick = interval(Duration::from_millis(70));
        for step in 0..45u8 {
            tick.tick().await;
            let mut buffer = I420Buffer::new(320, 240);
            let (y, u, v) = buffer.data_mut();
            y.fill(140 + (step % 40));
            u.fill(128);
            v.fill(128);
            let _ = engine.push_share(buffer);
            while let Ok(Some(frame)) = timeout(Duration::from_millis(20), share_stream.next()).await {
                let i420 = frame.buffer.to_i420();
                let luma = i420.data().0;
                if luma.iter().map(|&p| u64::from(p)).sum::<u64>() > (luma.len() as u64) * 100 {
                    decoded_bright = true;
                    break;
                }
            }
            if decoded_bright {
                break;
            }
        }
        assert!(decoded_bright, "screen share frames were not decoded on remote peer");
        let sent_packets = engine
            .share_sender()
            .unwrap()
            .get_stats()
            .await
            .unwrap()
            .into_iter()
            .filter_map(|stat| match stat {
                libwebrtc::stats::RtcStats::OutboundRtp(stream) => Some(stream.sent.packets_sent),
                _ => None,
            })
            .sum::<u64>();
        assert!(sent_packets > 0, "no outbound screen share RTP packets sent");
        // Verify SSRC signaled on mid:2 matches the real outbound RTP SSRC!
        let signaled = sdp::parse(engine.signaled_offer()).unwrap();
        let share_line = signaled
            .media
            .iter()
            .find(|line| line.value("label") == Some("applicationsharing-video"))
            .expect("applicationsharing-video line in signaled offer");
        let signaled_range = share_line.value("x-ssrc-range").unwrap().to_owned();
        let outbound_ssrcs: Vec<u32> = engine
            .share_sender()
            .unwrap()
            .get_stats()
            .await
            .unwrap()
            .into_iter()
            .filter_map(|stat| match stat {
                libwebrtc::stats::RtcStats::OutboundRtp(stream) => Some(stream.stream.ssrc),
                _ => None,
            })
            .collect();
        let (range_lo, range_hi) = signaled_range.split_once('-').unwrap();
        let (range_lo, range_hi): (u32, u32) = (range_lo.parse().unwrap(), range_hi.parse().unwrap());
        assert!(
            outbound_ssrcs.iter().any(|&ssrc| (range_lo..=range_hi).contains(&ssrc)),
            "screen share outbound SSRC {outbound_ssrcs:?} outside signaled x-ssrc-range {signaled_range}"
        );
        assert_eq!(
            engine.share_sender().unwrap().parameters().degradation_preference(),
            Some(DegradationPreference::MaintainResolution),
            "screen share sender must keep MaintainResolution to prevent 360p downscaling"
        );
        engine.stop_share().unwrap();
        relay.abort();
        share_stream.close();
        receiver.close();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn prepare_answer_answers_teams_offer_and_connects_loopback_audio() {
        let mut caller = Engine::prepare_layout(Vec::new(), 48_000, 0).await.unwrap();
        let mut caller_candidates = caller.take_candidates().unwrap();

        let (mut callee, teams_answer) =
            Engine::prepare_answer(Vec::new(), 48_000, caller.signaled_offer(), false)
                .await
                .unwrap();
        let mut callee_candidates = callee.take_candidates().unwrap();

        let parsed_answer = sdp::parse(&teams_answer).unwrap();
        let audio = parsed_answer
            .media
            .iter()
            .find(|line| line.kind == "audio")
            .expect("audio line in answer");
        assert_eq!(audio.direction(), Some("sendrecv"));
        let main_video = parsed_answer
            .media
            .iter()
            .find(|line| line.value("label") == Some("main-video"))
            .expect("main-video line in answer");
        assert_eq!(main_video.direction(), Some("sendrecv"));
        let share_video = parsed_answer
            .media
            .iter()
            .find(|line| line.value("label") == Some("applicationsharing-video"))
            .expect("applicationsharing-video line in answer");
        assert_eq!(share_video.direction(), Some("sendrecv"));

        caller.apply_answer(&teams_answer).await.unwrap();

        let caller_peer = caller.peer.0.clone();
        let callee_peer = callee.peer.0.clone();
        let relay = tokio::spawn(async move {
            loop {
                tokio::select! {
                    Some(c) = caller_candidates.recv() => { let _ = callee_peer.add_ice_candidate(c).await; }
                    Some(c) = callee_candidates.recv() => { let _ = caller_peer.add_ice_candidate(c).await; }
                    else => break,
                }
            }
        });

        timeout(Duration::from_secs(10), async {
            while caller.connection_state() != PeerConnectionState::Connected
                || callee.connection_state() != PeerConnectionState::Connected
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("caller and callee both connect via Teams SDP offer/answer");

        // Simulate Teams sending a mid-call renegotiation before the callee
        // clicks Share Screen (passing keep_share = callee.share_mid()).
        let renegotiated = callee
            .negotiator()
            .answer_keeping(caller.signaled_offer(), callee.share_mid().as_deref())
            .await
            .unwrap();
        let parsed_reneg = sdp::parse(&renegotiated).unwrap();
        assert_eq!(
            parsed_reneg
                .media
                .iter()
                .find(|line| line.value("label") == Some("applicationsharing-video"))
                .and_then(|line| line.direction()),
            Some("sendrecv"),
            "non-folded share mid must stay sendrecv across renegotiations"
        );

        // Now start screen sharing on the callee and verify real outbound H.264
        // RTP packets are transmitted immediately without another SDP exchange.
        callee.start_share(320, 240).unwrap();
        callee.nudge_share_keyframe().unwrap();
        let mut tick = interval(Duration::from_millis(70));
        let mut sent_packets = 0u64;
        for step in 0..35u8 {
            tick.tick().await;
            let mut buffer = I420Buffer::new(320, 240);
            let (y, u, v) = buffer.data_mut();
            y.fill(140 + (step % 40));
            u.fill(128);
            v.fill(128);
            let _ = callee.push_share(buffer);
            sent_packets = callee
                .share_sender()
                .unwrap()
                .get_stats()
                .await
                .unwrap()
                .into_iter()
                .filter_map(|stat| match stat {
                    libwebrtc::stats::RtcStats::OutboundRtp(stream) => Some(stream.sent.packets_sent),
                    _ => None,
                })
                .sum::<u64>();
            if sent_packets > 0 {
                break;
            }
        }
        assert!(
            sent_packets > 0,
            "callee must send real H.264 screen-share RTP packets after audio-only accept + renegotiation"
        );
        callee.stop_share().unwrap();

        // Folded x-multi-stream share lines must still be answered recvonly (avoid 301000),
        // point screen_mid/share_mid to the carrier mid (not synthetic "X-0"), and report
        // share_can_send() == false until a client re-offer opens a non-folded sendrecv line.
        let folded_offer = caller.signaled_offer().replace(
            "a=label:applicationsharing-video\r\n",
            "a=label:applicationsharing-video\r\na=x-multi-stream:2 1 1 1\r\n",
        );
        let carrier_mid = sdp::parse(&folded_offer)
            .unwrap()
            .media
            .iter()
            .find(|line| line.value("label") == Some("applicationsharing-video"))
            .and_then(|line| line.mid())
            .unwrap()
            .to_owned();
        let (mut folded_callee, folded_answer) =
            Engine::prepare_answer(Vec::new(), 48_000, &folded_offer, false)
                .await
                .unwrap();
        let parsed_folded = sdp::parse(&folded_answer).unwrap();
        assert_eq!(
            parsed_folded
                .media
                .iter()
                .find(|line| line.value("label") == Some("applicationsharing-video"))
                .and_then(|line| line.direction()),
            Some("recvonly"),
            "folded x-multi-stream share line must answer recvonly"
        );
        assert_eq!(
            folded_callee.screen_mid(),
            carrier_mid,
            "screen_mid must be the Teams carrier mid, not a synthetic folded sub-mid"
        );
        assert_eq!(
            folded_callee.share_mid().as_deref(),
            Some(carrier_mid.as_str()),
            "share_mid must never expose a synthetic folded sub-mid"
        );
        assert!(
            !folded_callee.share_can_send(),
            "folded recvonly share line must require SDP re-offer before sending"
        );

        // Verify rollback leaves the callee cleanly able to retry.
        let rolled_offer = folded_callee.prepare_share_reoffer(320, 240).await.unwrap();
        let rolled_parsed = sdp::parse(&rolled_offer).unwrap();
        let rolled_share = rolled_parsed
            .media
            .iter()
            .find(|line| line.value("label") == Some("applicationsharing-video"))
            .expect("folded share line in re-offer");
        assert_eq!(rolled_share.direction(), Some("sendrecv"));
        assert!(
            rolled_share
                .value("x-multi-stream")
                .is_some_and(|v| v.starts_with("2 ") && v.ends_with(" 99")),
            "folded VBSS re-offer must use official b6 format `2 <REAL_SSRC> 99`, got {:?}",
            rolled_share.value("x-multi-stream")
        );
        assert!(!rolled_share.has("x-ssrc-range"));
        folded_callee.rollback_share_reoffer().await;
        assert!(!folded_callee.share_can_send());
        assert_eq!(folded_callee.share_mid().as_deref(), Some(carrier_mid.as_str()));

        relay.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn folded_incoming_share_reoffer_sends_real_h264_rtp_packets() {
        // Reproduce an incoming Teams call whose only applicationsharing-video
        // line arrives folded with x-multi-stream:2 (like real 1:1/group calls),
        // then verify prepare_share_reoffer promotes the EXISTING carrier mid
        // using official Teams `b6` (`a=x-multi-stream:2 <REAL_SSRC> 99`,
        // `a=sendrecv`, no `x-ssrc-range`, no duplicate share m-line) and
        // streams real H.264 RTP packets.
        let mut caller = Engine::prepare_layout(Vec::new(), 48_000, 0).await.unwrap();
        let caller_offer_with_folded_share = caller.signaled_offer().replace(
            "a=label:applicationsharing-video\r\n",
            "a=label:applicationsharing-video\r\na=x-multi-stream:2 1 1 1\r\n",
        );
        let carrier_mid = sdp::parse(&caller_offer_with_folded_share)
            .unwrap()
            .media
            .iter()
            .find(|line| line.value("label") == Some("applicationsharing-video"))
            .and_then(|line| line.mid())
            .unwrap()
            .to_owned();

        let (mut callee, teams_answer) = Engine::prepare_answer(
            Vec::new(),
            48_000,
            &caller_offer_with_folded_share,
            false,
        )
        .await
        .unwrap();
        assert_eq!(callee.screen_mid(), carrier_mid);
        assert!(!callee.share_can_send());

        // Apply the Teams answer on the caller (same m-line count, with x-multi-stream
        // stripped so caller's single non-folded transceiver accepts it).
        let caller_answer = teams_answer.replace("a=x-multi-stream:2 1 1 1\r\n", "");
        caller.apply_answer(&caller_answer).await.unwrap();

        let mut caller_candidates = caller.take_candidates().unwrap();
        let mut callee_candidates = callee.take_candidates().unwrap();
        let caller_peer = caller.negotiator();
        let callee_peer = callee.negotiator();
        let relay = tokio::spawn(async move {
            loop {
                tokio::select! {
                    Some(c) = caller_candidates.recv() => { let _ = callee_peer.add_candidate(c).await; }
                    Some(c) = callee_candidates.recv() => { let _ = caller_peer.add_candidate(c).await; }
                    else => break,
                }
            }
        });
        timeout(Duration::from_secs(10), async {
            while caller.connection_state() != PeerConnectionState::Connected
                || callee.connection_state() != PeerConnectionState::Connected
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("caller and callee connect");

        // Callee initiates a screen-share re-offer reusing the existing carrier mid.
        let teams_reoffer = callee.prepare_share_reoffer(320, 240).await.unwrap();
        let parsed_reoffer = sdp::parse(&teams_reoffer).unwrap();
        let share_lines: Vec<_> = parsed_reoffer
            .media
            .iter()
            .filter(|line| line.value("label") == Some("applicationsharing-video"))
            .collect();
        assert_eq!(
            share_lines.len(),
            1,
            "re-offer must reuse the existing folded applicationsharing-video line, not add a 2nd one"
        );
        let share_line = share_lines[0];
        assert_eq!(share_line.mid(), Some(carrier_mid.as_str()));
        assert_eq!(share_line.direction(), Some("sendrecv"));
        assert!(!share_line.has("x-ssrc-range"));
        let xms = share_line
            .value("x-multi-stream")
            .expect("folded carrier must keep x-multi-stream");
        let xms_parts: Vec<&str> = xms.split_whitespace().collect();
        assert_eq!(xms_parts.len(), 3, "b6 x-multi-stream must have 3 fields: {xms}");
        assert_eq!(xms_parts[0], "2");
        assert_eq!(xms_parts[2], "99");
        let real_ssrc: u32 = xms_parts[1].parse().expect("numeric startSsrc");
        assert_ne!(real_ssrc, 1, "startSsrc must be libwebrtc's real track SSRC, not placeholder 1");
        assert!(
            share_line
                .values("ssrc")
                .any(|v| v.starts_with(&format!("{real_ssrc} "))),
            "carrier must signal the matching real a=ssrc line"
        );
        assert_eq!(callee.share_mid().as_deref(), Some(carrier_mid.as_str()));
        assert_eq!(callee.screen_mid(), carrier_mid);

        // Remote peer answers the re-offer (as Teams MCU/peer does when accepting sendrecv on mid).
        let xms_line = format!("a=x-multi-stream:{xms}\r\n");
        let remote_reoffer_for_caller = teams_reoffer.replace(&xms_line, "");
        let remote_teams_answer = caller
            .negotiator()
            .answer_keeping(&remote_reoffer_for_caller, None)
            .await
            .unwrap();
        callee
            .apply_share_reoffer_answer(&remote_teams_answer)
            .await
            .unwrap();
        assert!(
            callee.share_can_send(),
            "after applying MediaAnswer, callee share transceiver must be send-capable"
        );
        callee.nudge_share_keyframe().unwrap();

        let mut tick = interval(Duration::from_millis(70));
        let mut sent_packets = 0u64;
        for step in 0..80u8 {
            tick.tick().await;
            let mut buffer = I420Buffer::new(320, 240);
            let (y, u, v) = buffer.data_mut();
            y.fill(100 + (step % 80));
            u.fill(128);
            v.fill(128);
            assert!(callee.push_share(buffer));
            sent_packets = callee
                .share_sender()
                .unwrap()
                .get_stats()
                .await
                .unwrap()
                .into_iter()
                .filter_map(|stat| match stat {
                    libwebrtc::stats::RtcStats::OutboundRtp(stream) => Some(stream.sent.packets_sent),
                    _ => None,
                })
                .sum::<u64>();
            if sent_packets > 0 {
                break;
            }
        }
        assert!(
            sent_packets > 0,
            "callee must send real H.264 screen-share RTP packets after folded-share re-offer"
        );

        // Stop re-offer transitions the carrier cleanly back to recvonly with 2 1 1 1.
        let stop_reoffer = callee.prepare_share_stop_reoffer().await.unwrap();
        let parsed_stop = sdp::parse(&stop_reoffer).unwrap();
        let stop_share = parsed_stop
            .media
            .iter()
            .find(|line| line.value("label") == Some("applicationsharing-video"))
            .unwrap();
        assert_eq!(stop_share.direction(), Some("recvonly"));
        assert_eq!(stop_share.value("x-multi-stream"), Some("2 1 1 1"));
        let stop_for_caller = stop_reoffer.replace("a=x-multi-stream:2 1 1 1\r\n", "");
        let stop_answer = caller
            .negotiator()
            .answer_keeping(&stop_for_caller, None)
            .await
            .unwrap();
        callee.apply_share_reoffer_answer(&stop_answer).await.unwrap();
        assert!(!callee.share_can_send());

        relay.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn camera_thumbnail_vdclc_does_not_downscale_active_screen_share() {
        let mut engine = Engine::prepare_layout(Vec::new(), 48_000, 0).await.unwrap();
        {
            let mut ids = engine.source_ids.lock().unwrap();
            ids.camera = Some(101);
            ids.share = Some(202);
        }
        let _cam = engine.start_camera(1280, 720).unwrap();
        engine.start_share(1920, 1200).unwrap();

        // Simulate peer opening Chat and shrinking our camera PiP to ~304x190
        // (max-fs=230 on camera sourceId=101). Screen share MUST stay full-res!
        let camera_pip = serde_json::json!({
            "controlVideoStreaming": {
                "sequenceNumber": 1,
                "controlInfo": [{
                    "sourceId": 101,
                    "fmtParams": "max-fs=230;max-fps=1500;max-br=200"
                }]
            }
        });
        engine.handle_camera_control(&camera_pip).unwrap();

        let share_scale = engine
            .share_sender()
            .unwrap()
            .parameters()
            .encodings
            .first()
            .and_then(|e| e.scale_resolution_down_by)
            .unwrap_or(1.0);
        assert!(
            (share_scale - 1.0).abs() < 0.01,
            "camera thumbnail VDCLC must never downscale screen share (got scale={share_scale})"
        );

        let cam_scale = engine
            .camera_sender()
            .unwrap()
            .parameters()
            .encodings
            .first()
            .and_then(|e| e.scale_resolution_down_by)
            .unwrap_or(1.0);
        assert!(
            cam_scale > 3.0,
            "camera thumbnail VDCLC must still downscale camera (got scale={cam_scale})"
        );

        // Now send a real screen-share VDCLC on sourceId=202 (max-fs=8160 -> ~1.06x).
        let share_hd = serde_json::json!({
            "controlVideoStreaming": {
                "sequenceNumber": 2,
                "controlInfo": [{
                    "sourceId": 202,
                    "fmtParams": "max-fs=8160;max-fps=1500;max-br=2500"
                }]
            }
        });
        engine.handle_camera_control(&share_hd).unwrap();
        let share_scale_after = engine
            .share_sender()
            .unwrap()
            .parameters()
            .encodings
            .first()
            .and_then(|e| e.scale_resolution_down_by)
            .unwrap_or(1.0);
        assert!(
            share_scale_after > 1.0 && share_scale_after < 1.15,
            "screen-share VDCLC on sourceId=202 should apply mild 1080p fit (~1.06x), got {share_scale_after}"
        );

        engine.stop_share().unwrap();
        engine.stop_camera().unwrap();
    }
}
