<img src="docs/icon.png" width="96" alt="Kikya Messenger icon">

# Kikya Messenger

A lightweight messenger written in Rust with a Slint UI.

**Works now:** accounts with usernames, one-to-one text chats, live delivery, dark and light themes, real one-to-one voice/video calls, photos, circular video notes, a sticker editor, user-created sticker packs and a sticker store. New messages, photos and video notes are end-to-end encrypted on your device.

**New in 0.7.0:**
- **Everything now runs in Rust on the plain `messages` table — Basic mode is gone.** A small Rust wire protocol (`app/src/protocol.rs`) carries rich messages, encrypted envelopes, public keys, profile cards, WebRTC call signaling, photos, video notes and stickers as chunked rows in `messages.body`. No database migration is needed for any feature.
- **Typing indicator:** “`Name` is typing…” with three animated bouncing dots (translated), delivered over Supabase Realtime Broadcast.
- **Multiline composer:** long messages wrap and continued text goes onto the next line (Enter adds a newline; the send button sends).
- **Six languages:** English, Українська, Русский, Polski, Español, Deutsch — bundled gettext translations with a language picker in Settings.
- **Profile:** change display name, username and avatar colour in Settings; contacts receive the profile card automatically.
- **Sounds & notifications:** a synthesized “bloop” when sending, a pop when receiving, an in-app banner for new messages and unread badges.
- **Email-code sign-in / sign-up:** Supabase OTP (`/auth/v1/otp` + `/auth/v1/verify`); password sign-in stays available as a fallback.
- **Android:** the window no longer covers the system bars (normal decor-fits layout below the status bar), and the composer rises above the keyboard.

**New in 0.6.0:**
- Vector icons everywhere (fixes the missing-glyph "⊠" buttons), people search, unread badges, day separators, emoji picker, accent colours, wallpapers, text size, compact mode, dark/light themes, OTA updates.

**Platforms:** Windows and Linux use the full two-panel layout; Android uses a single-panel mobile layout.

## Security and end-to-end encryption
- **New messages are sealed end-to-end** with X25519 key agreement + XSalsa20-Poly1305 (`crypto_box`, the NaCl box construction from RustCrypto — no custom crypto). The database stores only `kind = 'enc'` with the base64 ciphertext in `body`; the recipient's X25519 public key lives in `profiles.public_key`.
- **Photos, video notes and their thumbnails are encrypted on the device** with a fresh random 256-bit key (XSalsa20-Poly1305, `crypto_secretbox`) before upload. Only ciphertext is stored in the `kikya-media` bucket; the media key is sent only inside the encrypted message envelope. Playback decrypts in memory.
- **Sticker messages** travel inside the encrypted envelope too. The sticker image files themselves stay public by design (they are the public store), so anyone with a sticker URL can view that sticker.
- **Storage writes are locked to the owner's folder** by RLS: uploads/updates/deletes require `<kind>/<your-user-id>/...`.
- **Encryption is automatic between updated clients.** Identity public keys are exchanged as protocol blobs inside the chat itself, so end-to-end encryption works even without the `profiles.public_key` column. If the peer's key is not known yet the message is delivered in plain text and the header shows the peer's username instead of the lock. Keys are refreshed automatically when a contact reinstalls. Key backup is best-effort: a missing `key_backups` table never blocks sign-in.
- **Legacy messages** sent before v0.5.0 stay plaintext in the database (they are shown as before; not retroactively encrypted), and older app versions cannot read new encrypted messages.
- **What E2EE does not protect:** metadata (who writes to whom, timestamps, message sizes), call signaling rows (`call_signals` SDP/ICE payloads are stored in plaintext) and call media (WebRTC DTLS-SRTP only), and public sticker packs/store images. The device identity key (`identity.key` in the app data folder) and the session refresh token are stored unencrypted — anyone with access to your OS account can read them.
- **Key backup / new device:** signing in (or signing up) with your password stores an encrypted backup of your identity key in the owner-only `key_backups` table. The backup is encrypted with a key derived from your password using Argon2id + XSalsa20-Poly1305. On a fresh install or new device, signing in with the same email and password restores the same identity key, so your old encrypted messages decrypt again. Honest limits: the Supabase server processes your password during login, so a malicious server could capture it; a weak password can be brute-forced offline if the backup blob leaks; changing the password makes the old backup unreadable, and the next sign-in replaces it with a backup of the current key (messages encrypted to the previous key stay unreadable). Simply resuming a saved session does not restore a backup — sign in with the password instead.
- The Supabase project owner can still read metadata, call signaling and all legacy plaintext messages.

## Calls
- Signaling goes through Supabase Realtime (`public.call_signals` INSERT events + polling fallback).
- Media goes peer-to-peer over WebRTC (DTLS-SRTP transport, Opus audio, VP8 video).
- Devices: microphone and speaker pickers, plus camera, screen and window sharing with a live local preview (desktop only). Devices can be changed during a call.

### Call limitations (honest list)
- Message content and media are now end-to-end encrypted (see above), but calls themselves are not app-level E2E encrypted: DTLS-SRTP protects the media hop-by-hop, and the Supabase project owner can read signaling metadata (SDP/ICE rows).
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
- Stickers and published packs are **public images**: anyone who has a sticker link can view it, and the store has no moderation/reporting. Photos and video notes are uploaded encrypted (ciphertext only), but they still sit in the same public bucket — the bucket cannot be listed, yet treat leaked keys or screenshots as leaked content. Do not put sensitive content into public stickers.
- **Re-run `supabase/schema.sql`** before using v0.5.0 chats. It adds `profiles.public_key` and its update policy; without it the app cannot publish your encryption key and sending is refused.
- Deleting a pack or sticker removes database rows and hides them from the app; the uploaded files stay in Storage (no automatic cleanup yet).
- Android currently has no photo picker, no camera/screen capture and no video notes; stickers from your packs and installed packs can be sent and received, and photos/video notes from other people are displayed and played.
- Video notes are only recorded in-app from the default camera; importing existing MP4/MOV files from the gallery is not supported (no MP4/H.264 decoder is bundled). There is no front/back camera switch yet.
- The sticker editor's background removal is a corner-color chroma key (works well on plain walls/backdrops, not on complex backgrounds); there is no AI segmentation.
- The "liquid glass" look (layered translucency, specular edges, soft glow, slow ambient light, slide/press animations) is **simulated** in Slint: Slint has no real backdrop blur, so the UI uses translucent layered gradients, highlights and shadows instead of true Gaussian background blur.
- No local message/media cache: images are downloaded on demand each session.

## Setup
Official builds already include the public Kikya Supabase project (URL + publishable key, which is meant to ship in clients and is protected by row-level security), so a fresh install opens directly on the sign-in screen. To use your own Supabase project instead, create one, run `supabase/schema.sql` in its SQL Editor, and put `{"url":"https://<project>.supabase.co","key":"<publishable key>"}` into `KikyaMessenger/config.json` in the app data folder (or build with `KIKYA_SUPABASE_URL` / `KIKYA_SUPABASE_KEY` set). Never embed a `sb_secret_...` key. The Kikya project currently runs the older schema, and 0.7.0 does not need a migration: all features work through the Rust wire protocol. Running `supabase/schema.sql` is optional (it adds server-side sticker tables, a call-signal table and the `profiles.public_key` column used as an extra key directory). **Email codes:** for sign-in/sign-up codes, make sure the Supabase Auth email template contains `{{ .Token }}` (Authentication → Email Templates); password sign-in remains available from the same screen.
1. On the Kikya project, run `supabase/schema.sql` in the SQL Editor (re-run it after updating; it is safe to run again).
2. Disable "Confirm email" in Authentication → Providers → Email.
3. Sign in or create an account in the app.

## OTA updates
- The app checks `https://api.github.com/repos/nazarvalyo-dotcom/kikya-messenger/releases/latest` a few seconds after launch (silent) and from **Settings → Updates → Check**.
- A newer release is shown with an **Install** button. The matching asset is downloaded: `kikya-messenger.exe` (Windows, replaced after exit and restarted), `kikya-messenger` (Linux, replaced and restarted), `KikyaMessenger.apk` (Android, saved through MediaStore and opened in the system package installer — allow "Install unknown apps" for Kikya once).
- Releases must be published on GitHub with those asset names for OTA to find them.
- **Android signing:** OTA only works when every APK is signed with the same key. Add repository secrets `ANDROID_KEYSTORE_BASE64` (base64 of a keystore) and `ANDROID_KEYSTORE_PASSWORD`; the Android workflow uses them when present. Without the secret it falls back to a throw-away debug key and warns — such an APK cannot update over a previous install. The first APK signed with a new stable key has to be installed manually once (Android rejects a different signature), and after that in-app OTA works.

## Build
- Desktop: `cargo build --release -p kikya-messenger`
- Linux extra packages: `libpipewire-0.3-dev libspa-0.2-dev libasound2-dev libclang-dev clang pkg-config libv4l-dev` plus the usual Slint X11/Wayland libraries.
- Android (requires Android SDK + NDK r30 or newer: Slint's prebuilt Skia needs NDK r30+ libc++, and r28+ keeps libraries 16 KB page aligned): `cargo install cargo-apk2` then `cargo apk2 build --release --target aarch64-linux-android --lib -p kikya-messenger`
- Landing page: `cargo run -p kikya-sitegen` regenerates `docs/index.html` as static HTML (the old inline JavaScript was replaced by this Rust tool).
- Tests: `cargo test -p kikya-messenger --lib` covers a real loopback WebRTC call (SDP/ICE + Opus/VP8), the photo/sticker renderer and the video-note container/playback.

Built with [Slint](https://slint.dev).
