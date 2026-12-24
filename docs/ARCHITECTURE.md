# Kikya Messenger: architecture

## Stack
| Area | Choice |
|---|---|
| Language, async | Rust, Tokio |
| UI | Slint 1.19 (Windows, Linux, Android) |
| Backend | Supabase: Auth, Postgres with RLS, Realtime, Storage (replaces the own Axum server) |
| Calls | WebRTC (`webrtc`/`rtc` 0.21.5), Opus (`rusty-opus`), VP8 (`vp8-encoder`/`vp8-decoder`), `cpal` audio, `nokhwa` cameras, `xcap` screens/windows |
| Media | `image` crate for photos and the sticker editor; KYKV container for video notes (pure Rust VP8 + Opus) |
| Native dialogs | `rfd` on desktop (no-op on Android) |
| Local DB | Not present yet (SQLite is planned; messages are fetched from Supabase on sync) |
| E2EE | Not implemented yet (planned OpenMLS) |

## Modules
- `core`: Supabase REST client — accounts, messages (text/photo/video_note/sticker), Storage upload/fetch, sticker packs, store, installed packs, call signals, Realtime WebSocket listener.
- `app/src/call`: real calls (signaling state machine, WebRTC peer, audio/video device capture, Android mic permission via JNI).
- `app/src/media.rs`: photo preparation, sticker editor renderer (zoom, corner chroma key, circle mask, outline), sendable raw-image helpers.
- `app/src/notes.rs`: KYKV video-note container, recorder (camera + mic) and player.
- `app/src/worker.rs`: background thread with all network/media work; owns state and pushes plain data models to the UI thread.
- `app/ui`: Slint UI (`main.slint`, `widgets.slint`) — simulated liquid glass design system, chat, calls, sticker store/editor, recorder, photo viewer.
- `tools/sitegen`: Rust generator for `docs/index.html` (static HTML, no JavaScript).
- `supabase/schema.sql`: all tables, RLS policies, grants, Realtime publication entries and the `kikya-media` Storage bucket.

## Data model (new in 0.4.0)
- `messages` gained `kind` (`text`, `photo`, `video_note`, `sticker`), `media_url` and `meta` (jsonb: dimensions, duration, thumbnail URL). `body` may be empty for media messages.
- `sticker_packs(id, owner, title, description, cover_url, published, created_at)`
- `stickers(id, pack_id, image_url, emoji, position, created_at)`
- `installed_packs(user_id, pack_id, installed_at)`
- Storage bucket `kikya-media` (public read, authenticated upload).

## Threading model
- UI thread: Slint only. Slint images are not `Send`, so the worker sends raw RGBA bytes (`RawImage`) and builds every `slint::Image` inside `upgrade_in_event_loop` closures.
- Worker thread: network, database state, sticker rendering, uploads.
- Download threads: `kikya_core::fetch` + image decode → `Cmd::MediaReady`.
- Frame pump thread: polls shared frame buffers (call local/remote video, recorder preview, note playback) and note progress at ~20 fps and forwards them to Slint.
- Call runtime: Tokio runtime with the WebRTC peer connection driver; recorder/player threads run blocking camera/audio I/O.

## Flow
UI → `worker::Cmd` → `kikya_core::Client` → Supabase (REST + Storage). Realtime INSERT on `messages`/`call_signals` wakes the worker to sync.

## Known limitations
- No E2E encryption: the project owner can read messages, media URLs and signaling metadata.
- `kikya-media` is a public bucket: anyone with an object URL can view the image/video.
- Sticker store has no moderation or reporting; uploaded files of deleted packs/stickers are not removed from Storage automatically.
- Calls are STUN-only (no TURN relay), so strict NATs may fail.
- Liquid glass is simulated with translucent gradients, highlights and shadows; Slint has no real backdrop blur.
- Android lacks photo picking, camera/screen capture and video notes; desktop covers the full feature set.
- Session refresh token is stored unencrypted in the user data folder.

## Run / build
- Desktop: `cargo run --release -p kikya-messenger`
- Landing page: `cargo run -p kikya-sitegen`
- Tests: `cargo test -p kikya-messenger --lib`
- Android: `cargo apk2 build --release --target aarch64-linux-android --lib -p kikya-messenger` (SDK + NDK required; see `.github/workflows/build.yml`).
