pub mod call;
pub mod worker;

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

slint::include_modules!();

pub fn run() -> Result<(), slint::PlatformError> {
    let ui = MainWindow::new()?;
    ui.set_mobile(cfg!(target_os = "android"));
    let tx = worker::start(ui.as_weak());

    let t = tx.clone();
    ui.on_setup(move |url, key| {
        let _ = t.send(worker::Cmd::Setup(url.into(), key.into()));
    });
    let t = tx.clone();
    ui.on_auth(move |register, email, password, username| {
        let _ = t.send(worker::Cmd::Auth {
            register,
            email: email.trim().into(),
            password: password.into(),
            username: username.trim().trim_start_matches('@').to_lowercase(),
        });
    });
    let t = tx.clone();
    ui.on_add_contact(move |name| {
        let _ = t.send(worker::Cmd::Add(name.into()));
    });
    let t = tx.clone();
    ui.on_open_chat(move |id| {
        let _ = t.send(worker::Cmd::Open(id.into()));
    });
    let t = tx.clone();
    ui.on_send(move |text| {
        let text = text.trim();
        !text.is_empty() && t.send(worker::Cmd::Send(text.into())).is_ok()
    });
    let t = tx.clone();
    ui.on_sign_out(move || {
        let _ = t.send(worker::Cmd::SignOut);
    });
    let t = tx.clone();
    ui.on_call_start(move |video| {
        let _ = t.send(worker::Cmd::CallStart(video));
    });
    let t = tx.clone();
    ui.on_call_accept(move || {
        let _ = t.send(worker::Cmd::CallAccept);
    });
    let t = tx.clone();
    ui.on_call_decline(move || {
        let _ = t.send(worker::Cmd::CallDecline);
    });
    let t = tx.clone();
    ui.on_call_end(move || {
        let _ = t.send(worker::Cmd::CallEnd);
    });
    let t = tx.clone();
    ui.on_select_mic(move |i| {
        let _ = t.send(worker::Cmd::CallSetMic(i.into()));
    });
    let t = tx.clone();
    ui.on_select_speaker(move |i| {
        let _ = t.send(worker::Cmd::CallSetSpeaker(i.into()));
    });
    let t = tx.clone();
    ui.on_select_source(move |i| {
        let _ = t.send(worker::Cmd::CallSetSource(i));
    });
    let t = tx.clone();
    ui.on_refresh_devices(move || {
        let _ = t.send(worker::Cmd::CallRefresh);
    });

    ui.run()
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: slint::android::AndroidApp) {
    if let Some(path) = app.internal_data_path() {
        std::env::set_var("HOME", path);
    }
    slint::android::init(app).expect("cannot initialize Slint on Android");
    ask_for_microphone();
    if let Err(e) = run() {
        eprintln!("Kikya Messenger failed: {e}");
    }
}
