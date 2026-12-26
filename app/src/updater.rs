//! OTA updates from the project's GitHub Releases.
//!
//! Checks `releases/latest`, compares the version with the running build and
//! downloads the asset for this platform:
//! - Windows: replaces the exe after exit and restarts it.
//! - Linux: replaces the binary and restarts it.
//! - Android: writes the APK through MediaStore and opens the system installer.

use serde_json::Value;
use std::io::Read;
use std::time::Duration;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const API_URL: &str = "https://api.github.com/repos/nazarvalyo-dotcom/kikya-messenger/releases/latest";

#[derive(Clone, Debug)]
pub struct Update {
    pub version: String,
    pub url: String,
    pub notes: String,
}

#[derive(Debug)]
pub enum UpdateEvent {
    /// Result of checking the latest release (None = already up to date).
    Checked(Result<Option<Update>, String>),
    /// Human-readable progress while downloading / installing.
    Status(String),
    /// Result of downloading and handing over to the platform installer.
    Installed(Result<(), String>),
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .into()
}

fn asset_name() -> &'static str {
    if cfg!(target_os = "android") {
        "KikyaMessenger.apk"
    } else if cfg!(windows) {
        "kikya-messenger.exe"
    } else {
        "kikya-messenger"
    }
}

/// Compares dotted numeric versions ("0.10.0" > "0.9.9"); non-numeric suffixes are ignored.
pub fn is_newer(remote: &str, current: &str) -> bool {
    let parse = |s: &str| -> Vec<u64> {
        s.trim()
            .trim_start_matches(['v', 'V'])
            .split(['.', '-', '+'])
            .map(|p| p.chars().take_while(char::is_ascii_digit).collect::<String>())
            .map(|p| p.parse::<u64>().unwrap_or(0))
            .collect()
    };
    let (a, b) = (parse(remote), parse(current));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (a.get(i).copied().unwrap_or(0), b.get(i).copied().unwrap_or(0));
        if x != y {
            return x > y;
        }
    }
    false
}

/// Asks GitHub for the latest release. Returns `Ok(None)` when this build is up to date.
pub fn check() -> Result<Option<Update>, String> {
    let mut response = agent()
        .get(API_URL)
        .header("User-Agent", &format!("KikyaMessenger/{VERSION}"))
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| format!("Update check failed: {e}"))?;
    let status = response.status().as_u16();
    let text = response.body_mut().read_to_string().map_err(|e| e.to_string())?;
    if status >= 300 {
        return Err(format!("Update check failed (GitHub HTTP {status})"));
    }
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("Update check failed: {e}"))?;
    let tag = v["tag_name"].as_str().unwrap_or("").to_string();
    let version = tag.trim_start_matches(['v', 'V']).to_string();
    if version.is_empty() || !is_newer(&version, VERSION) {
        return Ok(None);
    }
    let asset = v["assets"]
        .as_array()
        .and_then(|list| list.iter().find(|a| a["name"].as_str() == Some(asset_name())))
        .ok_or_else(|| format!("Version {version} has no build for this device yet"))?;
    let url = asset["browser_download_url"]
        .as_str()
        .ok_or("The release has no download link")?
        .to_string();
    let notes = v["body"].as_str().unwrap_or("").chars().take(600).collect();
    Ok(Some(Update { version, url, notes }))
}

fn download(url: &str, progress: &dyn Fn(String)) -> Result<Vec<u8>, String> {
    let mut response = agent()
        .get(url)
        .header("User-Agent", &format!("KikyaMessenger/{VERSION}"))
        .call()
        .map_err(|e| format!("Download failed: {e}"))?;
    let status = response.status().as_u16();
    if status >= 300 {
        return Err(format!("Download failed (HTTP {status})"));
    }
    let total = response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let mut reader = response.body_mut().as_reader();
    let mut out: Vec<u8> = Vec::with_capacity(total.min(80 * 1024 * 1024) as usize);
    let mut buf = [0u8; 64 * 1024];
    let mut last = 0u64;
    loop {
        let n = reader.read(&mut buf).map_err(|e| format!("Download failed: {e}"))?;
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
        if out.len() > 200 * 1024 * 1024 {
            return Err("Download failed: file is too large".into());
        }
        if total > 0 {
            let pct = (out.len() as u64 * 100 / total).min(100);
            if pct != last {
                last = pct;
                progress(format!("Downloading update… {pct}%"));
            }
        }
    }
    if out.is_empty() {
        return Err("Download failed: empty file".into());
    }
    progress(format!("Downloaded {:.1} MB", out.len() as f64 / 1_048_576.0));
    Ok(out)
}

/// Downloads the update and starts the platform installer. Progress is reported as text.
pub fn download_and_install(update: &Update, progress: &dyn Fn(String)) -> Result<(), String> {
    progress(format!("Downloading Kikya Messenger {}…", update.version));
    let bytes = download(&update.url, progress)?;
    progress("Installing update…".into());
    install(bytes)
}

#[cfg(windows)]
fn install(bytes: Vec<u8>) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let current = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = std::env::temp_dir().join("kikya-messenger-update");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let new_exe = dir.join("kikya-messenger.exe");
    std::fs::write(&new_exe, &bytes).map_err(|e| e.to_string())?;
    let script = dir.join("apply-update.cmd");
    let cur = format!("\"{}\"", current.display());
    let new = format!("\"{}\"", new_exe.display());
    let text = format!(
        "@echo off\r\n\
         ping -n 3 127.0.0.1 >nul\r\n\
         set tries=0\r\n\
         :retry\r\n\
         move /Y {new} {cur} >nul 2>&1\r\n\
         if not errorlevel 1 goto ok\r\n\
         set /a tries+=1\r\n\
         if %tries% GEQ 30 goto fallback\r\n\
         ping -n 2 127.0.0.1 >nul\r\n\
         goto retry\r\n\
         :ok\r\n\
         start \"\" {cur}\r\n\
         del \"%~f0\"\r\n\
         exit /b\r\n\
         :fallback\r\n\
         start \"\" {new}\r\n\
         exit /b\r\n"
    );
    std::fs::write(&script, text).map_err(|e| e.to_string())?;
    // CREATE_NO_WINDOW: no console flashes for the helper script.
    std::process::Command::new("cmd")
        .arg("/C")
        .arg(&script)
        .creation_flags(0x0800_0000)
        .spawn()
        .map_err(|e| e.to_string())?;
    std::thread::sleep(Duration::from_millis(250));
    std::process::exit(0);
}

#[cfg(all(unix, not(target_os = "android")))]
fn install(bytes: Vec<u8>) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let current = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = std::env::temp_dir().join(format!("kikya-messenger-update-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let new_exe = dir.join("kikya-messenger");
    std::fs::write(&new_exe, &bytes).map_err(|e| e.to_string())?;
    std::fs::set_permissions(&new_exe, std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    let script = format!(
        "sleep 1\nmv -f \"{new}\" \"{cur}\" && chmod +x \"{cur}\"\n(nohup \"{cur}\" >/dev/null 2>&1 &)\nrm -rf \"{dir}\"\n",
        new = new_exe.display(),
        cur = current.display(),
        dir = dir.display()
    );
    std::process::Command::new("sh").arg("-c").arg(script).spawn().map_err(|e| e.to_string())?;
    std::thread::sleep(Duration::from_millis(250));
    std::process::exit(0);
}

#[cfg(target_os = "android")]
fn install(bytes: Vec<u8>) -> Result<(), String> {
    android_install(&bytes)
}

#[cfg(target_os = "android")]
fn android_install(bytes: &[u8]) -> Result<(), String> {
    use jni::objects::{JObject, JValue};
    use jni::strings::JNIString;
    use jni::{Env, JavaVM};
    use ndk_context::AndroidContext;

    const MIME: &str = "application/vnd.android.package-archive";
    let context: AndroidContext = ndk_context::android_context();
    // SAFETY: ndk-context is initialised by android-activity before android_main runs.
    let vm = unsafe { JavaVM::from_raw(context.vm().cast()) };
    let raw = context.context() as jni::sys::jobject;
    let result = vm.attach_current_thread(|env: &mut Env<'_>| -> jni::errors::Result<()> {
        // SAFETY: the activity is a valid global reference for the process lifetime.
        let activity = unsafe { JObject::from_raw(env, raw) };

        // 1. Create a pending entry in the public Downloads collection (Android 10+).
        let resolver = env
            .call_method(&activity, JNIString::new("getContentResolver"), jni::jni_sig!("()Landroid/content/ContentResolver;"), &[])?
            .l()?;
        let values = env.new_object(jni::jni_str!("android/content/ContentValues"), jni::jni_sig!("()V"), &[])?;
        macro_rules! put {
            ($v:expr, $key:expr, $val:expr) => {{
                let k = env.new_string($key)?;
                let val = env.new_string($val)?;
                let kr: &JObject = k.as_ref();
                let vr: &JObject = val.as_ref();
                env.call_method(
                    &$v,
                    JNIString::new("put"),
                    jni::jni_sig!("(Ljava/lang/String;Ljava/lang/String;)V"),
                    &[JValue::Object(kr), JValue::Object(vr)],
                )?;
            }};
        }
        put!(values, "DISPLAY_NAME", "KikyaMessenger-update.apk");
        put!(values, "MIME_TYPE", MIME);
        put!(values, "RELATIVE_PATH", "Download/Kikya");
        put!(values, "IS_PENDING", "1");

        let downloads = env.find_class(jni::jni_str!("android/provider/MediaStore$Downloads"))?;
        let collection = env.get_static_field(&downloads, jni::jni_str!("EXTERNAL_CONTENT_URI"), jni::jni_sig!("Landroid/net/Uri;"))?.l()?;
        let collection_ref: &JObject = collection.as_ref();
        let values_ref: &JObject = values.as_ref();
        let inserted = env
            .call_method(
                &resolver,
                JNIString::new("insert"),
                jni::jni_sig!("(Landroid/net/Uri;Landroid/content/ContentValues;)Landroid/net/Uri;"),
                &[JValue::Object(collection_ref), JValue::Object(values_ref)],
            )?
            .l()?;
        if inserted.is_null() {
            return Err(jni::errors::Error::NullPtr("MediaStore insert returned null"));
        }
        let inserted_ref: &JObject = inserted.as_ref();

        // 2. Write the APK into the content URI.
        let stream = env
            .call_method(
                &resolver,
                JNIString::new("openOutputStream"),
                jni::jni_sig!("(Landroid/net/Uri;)Ljava/io/OutputStream;"),
                &[JValue::Object(inserted_ref)],
            )?
            .l()?;
        let array = env.byte_array_from_slice(bytes)?;
        let array_ref: &JObject = array.as_ref();
        env.call_method(&stream, JNIString::new("write"), jni::jni_sig!("([B)V"), &[JValue::Object(array_ref)])?;
        env.call_method(&stream, JNIString::new("flush"), jni::jni_sig!("()V"), &[])?;
        env.call_method(&stream, JNIString::new("close"), jni::jni_sig!("()V"), &[])?;

        // 3. Mark the download as complete.
        let done = env.new_object(jni::jni_str!("android/content/ContentValues"), jni::jni_sig!("()V"), &[])?;
        put!(done, "IS_PENDING", "0");
        let done_ref: &JObject = done.as_ref();
        let null = JObject::null();
        env.call_method(
            &resolver,
            JNIString::new("update"),
            jni::jni_sig!("(Landroid/net/Uri;Landroid/content/ContentValues;Ljava/lang/String;[Ljava/lang/String;)I"),
            &[JValue::Object(inserted_ref), JValue::Object(done_ref), JValue::Object(&null), JValue::Object(&null)],
        )?;

        // 4. Open the system package installer on that content URI.
        let intent = env.new_object(jni::jni_str!("android/content/Intent"), jni::jni_sig!("()V"), &[])?;
        let action = env.new_string("android.intent.action.VIEW")?;
        let action_ref: &JObject = action.as_ref();
        env.call_method(
            &intent,
            JNIString::new("setAction"),
            jni::jni_sig!("(Ljava/lang/String;)Landroid/content/Intent;"),
            &[JValue::Object(action_ref)],
        )?;
        let mime = env.new_string(MIME)?;
        let mime_ref: &JObject = mime.as_ref();
        env.call_method(
            &intent,
            JNIString::new("setDataAndType"),
            jni::jni_sig!("(Landroid/net/Uri;Ljava/lang/String;)Landroid/content/Intent;"),
            &[JValue::Object(inserted_ref), JValue::Object(mime_ref)],
        )?;
        // FLAG_GRANT_READ_URI_PERMISSION | FLAG_ACTIVITY_NEW_TASK
        env.call_method(
            &intent,
            JNIString::new("addFlags"),
            jni::jni_sig!("(I)Landroid/content/Intent;"),
            &[JValue::Int(1 | 0x1000_0000)],
        )?;
        let intent_ref: &JObject = intent.as_ref();
        env.call_method(
            &activity,
            JNIString::new("startActivity"),
            jni::jni_sig!("(Landroid/content/Intent;)V"),
            &[JValue::Object(intent_ref)],
        )?;
        Ok(())
    });
    result.map_err(|e| format!("Could not open the Android installer: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_comparison_is_numeric() {
        assert!(is_newer("0.10.0", "0.9.9"));
        assert!(is_newer("v0.6.0", "0.5.4"));
        assert!(!is_newer("0.6.0", "0.6.0"));
        assert!(!is_newer("0.5.9", "0.6.0"));
        assert!(is_newer("1.0", "0.99.99"));
    }
}
