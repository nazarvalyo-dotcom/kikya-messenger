pub mod worker;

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
    ui.on_sign_out(move || {
        let _ = tx.send(worker::Cmd::SignOut);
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
    if let Err(e) = run() {
        eprintln!("Kikya Messenger failed: {e}");
    }
}
