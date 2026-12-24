<img src="docs/icon.png" width="96" alt="Kikya Messenger icon">

# Kikya Messenger

A lightweight messenger written in Rust with a Slint UI. Early version.

**Works now:** accounts with usernames, one-to-one text chats, live delivery, dark and light themes.

**Platforms:** Windows, Linux, Android (same full layout on every platform).

**Not yet:** end-to-end encryption (the server owner can read messages), files, calls, groups.

## Setup
1. Create a [Supabase](https://supabase.com) project and run `supabase/schema.sql` in its SQL Editor.
2. Disable "Confirm email" in Authentication → Providers → Email.
3. Enter the Project URL and the publishable key in the app.

## Build
- Desktop: `cargo build --release -p kikya-messenger`
- Android (requires Android SDK + NDK): `cargo install cargo-apk2` then `cargo apk2 build --release --target aarch64-linux-android --lib -p kikya-messenger`
- GitHub Actions builds all three platforms automatically.

Built with [Slint](https://slint.dev).
