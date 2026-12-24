<img src="docs/icon.png" width="96" alt="Kikya Messenger icon">

# Kikya Messenger

A lightweight messenger written in Rust with a Slint UI.

**Works now:** accounts with usernames, one-to-one text chats, live delivery, dark and light themes, real one-to-one voice/video calls, photos, circular video notes, a sticker editor, user-created sticker packs and a sticker store.

**Platforms:** Windows and Linux use the full two-panel layout; Android uses a single-panel mobile layout.

## Calls
- Signaling goes through Supabase Realtime (`public.call_signals` INSERT events + polling fallback).
- Media goes peer-to-peer over WebRTC (DTLS-SRTP transport, Opus audio, VP8 video).
- Devices: microphone and speaker pickers, plus camera, screen and window sharing with a live local preview (desktop only). Devices can be changed during a call.

### Call limitations (honest list)
- No app-level end-to-end encryption yet; DTLS-SRTP protects the media hop-by-hop, and the Supabase project owner can read messages and signaling metadata.
- STUN-only (no TURN relay yet): calls across symmetric NAT, carrier-grade NAT or strict firewalls may fail to connect. There is no hidden bypass of network restrictions, and no promise of access from Russia.
- No echo cancellation, noise suppression or AGC — use headphones for better audio.
- Microphone and speaker use every sample format the OS reports (including 24-bit, 32-bit float, 64-bit and integer formats); the device's native format is opened first and resampled to 48 kHz when needed.
- If the microphone cannot be opened (missing permission, blocked device, unplugged mic), the call shows a visible microphone note, keeps running, and retries capture in the background; once the microphone becomes available it starts sending audio without restarting the call.
- Android: the `RECORD_AUDIO` runtime permission is requested at startup and again when a call needs the microphone; after you tap Allow, capture starts automatically. Speaker playback and receiving calls work. Android camera/screen capture (Camera2/MediaProjection) is not implemented; the source list only shows "Off".
- Windows: if Settings → Privacy → Microphone blocks desktop apps, nothing can capture until you allow it; the call shows the error note and recovers automatically after you enable access.
- Linux: camera/screen/window capture needs V4L2 + PipeWire/xcap support; some Wayland compositors may refuse capture.
- No group calls, call history or call notifications when the app is closed.

## Photos, video notes and stickers
- **Photos** (desktop): the paperclip-like button "🖼" opens the native file picker (PNG, JPEG, GIF, WebP, BMP). The app re-encodes the image as a JPEG up to 1600 px, uploads it to Supabase Storage and sends a `photo` message. Click a photo in the chat to view it full-screen.
- **Video notes ("circles")** (desktop, needs a camera): press "⭕" to record up to 15 seconds from the default camera and microphone, then send. Video is VP8 (320×320, 15 fps) and audio is Opus, packed into a small KYKV container and encoded/decoded entirely in pure Rust — no ffmpeg or platform codecs. The bubble shows a first-frame thumbnail; press it to play with sound in a floating circular player. If no microphone is available the note is recorded video-only.
- **Sticker editor** (desktop): open **Sticker store → My packs**, create a pack, press "Add sticker from photo". The editor renders a real 512×512 transparent PNG in Rust with: zoom crop (100–300%), corner-keyed background removal (0–100), optional circle mask, optional white outline (0–10 px). The live preview updates as you move the sliders.
- **Sticker packs & store**: packs are rows in `public.sticker_packs` (title, description, cover, published flag), stickers in `public.stickers`, installed packs in `public.installed_packs`. Published packs appear in the store for every signed-in user, who can install or remove them; your own packs are always available in the sticker strip in chats. Tap a sticker in the strip to send it (`sticker` message).

### Media & sticker limitations (honest list)
- **Re-run `supabase/schema.sql`** before using these features. It adds the new `messages` columns, the sticker tables with RLS, and creates the public Storage bucket `kikya-media` with upload policies. If your Supabase project has Storage disabled or the SQL role cannot create the bucket, create a public bucket named `kikya-media` manually.
- Media and stickers are stored in a **public bucket**: anyone who has an image link can view it. There is no per-chat access control on media, no encryption at rest beyond Supabase's own, and no moderation/reporting in the store. Do not share sensitive photos.
- Deleting a pack or sticker removes database rows and hides them from the app; the uploaded files stay in Storage (no automatic cleanup yet).
- Android currently has no photo picker, no camera/screen capture and no video notes; stickers from your packs and installed packs can be sent and received, and photos/video notes from other people are displayed and played.
- Video notes are only recorded in-app from the default camera; importing existing MP4/MOV files from the gallery is not supported (no MP4/H.264 decoder is bundled). There is no front/back camera switch yet.
- The sticker editor's background removal is a corner-color chroma key (works well on plain walls/backdrops, not on complex backgrounds); there is no AI segmentation.
- The "liquid glass" look (layered translucency, specular edges, soft glow, slow ambient light, slide/press animations) is **simulated** in Slint: Slint has no real backdrop blur, so the UI uses translucent layered gradients, highlights and shadows instead of true Gaussian background blur.
- No local message/media cache: images are downloaded on demand each session.

## Setup
1. Create a [Supabase](https://supabase.com) project and run `supabase/schema.sql` in its SQL Editor (re-run it after updating; it is safe to run again).
2. Disable "Confirm email" in Authentication → Providers → Email.
3. Enter the Project URL and the publishable key in the app.

## Build
- Desktop: `cargo build --release -p kikya-messenger`
- Linux extra packages: `libpipewire-0.3-dev libspa-0.2-dev libasound2-dev libclang-dev clang pkg-config libv4l-dev` plus the usual Slint X11/Wayland libraries.
- Android (requires Android SDK + NDK): `cargo install cargo-apk2` then `cargo apk2 build --release --target aarch64-linux-android --lib -p kikya-messenger`
- Landing page: `cargo run -p kikya-sitegen` regenerates `docs/index.html` as static HTML (the old inline JavaScript was replaced by this Rust tool).
- Tests: `cargo test -p kikya-messenger --lib` covers a real loopback WebRTC call (SDP/ICE + Opus/VP8), the photo/sticker renderer and the video-note container/playback.

Built with [Slint](https://slint.dev).
