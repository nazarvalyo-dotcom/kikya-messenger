<img src="docs/icon.png" width="96" alt="Kikya Messenger icon">

# Kikya Messenger

A lightweight messenger written in Rust with a Slint UI.

**Works now:** accounts with usernames, one-to-one text chats, live delivery, dark and light themes, and real one-to-one voice/video calls with live device selection.

**Platforms:** Windows and Linux use the full two-panel layout; Android uses a single-panel mobile layout.

## Calls
- Signaling goes through Supabase Realtime (`public.call_signals` INSERT events + polling fallback).
- Media goes peer-to-peer over WebRTC (DTLS-SRTP transport, Opus audio, VP8 video).
- Devices: microphone and speaker pickers, plus camera, screen and window sharing with a live local preview (desktop only). Devices can be changed during a call.
- Voice-only calls still negotiate video tracks but send no video until a camera/screen/window is chosen.

### Call limitations (honest list)
- No app-level end-to-end encryption yet; DTLS-SRTP protects the media hop-by-hop, and the Supabase project owner can read messages and signaling metadata.
- STUN-only (no TURN relay yet): calls across symmetric NAT, carrier-grade NAT or strict firewalls may fail to connect. There is no hidden bypass of network restrictions, and no promise of access from Russia.
- No echo cancellation, noise suppression or AGC yet — use headphones for better audio.
- Microphone and speaker use every sample format the OS reports (including 24-bit, 32-bit float, 64-bit and integer formats); the device's native format is opened first and resampled to 48 kHz when needed.
- If the microphone cannot be opened (missing permission, blocked device, unplugged mic), the call shows a visible microphone note, keeps running, and retries capture in the background; once the microphone becomes available it starts sending audio without restarting the call.
- Android: the `RECORD_AUDIO` runtime permission is requested at startup and again when a call needs the microphone; after you tap Allow, capture starts automatically. Speaker playback and receiving calls work. Android camera/screen capture (Camera2/MediaProjection) is not implemented; the source list only shows "Off".
- Windows: if Settings → Privacy → Microphone blocks desktop apps, nothing can capture until you allow it; the call shows the error note and recovers automatically after you enable access.
- Linux: camera/screen/window capture depends on V4L2 and PipeWire/xcap support on your desktop; some Wayland compositors may refuse capture.
- No group calls, call history or call notifications when the app is closed.

## Setup
1. Create a [Supabase](https://supabase.com) project and run `supabase/schema.sql` in its SQL Editor (re-run it after updating, so the `call_signals` table and Realtime publication are created).
2. Disable "Confirm email" in Authentication → Providers → Email.
3. Enter the Project URL and the publishable key in the app.

## Build
- Desktop: `cargo build --release -p kikya-messenger`
- Linux extra packages: `libpipewire-0.3-dev libspa-0.2-dev libasound2-dev libclang-dev clang pkg-config libv4l-dev` plus the usual Slint X11/Wayland libraries.
- Android (requires Android SDK + NDK): `cargo install cargo-apk2` then `cargo apk2 build --release --target aarch64-linux-android --lib -p kikya-messenger`
- Tests: `cargo test -p kikya-messenger --lib` runs a loopback WebRTC call test (real SDP/ICE negotiation with Opus audio and VP8 video).

Built with [Slint](https://slint.dev).
