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
| E2EE | X25519 + XSalsa20-Poly1305 (`crypto_box`) per-message envelopes; XSalsa20-Poly1305 (`crypto_secretbox`) media blobs with per-file random keys; per-device `identity.key`. MLS for groups is still planned |

## Modules
- `core`: Supabase REST client — accounts, messages (text/photo/video_note/sticker), Storage upload/fetch, sticker packs, store, installed packs, call signals, Realtime WebSocket listener.
- `core/src/crypto.rs`: end-to-end encryption — device X25519 identity (`identity.key`), sealed JSON envelopes (`k1:` + nonce + XSalsa20-Poly1305), authenticated blob encryption (`seal_blob`/`open_blob`), and password-encrypted key backups (`seal_backup`/`open_backup`, Argon2id + XSalsa20-Poly1305).
- `app/src/call`: real calls (signaling state machine, WebRTC peer, audio/video device capture, Android mic permission via JNI).
- `app/src/media.rs`: photo preparation, sticker editor renderer (zoom, corner chroma key, circle mask, outline), sendable raw-image helpers.
- `app/src/notes.rs`: KYKV video-note container, recorder (camera + mic) and player.
- `app/src/worker.rs`: background thread with all network/media work; owns state and pushes plain data models to the UI thread.
- `app/ui`: Slint UI (`main.slint`, `widgets.slint`) — simulated liquid glass design system, chat, calls, sticker store/editor, recorder, photo viewer.
- `tools/sitegen`: Rust generator for `docs/index.html` (static HTML, no JavaScript).
- `supabase/schema.sql`: all tables, RLS policies, grants, Realtime publication entries and the `kikya-media` Storage bucket.

## Data model
- `profiles.public_key`: base64 X25519 public key of the owner's current device (owner-only update via RLS).
- `messages` has `kind` (`enc` for end-to-end encrypted envelopes; legacy rows may still be `text`, `photo`, `video_note`, `sticker`), `media_url` and `meta` (legacy plaintext metadata only; encrypted messages keep everything inside the ciphertext envelope). `body` holds the `k1:...` envelope for `enc` rows.
- Envelope payload (after decryption): `{v, kind, text, url, key, emoji, meta}`; `url` points to a Storage object, `key` is the base64 media key for encrypted blobs (photos, video notes, thumbnails).
- `sticker_packs(id, owner, title, description, cover_url, published, created_at)`
- `stickers(id, pack_id, image_url, emoji, position, created_at)`
- `installed_packs(user_id, pack_id, installed_at)`
- `key_backups(user_id primary key, backup text, updated_at)`: owner-only encrypted identity-key backup (Argon2id + XSalsa20-Poly1305 with the account password).
- Storage bucket `kikya-media` (public read for sticker images and encrypted blobs; upload/update/delete restricted by RLS to `<kind>/<auth.uid()>/...`).

## Encryption flow
- On sign-in the app loads (or creates) `identity.key` in the app data folder. With the password it opens the encrypted `key_backups` row when one exists: on a fresh install/new device that restores the same identity key (so old messages decrypt); otherwise it uploads a fresh Encrypted backup (Argon2id-derived key). Then it publishes the public key to `profiles.public_key` if needed.
- Sending: look up the peer's published key, seal the JSON payload with `crypto_box` (X25519 + XSalsa20-Poly1305, random nonce), store only `kind='enc'` + ciphertext. Photos/video notes/thumbnails are first encrypted with a fresh random key via `crypto_secretbox` and uploaded as `.bin` ciphertext.
- Receiving: the worker opens envelopes with its identity secret and the peer's public key, caches the result, decrypts media in memory in download threads and playback. Locked envelopes show a "cannot decrypt on this device" bubble; profiles are refreshed automatically when a contact changes device/key.
- Sticker images in packs/store remain public files; sticker messages only reveal ciphertext in the database.

## Threading model
- UI thread: Slint only. Slint images are not `Send`, so the worker sends raw RGBA bytes (`RawImage`) and builds every `slint::Image` inside `upgrade_in_event_loop` closures.
- Worker thread: network, database state, sticker rendering, uploads.
- Download threads: `kikya_core::fetch` + image decode → `Cmd::MediaReady`.
- Frame pump thread: polls shared frame buffers (call local/remote video, recorder preview, note playback) and note progress at ~20 fps and forwards them to Slint.
- Call runtime: Tokio runtime with the WebRTC peer connection driver; recorder/player threads run blocking camera/audio I/O.

## Flow
UI → `worker::Cmd` → `kikya_core::Client` → Supabase (REST + Storage). Realtime INSERT on `messages`/`call_signals` wakes the worker to sync.

## Known limitations
- E2EE covers new message content, photos and video notes. Not covered: metadata (participants, timestamps, sizes), call signaling rows and call media beyond DTLS-SRTP, public sticker packs/store images, and legacy plaintext messages sent before 0.5.0.
- `identity.key` and the session refresh token are stored unencrypted in the app data folder (session file is chmod 600 on Unix). Key backup is encrypted with the account password (Argon2id) and restores the same key on a new device when you sign in with the password; a password change invalidates the old backup, and a malicious server or weak leaked password can expose the backup.
- `kikya-media` is a public-read bucket: sticker images are public by design; photo/video-note objects are ciphertext-only.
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
