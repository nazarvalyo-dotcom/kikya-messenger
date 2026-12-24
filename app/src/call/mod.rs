//! Real calls: Supabase signaling, WebRTC transport, Opus/VP8 media, device selection.
pub mod audio;
pub mod permission;
pub mod video;

use crate::{worker::Cmd, MainWindow};
use async_trait::async_trait;
use bytes::Bytes;
use cpal::Stream as AudioStream;
use rtc::{
    media::Sample,
    media_stream::MediaStreamTrack,
    peer_connection::configuration::media_engine::{MIME_TYPE_OPUS, MIME_TYPE_VP8},
    rtp_transceiver::{
        rtp_sender::{RTCRtpCodec, RTCRtpCodecParameters, RTCRtpCodingParameters, RTCRtpEncodingParameters, RtpCodecKind},
        SSRC,
    },
};
use serde_json::{json, Value};
use slint::Weak;
use std::{
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{sync_channel, Receiver, Sender, SyncSender, TryRecvError, TrySendError},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use video::{SharedFrame, VideoSource};
use webrtc::{
    media_stream::{
        track_local::{static_sample::TrackLocalStaticSample, TrackLocal},
        track_remote::{TrackRemote, TrackRemoteEvent},
        Track,
    },
    peer_connection::{
        register_default_interceptors, MediaEngine, PeerConnection, PeerConnectionBuilder,
        PeerConnectionEventHandler, RTCConfigurationBuilder, RTCIceCandidateInit, RTCIceServer,
        RTCPeerConnectionIceEvent, RTCPeerConnectionState, RTCSdpType, RTCSessionDescription,
        Registry,
    },
    rtp_transceiver::RtpSender,
};

const OPUS_PT: u8 = 120;
const VP8_PT: u8 = 96;

/// Live input packets (mic PCM/Opus frames or video frames); swapped when the device changes mid-call.
type PacketSlot = Arc<Mutex<Option<Receiver<Vec<u8>>>>>;
/// Live speaker queue; swapped when the output device changes mid-call.
type SpeakerSlot = Arc<Mutex<Option<SyncSender<Vec<u8>>>>>;

#[derive(Clone, Debug)]
pub enum Event {
    Signal { to: String, call_id: String, kind: String, payload: Value },
    Status(String),
    Incoming { from: String, call_id: String },
    Ended,
    Error(String),
}

enum AsyncCmd {
    Start {
        call_id: String, peer: String, offerer: bool,
        audio_rx: PacketSlot, video_rx: PacketSlot,
        speaker_tx: SpeakerSlot, remote_frame: SharedFrame,
    },
    Sdp { sdp_type: RTCSdpType, sdp: String },
    Ice(RTCIceCandidateInit),
    Stop,
}

enum AsyncEvent {
    Ice(RTCIceCandidateInit),
    Track(Arc<dyn TrackRemote>),
}

struct Handler {
    events: UnboundedSender<AsyncEvent>,
    outgoing: Arc<Mutex<Sender<Cmd>>>,
}

#[async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_candidate(&self, event: RTCPeerConnectionIceEvent) {
        if let Ok(init) = event.candidate.to_json() {
            let _ = self.events.send(AsyncEvent::Ice(init));
        }
    }

    async fn on_track(&self, track: Arc<dyn TrackRemote>) {
        let _ = self.events.send(AsyncEvent::Track(track));
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        let event = match state {
            RTCPeerConnectionState::Connected => Event::Status("Connected".to_owned()),
            RTCPeerConnectionState::Failed => Event::Status("Connection failed".to_owned()),
            RTCPeerConnectionState::Disconnected => Event::Status("Disconnected".to_owned()),
            // Closing is always initiated by our own hangup/stop path, which resets the UI itself.
            RTCPeerConnectionState::Closed => return,
            _ => Event::Status("Connecting…".to_owned()),
        };
        let _ = self.outgoing.lock().unwrap_or_else(|e| e.into_inner())
            .send(Cmd::CallEvent(event));
    }
}

pub struct Manager {
    ui: Weak<MainWindow>,
    outgoing: Arc<Mutex<Sender<Cmd>>>,
    _rt: tokio::runtime::Runtime,
    async_tx: UnboundedSender<AsyncCmd>,
    mics: Vec<String>,
    speakers: Vec<String>,
    sources: Vec<(String, VideoSource)>,
    mic: Option<String>,
    speaker: Option<String>,
    source: VideoSource,
    stop: Arc<AtomicBool>,
    video_stop: Arc<AtomicBool>,
    mic_gen: Arc<AtomicU64>,
    audio_stream: Option<AudioStream>,
    speaker_stream: Option<AudioStream>,
    audio_rx: PacketSlot,
    speaker_tx: SpeakerSlot,
    video_rx: PacketSlot,
    call_id: String,
    peer: String,
    active: bool,
    pub local_frame: SharedFrame,
    pub remote_frame: SharedFrame,
}

impl Manager {
    pub fn new(ui: Weak<MainWindow>, outgoing: Sender<Cmd>) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime");
        let (async_tx, async_rx) = unbounded_channel();
        let out = Arc::new(Mutex::new(outgoing));
        let pump_out = out.clone();
        rt.spawn(async move {
            pump_async(async_rx, pump_out).await;
        });
        Self {
            ui, outgoing: out, _rt: rt, async_tx,
            mics: Vec::new(), speakers: Vec::new(), sources: Vec::new(),
            mic: None, speaker: None, source: VideoSource::None,
            stop: Arc::new(AtomicBool::new(false)),
            video_stop: Arc::new(AtomicBool::new(false)),
            mic_gen: Arc::new(AtomicU64::new(0)),
            audio_stream: None, speaker_stream: None,
            audio_rx: Arc::new(Mutex::new(None)),
            speaker_tx: Arc::new(Mutex::new(None)),
            video_rx: Arc::new(Mutex::new(None)),
            call_id: String::new(), peer: String::new(), active: false,
            local_frame: SharedFrame::default(), remote_frame: SharedFrame::default(),
        }
    }

    pub fn ui(&self) -> &Weak<MainWindow> {
        &self.ui
    }

    pub fn refresh(&mut self) {
        self.mics = audio::list_inputs();
        self.speakers = audio::list_outputs();
        self.sources = video::list_sources();
        if !self.sources.iter().any(|(_, s)| s == &self.source) {
            self.source = VideoSource::None;
        }
        let ui = self.ui.clone();
        let mics = self.mics.clone();
        let speakers = self.speakers.clone();
        let labels: Vec<String> = self.sources.iter().map(|(n, _)| n.clone()).collect();
        let _ = ui.upgrade_in_event_loop(move |ui| {
            ui.set_microphones(model(mics));
            ui.set_speakers(model(speakers));
            ui.set_video_sources(model(labels));
        });
    }

    pub fn mic_at(&self, i: i32) -> Option<String> {
        self.mics.get(i.max(0) as usize).cloned()
    }

    pub fn speaker_at(&self, i: i32) -> Option<String> {
        self.speakers.get(i.max(0) as usize).cloned()
    }

    pub fn select_mic(&mut self, name: String) {
        self.mic = if self.mics.contains(&name) { Some(name) } else { None };
        if self.active {
            let _ = self.start_mic();
        }
    }

    /// Starts capture on the selected microphone. On failure it surfaces a note, asks for the
    /// Android runtime permission when needed and retries in the background while the call lasts.
    fn start_mic(&mut self) -> Result<(), String> {
        let generation = self.mic_gen.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        self.audio_stream = None;
        let (tx, rx) = sync_channel(16);
        // Keep a receiver in the slot even on failure so the media writer waits for the retry.
        *lock(&self.audio_rx) = Some(rx);
        match audio::capture(self.mic.clone(), tx, self.stop.clone()) {
            Ok(stream) => {
                self.audio_stream = Some(stream);
                self.set_note("");
                Ok(())
            }
            Err(e) => {
                self.set_note(&format!("Microphone: {e}"));
                permission::request_mic_permission();
                let mic = self.mic.clone();
                let stop = self.stop.clone();
                let slot = self.audio_rx.clone();
                let ui = self.ui.clone();
                let gen = self.mic_gen.clone();
                thread::spawn(move || {
                    while !stop.load(Ordering::Relaxed) && gen.load(Ordering::Relaxed) == generation {
                        if !permission::mic_permission_granted() {
                            thread::sleep(Duration::from_millis(500));
                            continue;
                        }
                        let (tx, rx) = sync_channel(16);
                        match audio::capture(mic.clone(), tx, stop.clone()) {
                            Ok(stream) => {
                                if gen.load(Ordering::Relaxed) != generation || stop.load(Ordering::Relaxed) {
                                    return;
                                }
                                *lock(&slot) = Some(rx);
                                let _ = ui.upgrade_in_event_loop(|ui| ui.set_call_note("".into()));
                                while !stop.load(Ordering::Relaxed) && gen.load(Ordering::Relaxed) == generation {
                                    thread::sleep(Duration::from_millis(120));
                                }
                                drop(stream);
                                return;
                            }
                            Err(e) => {
                                let note = format!("Microphone: {e}");
                                let _ = ui.upgrade_in_event_loop(move |ui| ui.set_call_note(note.into()));
                                thread::sleep(Duration::from_millis(1200));
                            }
                        }
                    }
                });
                Err(e)
            }
        }
    }

    pub fn select_speaker(&mut self, name: String) {
        self.speaker = if self.speakers.contains(&name) { Some(name) } else { None };
        if self.active {
            let (tx, rx) = sync_channel(16);
            *lock(&self.speaker_tx) = Some(tx);
            match audio::playback(self.speaker.clone(), rx, self.stop.clone()) {
                Ok(s) => self.speaker_stream = Some(s),
                Err(e) => self.status(&format!("Speaker: {e}")),
            }
        }
    }

    pub fn select_source(&mut self, index: i32) {
        if let Some((_, src)) = self.sources.get(index.max(0) as usize) {
            self.source = src.clone();
            let (tx, rx) = sync_channel(2);
            *lock(&self.video_rx) = Some(rx);
            self.start_video_capture(tx);
        }
    }

    pub fn invite(&mut self, to: String, call_id: String, with_video: bool) {
        if self.active || !self.call_id.is_empty() {
            return;
        }
        self.call_id = call_id.clone();
        self.peer = to.clone();
        if with_video && self.source == VideoSource::None {
            if let Some((idx, (_, src))) = self.sources.iter().enumerate()
                .find(|(_, (n, _))| n.starts_with("Camera:")) {
                self.source = src.clone();
                let index = idx as i32;
                let ui = self.ui.clone();
                let _ = ui.upgrade_in_event_loop(move |ui| ui.set_source_index(index));
            }
        }
        self.prepare_media();
        let _ = self.outgoing.lock().unwrap_or_else(|e| e.into_inner())
            .send(Cmd::CallEvent(Event::Signal {
                to, call_id, kind: "invite".into(), payload: json!({"video": with_video}),
            }));
        self.status("Calling…");
    }

    pub fn accept(&mut self, from: String, call_id: String) {
        if self.active {
            return;
        }
        self.prepare_media();
        let _ = self.outgoing.lock().unwrap_or_else(|e| e.into_inner())
            .send(Cmd::CallEvent(Event::Signal {
                to: from.clone(), call_id: call_id.clone(), kind: "accept".into(), payload: json!({}),
            }));
        self.start_peer(&call_id, from, false);
    }

    pub fn decline(&mut self, from: String, call_id: String) {
        let _ = self.outgoing.lock().unwrap_or_else(|e| e.into_inner())
            .send(Cmd::CallEvent(Event::Signal {
                to: from, call_id, kind: "reject".into(), payload: json!({}),
            }));
        self.status("");
    }

    /// Handles a Supabase signal; returns true when the call state changed.
    pub fn handle(&mut self, signal: &kikya_core::Signal) -> bool {
        if signal.call_id != self.call_id && !["invite", "reject"].contains(&signal.kind.as_str()) {
            return false;
        }
        let kind = signal.kind.as_str();
        match kind {
            "invite" => {
                if self.active || !self.call_id.is_empty() {
                    let _ = self.outgoing.lock().unwrap_or_else(|e| e.into_inner())
                        .send(Cmd::CallEvent(Event::Signal {
                            to: signal.from_user.clone(), call_id: signal.call_id.clone(),
                            kind: "reject".into(), payload: json!({}),
                        }));
                    return false;
                }
                let _ = self.outgoing.lock().unwrap_or_else(|e| e.into_inner())
                    .send(Cmd::CallEvent(Event::Incoming {
                        from: signal.from_user.clone(), call_id: signal.call_id.clone(),
                    }));
                true
            }
            "accept" => {
                self.start_peer(&signal.call_id, signal.from_user.clone(), true);
                true
            }
            "reject" | "hangup" => {
                if signal.call_id != self.call_id {
                    return false;
                }
                self.stop_media();
                self.call_id.clear();
                self.peer.clear();
                self.status("");
                true
            }
            "sdp" => {
                let Ok(sdp_type) = sdp_kind(signal.payload["type"].as_str().unwrap_or_default()) else {
                    return false;
                };
                let Some(sdp) = signal.payload["sdp"].as_str() else { return false };
                if sdp_type == RTCSdpType::Offer && !self.active {
                    self.start_peer(&signal.call_id, signal.from_user.clone(), false);
                }
                let _ = self.async_tx.send(AsyncCmd::Sdp { sdp_type, sdp: sdp.to_owned() });
                true
            }
            "ice" => {
                if let Ok(init) = serde_json::from_value::<RTCIceCandidateInit>(signal.payload.clone()) {
                    let _ = self.async_tx.send(AsyncCmd::Ice(init));
                }
                true
            }
            _ => false,
        }
    }

    pub fn hangup(&mut self) {
        if !self.call_id.is_empty() {
            let _ = self.outgoing.lock().unwrap_or_else(|e| e.into_inner())
                .send(Cmd::CallEvent(Event::Signal {
                    to: self.peer.clone(), call_id: self.call_id.clone(),
                    kind: "hangup".into(), payload: json!({}),
                }));
        }
        self.stop_media();
        self.call_id.clear();
        self.peer.clear();
        self.status("");
    }

    fn status(&self, text: &str) {
        let value = text.to_owned();
        let ui = self.ui.clone();
        let _ = ui.upgrade_in_event_loop(move |ui| ui.set_call_status(value.into()));
    }

    fn set_note(&self, text: &str) {
        let value = text.to_owned();
        let ui = self.ui.clone();
        let _ = ui.upgrade_in_event_loop(move |ui| ui.set_call_note(value.into()));
    }

    fn prepare_media(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.stop = Arc::new(AtomicBool::new(false));
        self.video_stop.store(true, Ordering::Relaxed);
        self.video_stop = Arc::new(AtomicBool::new(false));
        self.audio_stream = None;
        self.speaker_stream = None;
        self.set_note("");

        let _ = self.start_mic();

        let (spk_tx, spk_rx) = sync_channel(16);
        *lock(&self.speaker_tx) = Some(spk_tx);
        match audio::playback(self.speaker.clone(), spk_rx, self.stop.clone()) {
            Ok(s) => self.speaker_stream = Some(s),
            Err(e) => {
                eprintln!("speaker: {e}");
                self.set_note(&format!("Speaker: {e}"));
            }
        }
        let (vid_tx, vid_rx) = sync_channel(2);
        *lock(&self.video_rx) = Some(vid_rx);
        self.start_video_capture(vid_tx);
    }

    fn start_video_capture(&mut self, tx: SyncSender<Vec<u8>>) {
        self.video_stop.store(true, Ordering::Relaxed);
        let stop = Arc::new(AtomicBool::new(false));
        self.video_stop = stop.clone();
        if self.source == VideoSource::None {
            self.local_frame.publish(0, 0, Vec::new());
            return;
        }
        let source = self.source.clone();
        let local = self.local_frame.clone();
        thread::spawn(move || {
            let mut grabber: Option<video::Grabber> = None;
            let mut reopen_at = Instant::now();
            let mut enc = video::encoder();
            let mut tick = Instant::now();
            while !stop.load(Ordering::Relaxed) {
                if grabber.is_none() && Instant::now() >= reopen_at {
                    grabber = video::open(&source);
                    reopen_at = Instant::now() + Duration::from_secs(2);
                }
                if let Some(g) = grabber.as_mut() {
                    if let Some(img) = g.grab() {
                        let (w, h, rgba) = video::preview_rgba(&img);
                        local.publish(w, h, rgba);
                        if let Some(enc) = enc.as_mut() {
                            let i420 = video::rgba_to_i420(&img);
                            if let Some(frame) = video::encode(&i420, enc, false) {
                                if let Err(TrySendError::Disconnected(_)) = tx.try_send(frame) {
                                    break;
                                }
                            }
                        }
                    } else {
                        grabber = None;
                    }
                }
                let wait = Duration::from_millis(1000 / video::FPS as u64)
                    .saturating_sub(tick.elapsed());
                thread::sleep(wait);
                tick = Instant::now();
            }
        });
    }

    fn media_ready(&self) -> bool {
        lock(&self.audio_rx).is_some()
    }

    fn start_peer(&mut self, call_id: &str, peer: String, offerer: bool) {
        if self.active {
            return;
        }
        self.call_id = call_id.to_owned();
        self.peer = peer.clone();
        if !self.media_ready() {
            self.prepare_media();
        }
        self.active = true;
        let _ = self.async_tx.send(AsyncCmd::Start {
            call_id: call_id.to_owned(), peer, offerer,
            audio_rx: self.audio_rx.clone(),
            video_rx: self.video_rx.clone(),
            speaker_tx: self.speaker_tx.clone(),
            remote_frame: self.remote_frame.clone(),
        });
        self.status("Connecting…");
    }

    fn stop_media(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.stop = Arc::new(AtomicBool::new(false));
        self.video_stop.store(true, Ordering::Relaxed);
        self.video_stop = Arc::new(AtomicBool::new(false));
        self.active = false;
        self.mic_gen.fetch_add(1, Ordering::Relaxed);
        let _ = self.async_tx.send(AsyncCmd::Stop);
        self.audio_stream = None;
        self.speaker_stream = None;
        *lock(&self.audio_rx) = None;
        *lock(&self.speaker_tx) = None;
        *lock(&self.video_rx) = None;
        self.set_note("");
        self.source = VideoSource::None;
        let ui = self.ui.clone();
        let _ = ui.upgrade_in_event_loop(move |ui| {
            ui.set_source_index(0);
            ui.set_has_local_preview(false);
            ui.set_has_remote_video(false);
            ui.set_local_video(slint::Image::default());
            ui.set_remote_video(slint::Image::default());
        });
        self.local_frame.publish(0, 0, Vec::new());
        self.remote_frame.publish(0, 0, Vec::new());
    }
}

fn lock<T>(slot: &Arc<Mutex<T>>) -> std::sync::MutexGuard<'_, T> {
    slot.lock().unwrap_or_else(|e| e.into_inner())
}

fn model(items: Vec<String>) -> slint::ModelRc<slint::SharedString> {
    slint::ModelRc::new(slint::VecModel::from(
        items.into_iter().map(slint::SharedString::from).collect::<Vec<_>>(),
    ))
}

fn sdp_kind(name: &str) -> Result<RTCSdpType, ()> {
    match name {
        "offer" => Ok(RTCSdpType::Offer),
        "answer" => Ok(RTCSdpType::Answer),
        _ => Err(()),
    }
}

fn ssrc() -> SSRC {
    let t = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos() as u32;
    t ^ (std::process::id() << 16) ^ 0x5a3c91e7
}

fn codecs() -> (RTCRtpCodecParameters, RTCRtpCodecParameters) {
    let audio = RTCRtpCodecParameters {
        rtp_codec: RTCRtpCodec {
            mime_type: MIME_TYPE_OPUS.to_owned(),
            clock_rate: 48_000, channels: 1,
            sdp_fmtp_line: String::new(), rtcp_feedback: vec![],
        },
        payload_type: OPUS_PT, ..Default::default()
    };
    let video = RTCRtpCodecParameters {
        rtp_codec: RTCRtpCodec {
            mime_type: MIME_TYPE_VP8.to_owned(),
            clock_rate: 90_000, channels: 0,
            sdp_fmtp_line: String::new(), rtcp_feedback: vec![],
        },
        payload_type: VP8_PT, ..Default::default()
    };
    (audio, video)
}

fn local_track(kind: RtpCodecKind, codec: RTCRtpCodec, ssrc: SSRC) -> Result<Arc<TrackLocalStaticSample>, String> {
    TrackLocalStaticSample::new(
        Instant::now(),
        MediaStreamTrack::new(
            "kikya-stream".to_owned(), format!("kikya-{kind:?}"), "kikya".to_owned(),
            kind,
            vec![RTCRtpEncodingParameters {
                rtp_coding_parameters: RTCRtpCodingParameters { ssrc: Some(ssrc), ..Default::default() },
                codec,
                ..Default::default()
            }],
        ),
    ).map(Arc::new).map_err(|e| e.to_string())
}

async fn media_writer(
    track: Arc<TrackLocalStaticSample>, sender: Arc<dyn RtpSender>,
    rx: PacketSlot, duration: Duration,
) {
    let pt = sender.get_parameters().await
        .ok().and_then(|p| p.rtp_parameters.codecs.first().map(|c| c.payload_type))
        .unwrap_or(OPUS_PT);
    let ssrc = *track.ssrcs().await.first().unwrap_or(&0);
    loop {
        let next = {
            let mut guard = lock(&rx);
            match guard.as_mut() {
                Some(recv) => match recv.try_recv() {
                    Ok(data) => Some(data),
                    Err(TryRecvError::Empty) => None,
                    // Device or permission went away: wait for a working capture to replace it.
                    Err(TryRecvError::Disconnected) => None,
                },
                None => return,
            }
        };
        match next {
            Some(data) => {
                let sample = Sample { data: Bytes::from(data), duration, ..Sample::new(Instant::now()) };
                if track.sample_writer(ssrc, pt).write_sample(&sample).await.is_err() {
                    break;
                }
            }
            None => tokio::time::sleep(Duration::from_millis(4)).await,
        }
    }
}

async fn media_receiver(track: Arc<dyn TrackRemote>, speaker_tx: SpeakerSlot, remote_frame: SharedFrame) {
    let kind = track.kind().await;
    let mut vp8 = video::Vp8Assembler::default();
    let mut vp8_dec = vp8_decoder::Decoder::new();

    while let Some(ev) = track.poll().await {
        if let TrackRemoteEvent::OnRtpPacket(pkt) = ev {
            match kind {
                RtpCodecKind::Audio => {
                    // Opus payload is forwarded as-is; the speaker callback decodes and buffers it.
                    let mut guard = lock(&speaker_tx);
                    if let Some(tx) = guard.as_mut() {
                        if let Err(TrySendError::Disconnected(_)) = tx.try_send(pkt.payload.to_vec()) {
                            *guard = None;
                        }
                    }
                }
                RtpCodecKind::Video => {
                    if let Some(frame) = vp8.push(pkt.header.timestamp, pkt.header.marker, &pkt.payload) {
                        if let Ok(Some(pic)) = vp8_dec.decode(&frame) {
                            let (w, h, rgba) = video::i420_to_rgba(&pic);
                            remote_frame.publish(w, h, rgba);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

async fn pump_async(mut rx: UnboundedReceiver<AsyncCmd>, out: Arc<Mutex<Sender<Cmd>>>) {
    let mut pc: Option<Arc<dyn PeerConnection>> = None;
    let mut call_id = String::new();
    let mut peer = String::new();
    let mut speaker_tx: Option<SpeakerSlot> = None;
    let mut remote_frame = SharedFrame::default();
    let (ev_tx, mut ev_rx) = unbounded_channel();

    loop {
        tokio::select! {
            cmd = rx.recv() => {
                let Some(cmd) = cmd else { break };
                match cmd {
                    AsyncCmd::Start { call_id: cid, peer: who, offerer, audio_rx, video_rx, speaker_tx: spk, remote_frame: frame } => {
                        if let Some(old) = pc.take() {
                            tokio::spawn(async move { let _ = old.close().await; });
                        }
                        call_id = cid;
                        peer = who;
                        speaker_tx = Some(spk.clone());
                        remote_frame = frame.clone();
                        if let Err(e) = create_peer(
                            &call_id, &peer, offerer, audio_rx, video_rx, spk, frame,
                            ev_tx.clone(), out.clone(), &mut pc,
                        ).await {
                            let _ = out.lock().unwrap_or_else(|e| e.into_inner())
                                .send(Cmd::CallEvent(Event::Error(e)));
                        }
                    }
                    AsyncCmd::Sdp { sdp_type, sdp } => {
                        let Some(pc) = pc.as_ref() else { continue };
                        let desc = match sdp_type {
                            RTCSdpType::Offer => RTCSessionDescription::offer(sdp),
                            _ => RTCSessionDescription::answer(sdp),
                        };
                        let Ok(desc) = desc else { continue };
                        if pc.set_remote_description(desc).await.is_err() { continue; }
                        if sdp_type == RTCSdpType::Offer {
                            match pc.create_answer(None).await {
                                Ok(answer) => {
                                    let sdp = answer.sdp.clone();
                                    if pc.set_local_description(answer).await.is_ok() {
                                        let _ = out.lock().unwrap_or_else(|e| e.into_inner())
                                            .send(Cmd::CallEvent(Event::Signal {
                                                to: peer.clone(), call_id: call_id.clone(),
                                                kind: "sdp".into(),
                                                payload: json!({"type": "answer", "sdp": sdp}),
                                            }));
                                    }
                                }
                                Err(e) => eprintln!("create answer: {e}"),
                            }
                        }
                    }
                    AsyncCmd::Ice(init) => {
                        if let Some(pc) = pc.as_ref() {
                            let _ = pc.add_ice_candidate(init).await;
                        }
                    }
                    AsyncCmd::Stop => {
                        if let Some(pc) = pc.take() {
                            tokio::spawn(async move { let _ = pc.close().await; });
                        }
                        speaker_tx = None;
                    }
                }
            }
            ev = ev_rx.recv() => {
                match ev {
                    Some(AsyncEvent::Ice(init)) => {
                        if let Ok(payload) = serde_json::to_value(init) {
                            let _ = out.lock().unwrap_or_else(|e| e.into_inner())
                                .send(Cmd::CallEvent(Event::Signal {
                                    to: peer.clone(), call_id: call_id.clone(),
                                    kind: "ice".into(), payload,
                                }));
                        }
                    }
                    Some(AsyncEvent::Track(track)) => {
                        if let Some(slot) = speaker_tx.clone() {
                            tokio::spawn(media_receiver(track, slot, remote_frame.clone()));
                        }
                    }
                    None => {}
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn create_peer(
    call_id: &str, peer: &str, offerer: bool,
    audio_rx: PacketSlot, video_rx: PacketSlot,
    speaker_tx: SpeakerSlot, remote_frame: SharedFrame,
    ev_tx: UnboundedSender<AsyncEvent>, out: Arc<Mutex<Sender<Cmd>>>,
    slot: &mut Option<Arc<dyn PeerConnection>>,
) -> Result<(), String> {
    let _ = (speaker_tx, remote_frame);
    let (audio_codec, video_codec) = codecs();
    let mut engine = MediaEngine::default();
    engine.register_codec(audio_codec.clone(), RtpCodecKind::Audio).map_err(|e| e.to_string())?;
    engine.register_codec(video_codec.clone(), RtpCodecKind::Video).map_err(|e| e.to_string())?;
    let registry = register_default_interceptors(Registry::new(), &mut engine).map_err(|e| e.to_string())?;
    let config = RTCConfigurationBuilder::new()
        .with_ice_servers(vec![RTCIceServer {
            urls: vec!["stun:stun.l.google.com:19302".to_owned()],
            ..Default::default()
        }])
        .build();
    let handler = Arc::new(Handler { events: ev_tx, outgoing: out.clone() });
    let pc_impl = PeerConnectionBuilder::new()
        .with_configuration(config)
        .with_media_engine(engine)
        .with_interceptor_registry(registry)
        .with_handler(handler)
        .with_udp_addrs(vec!["0.0.0.0:0"])
        .build()
        .await
        .map_err(|e| format!("WebRTC init: {e}"))?;
    let pc: Arc<dyn PeerConnection> = Arc::new(pc_impl);

    let audio_track = local_track(RtpCodecKind::Audio, audio_codec.rtp_codec, ssrc())?;
    let video_track = local_track(RtpCodecKind::Video, video_codec.rtp_codec, ssrc())?;
    let audio_sender = pc.add_track(audio_track.clone() as Arc<dyn TrackLocal>).await.map_err(|e| e.to_string())?;
    let video_sender = pc.add_track(video_track.clone() as Arc<dyn TrackLocal>).await.map_err(|e| e.to_string())?;

    if offerer {
        let offer = pc.create_offer(None).await.map_err(|e| e.to_string())?;
        let sdp = offer.sdp.clone();
        pc.set_local_description(offer).await.map_err(|e| e.to_string())?;
        let _ = out.lock().unwrap_or_else(|e| e.into_inner())
            .send(Cmd::CallEvent(Event::Signal {
                to: peer.to_owned(), call_id: call_id.to_owned(),
                kind: "sdp".into(), payload: json!({"type": "offer", "sdp": sdp}),
            }));
    }

    tokio::spawn(media_writer(audio_track, audio_sender, audio_rx, Duration::from_millis(20)));
    tokio::spawn(media_writer(video_track, video_sender, video_rx, Duration::from_millis(50)));
    *slot = Some(pc);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    fn route(from: Receiver<Cmd>, to: UnboundedSender<AsyncCmd>) {
        while let Ok(cmd) = from.recv() {
            if let Cmd::CallEvent(Event::Signal { kind, payload, .. }) = cmd {
                let out = match kind.as_str() {
                    "sdp" => sdp_kind(payload["type"].as_str().unwrap_or_default()).ok().and_then(|sdp_type| {
                        payload["sdp"].as_str().map(|sdp| AsyncCmd::Sdp { sdp_type, sdp: sdp.to_owned() })
                    }),
                    "ice" => serde_json::from_value(payload).ok().map(AsyncCmd::Ice),
                    _ => None,
                };
                if let Some(out) = out {
                    let _ = to.send(out);
                }
            }
        }
    }

    /// Two real PeerConnections negotiate over in-memory signaling and carry Opus + VP8 media.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn loopback_call_carries_audio_and_video() {
        let (tx_a, rx_a) = unbounded_channel::<AsyncCmd>();
        let (tx_b, rx_b) = unbounded_channel::<AsyncCmd>();
        let (cmd_tx_a, cmd_rx_a) = channel::<Cmd>();
        let (cmd_tx_b, cmd_rx_b) = channel::<Cmd>();
        tokio::spawn(pump_async(rx_a, Arc::new(Mutex::new(cmd_tx_a))));
        tokio::spawn(pump_async(rx_b, Arc::new(Mutex::new(cmd_tx_b))));
        let to_b = tx_b.clone();
        std::thread::spawn(move || route(cmd_rx_a, to_b));
        let to_a = tx_a.clone();
        std::thread::spawn(move || route(cmd_rx_b, to_a));

        let (a_audio_tx, a_audio_rx) = sync_channel::<Vec<u8>>(16);
        let (a_video_tx, a_video_rx) = sync_channel::<Vec<u8>>(4);
        let (a_spk_tx, _a_spk_rx) = sync_channel::<Vec<u8>>(16);
        let (b_audio_tx, b_audio_rx) = sync_channel::<Vec<u8>>(16);
        let (b_video_tx, b_video_rx) = sync_channel::<Vec<u8>>(4);
        let (b_spk_tx, b_spk_rx) = sync_channel::<Vec<u8>>(64);
        let _keep_b = (b_audio_tx, b_video_tx);
        let b_frame = SharedFrame::default();
        let call = "11111111-2222-4333-a444-555555555555".to_owned();

        tx_a.send(AsyncCmd::Start {
            call_id: call.clone(), peer: "b".into(), offerer: true,
            audio_rx: Arc::new(Mutex::new(Some(a_audio_rx))),
            video_rx: Arc::new(Mutex::new(Some(a_video_rx))),
            speaker_tx: Arc::new(Mutex::new(Some(a_spk_tx))),
            remote_frame: SharedFrame::default(),
        }).unwrap();
        tx_b.send(AsyncCmd::Start {
            call_id: call, peer: "a".into(), offerer: false,
            audio_rx: Arc::new(Mutex::new(Some(b_audio_rx))),
            video_rx: Arc::new(Mutex::new(Some(b_video_rx))),
            speaker_tx: Arc::new(Mutex::new(Some(b_spk_tx))),
            remote_frame: b_frame.clone(),
        }).unwrap();

        let audio_feed = std::thread::spawn(move || {
            let mut enc = rusty_opus::OpusEncoder::new(48_000, 1, rusty_opus::Application::Voip).unwrap();
            let pcm = vec![0.01f32; 960];
            let mut pkt = [0u8; 400];
            for _ in 0..150 {
                if let Ok(len) = enc.encode(&pcm, 960, &mut pkt) {
                    let _ = a_audio_tx.try_send(pkt[..len].to_vec());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let video_feed = std::thread::spawn(move || {
            let img = image::RgbaImage::from_fn(640, 360, |x, y| {
                image::Rgba([(x % 256) as u8, (y % 256) as u8, 128, 255])
            });
            let i420 = video::rgba_to_i420(&img);
            let mut enc = video::encoder().unwrap();
            for _ in 0..120 {
                if let Some(frame) = video::encode(&i420, &mut enc, true) {
                    let _ = a_video_tx.try_send(frame);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });

        let (mut got_audio, mut got_video, mut seen) = (false, false, 0u64);
        for _ in 0..250 {
            if !got_audio {
                if let Ok(p) = b_spk_rx.try_recv() {
                    got_audio = !p.is_empty();
                }
            }
            if !got_video && b_frame.latest(&mut seen).is_some() {
                got_video = true;
            }
            if got_audio && got_video {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let _ = tx_a.send(AsyncCmd::Stop);
        let _ = tx_b.send(AsyncCmd::Stop);
        audio_feed.join().unwrap();
        video_feed.join().unwrap();
        assert!(got_audio, "no audio packets reached the remote peer");
        assert!(got_video, "no decoded video frame reached the remote peer");
    }
}
