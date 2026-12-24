# Kikya Messenger: architecture

## Stack
| Area | Choice |
|---|---|
| Language, async | Rust, Tokio |
| UI | Slint (Windows, Linux, Android) |
| Backend | Supabase: Auth, Postgres with RLS, Realtime (replaces the own Axum server) |
| Local DB | SQLite (rusqlite; verify SQLCipher on Android) |
| E2EE | OpenMLS (direct and group chats); keys in the OS keystore |
| Calls | WebRTC + Opus, coturn; pick the library via an Android prototype before stage 10 |

Limitations:
- Slint has no backdrop blur: Liquid Glass is imitated with translucency, gradient and shadow.
- Slint license: GPLv3, or Royalty-free which requires attribution.

## Modules
Present now: `core` (accounts, messages, realtime), `app` (UI), `supabase/schema.sql`.
Added together with real code, no empty stubs:
Still missing: E2EE, local database, calls, customization, notifications, Android.

Flow: UI -> core -> Supabase. Messages are NOT end-to-end encrypted yet: the project owner can read them.
The session refresh token is stored unencrypted in the user data folder.

## Run
`cargo run --release -p kikya-messenger`
Android does not build yet: it needs the SDK, NDK and `android_main`.
