pub mod call;
pub mod media;
pub mod notes;
pub mod protocol;
pub mod sound;
pub mod updater;
pub mod worker;

slint::include_modules!();

fn send(tx: &std::sync::mpsc::Sender<worker::Cmd>, cmd: worker::Cmd) {
    let _ = tx.send(cmd);
}

pub fn run() -> Result<(), slint::PlatformError> {
    let ui = MainWindow::new()?;
    // Bundled translations can only be selected after the first component exists.
    let _ = slint::select_bundled_translation(&worker::saved_language());
    ui.set_mobile(cfg!(target_os = "android"));
    worker::apply_saved_settings(&ui);
    let tx = worker::start(ui.as_weak());

    let t = tx.clone();
    ui.on_setup(move |url, key| send(&t, worker::Cmd::Setup(url.into(), key.into())));
    let t = tx.clone();
    ui.on_auth(move |register, email, password, username| {
        send(&t, worker::Cmd::Auth {
            register,
            email: email.trim().into(),
            password: password.into(),
            username: username.trim().trim_start_matches('@').to_lowercase(),
        });
    });
    let t = tx.clone();
    ui.on_add_contact(move |name| send(&t, worker::Cmd::Add(name.into())));
    let t = tx.clone();
    ui.on_open_chat(move |id| send(&t, worker::Cmd::Open(id.into())));
    let t = tx.clone();
    ui.on_send(move |text| {
        let text = text.trim();
        !text.is_empty() && t.send(worker::Cmd::Send(text.into())).is_ok()
    });
    let t = tx.clone();
    ui.on_sign_out(move || send(&t, worker::Cmd::SignOut));

    let t = tx.clone();
    ui.on_call_start(move |video| send(&t, worker::Cmd::CallStart(video)));
    let t = tx.clone();
    ui.on_call_accept(move || send(&t, worker::Cmd::CallAccept));
    let t = tx.clone();
    ui.on_call_decline(move || send(&t, worker::Cmd::CallDecline));
    let t = tx.clone();
    ui.on_call_end(move || send(&t, worker::Cmd::CallEnd));
    let t = tx.clone();
    ui.on_select_mic(move |i| send(&t, worker::Cmd::CallSetMic(i)));
    let t = tx.clone();
    ui.on_select_speaker(move |i| send(&t, worker::Cmd::CallSetSpeaker(i)));
    let t = tx.clone();
    ui.on_select_source(move |i| send(&t, worker::Cmd::CallSetSource(i)));
    let t = tx.clone();
    ui.on_refresh_devices(move || send(&t, worker::Cmd::CallRefresh));

    let t = tx.clone();
    ui.on_pick_photo(move || send(&t, worker::Cmd::PickPhoto));
    let t = tx.clone();
    ui.on_record_start(move || send(&t, worker::Cmd::RecordStart));
    let t = tx.clone();
    ui.on_record_stop(move || send(&t, worker::Cmd::RecordStop));
    let t = tx.clone();
    ui.on_record_cancel(move || send(&t, worker::Cmd::RecordCancel));
    let t = tx.clone();
    ui.on_play_note(move |id| send(&t, worker::Cmd::PlayNote(id as i64)));
    let t = tx.clone();
    ui.on_stop_note(move || send(&t, worker::Cmd::StopNote));

    let t = tx.clone();
    ui.on_sticker_panel(move |open| send(&t, worker::Cmd::StickerPanel(open)));
    let t = tx.clone();
    ui.on_send_sticker(move |id| send(&t, worker::Cmd::SendSticker(id as i64)));
    let t = tx.clone();
    ui.on_store_refresh(move || send(&t, worker::Cmd::StoreOpen));
    let t = tx.clone();
    ui.on_open_pack(move |id| send(&t, worker::Cmd::OpenPack(id as i64)));
    let t = tx.clone();
    ui.on_toggle_publish(move |id| send(&t, worker::Cmd::TogglePublish(id as i64)));
    let t = tx.clone();
    ui.on_delete_pack(move |id| send(&t, worker::Cmd::DeletePack(id as i64)));
    let t = tx.clone();
    ui.on_install_pack(move |id| send(&t, worker::Cmd::InstallPack(id as i64)));
    let t = tx.clone();
    ui.on_uninstall_pack(move |id| send(&t, worker::Cmd::UninstallPack(id as i64)));
    let t = tx.clone();
    ui.on_create_pack(move |title, description| {
        send(&t, worker::Cmd::CreatePack(title.into(), description.into()));
    });
    let t = tx.clone();
    ui.on_delete_sticker(move |id| send(&t, worker::Cmd::DeleteSticker(id as i64)));

    let t = tx.clone();
    ui.on_editor_begin(move |pack| send(&t, worker::Cmd::EditorOpen(pack as i64)));
    let t = tx.clone();
    ui.on_editor_pick(move || send(&t, worker::Cmd::EditorPick));
    let t = tx.clone();
    ui.on_editor_preview(move |bg, zoom, outline, circle| {
        send(&t, worker::Cmd::EditorPreview { bg, zoom, outline, circle });
    });
    let t = tx.clone();
    ui.on_editor_save(move |emoji| send(&t, worker::Cmd::EditorSave(emoji.into())));
    let t = tx.clone();
    ui.on_editor_close(move || send(&t, worker::Cmd::EditorClose));

    let t = tx.clone();
    ui.on_save_settings(move |accent, dark, wallpaper, chat_font, compact| {
        send(&t, worker::Cmd::SaveSettings { accent, dark, wallpaper, chat_font, compact });
    });
    let t = tx.clone();
    ui.on_search_people(move |query| send(&t, worker::Cmd::SearchPeople(query.into())));
    let t = tx.clone();
    ui.on_open_person(move |id| send(&t, worker::Cmd::OpenPerson(id.into())));
    let t = tx.clone();
    ui.on_check_update(move || send(&t, worker::Cmd::UpdateCheck));
    let t = tx.clone();
    ui.on_install_update(move || send(&t, worker::Cmd::UpdateInstall));
    let t = tx.clone();
    ui.on_request_code(move |register, email, username| {
        send(&t, worker::Cmd::RequestCode { register, email: email.into(), username: username.into() });
    });
    let t = tx.clone();
    ui.on_verify_code(move |email, code| {
        send(&t, worker::Cmd::VerifyCode { email: email.into(), code: code.into() });
    });
    let t = tx.clone();
    ui.on_typing(move || send(&t, worker::Cmd::Typing));
    let t = tx.clone();
    ui.on_change_language(move |code| send(&t, worker::Cmd::SetLanguage(code.into())));
    let t = tx.clone();
    ui.on_save_profile(move |username, name, avatar| {
        send(&t, worker::Cmd::SaveProfile { username: username.into(), name: name.into(), avatar });
    });

    ui.run()
}

#[cfg(target_os = "android")]
fn ask_for_microphone() {
    // Give the activity a moment to resume, then ask once before the first call needs the mic.
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_millis(1200));
        if !call::permission::mic_permission_granted() {
            call::permission::request_mic_permission();
        }
    });
}

#[cfg(not(target_os = "android"))]
#[allow(dead_code)]
fn ask_for_microphone() {}

#[cfg(target_os = "android")]
fn fix_android_window() {
    // Slint's Android backend draws edge-to-edge. Put the window back into the
    // normal app layout (below the status bar, above the navigation bar), as
    // every other Android app does, instead of covering the whole screen.
    use jni::objects::{JObject, JValue};
    use jni::strings::JNIString;
    use ndk_context::AndroidContext;
    let context: AndroidContext = ndk_context::android_context();
    // SAFETY: ndk-context is initialised by android-activity before android_main runs.
    let vm = unsafe { jni::JavaVM::from_raw(context.vm().cast()) };
    let raw = context.context() as jni::sys::jobject;
    let result = vm.attach_current_thread(|env: &mut jni::Env<'_>| -> jni::errors::Result<()> {
        // SAFETY: the activity is a valid reference for the process lifetime.
        let activity = unsafe { JObject::from_raw(env, raw) };
        let window = env
            .call_method(&activity, JNIString::new("getWindow"), jni::jni_sig!("()Landroid/view/Window;"), &[])?
            .l()?;
        let fits = env.call_method(
            &window,
            JNIString::new("setDecorFitsSystemWindows"),
            jni::jni_sig!("(Z)V"),
            &[JValue::Bool(true)],
        );
        if fits.is_err() {
            // Android < 11: clear the fullscreen/edge-to-edge system UI flags.
            let decor = env
                .call_method(&window, JNIString::new("getDecorView"), jni::jni_sig!("()Landroid/view/View;"), &[])?
                .l()?;
            env.call_method(&decor, JNIString::new("setSystemUiVisibility"), jni::jni_sig!("(I)V"), &[JValue::Int(0)])?;
        }
        Ok(())
    });
    let _ = result;
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: slint::android::AndroidApp) {
    if let Some(path) = app.internal_data_path() {
        std::env::set_var("HOME", path);
    }
    fix_android_window();
    slint::android::init(app).expect("cannot initialize Slint on Android");
    ask_for_microphone();
    if let Err(e) = run() {
        eprintln!("Kikya Messenger failed: {e}");
    }
}
