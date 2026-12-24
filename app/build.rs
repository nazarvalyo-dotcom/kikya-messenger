fn main() {
    slint_build::compile("ui/main.slint").expect("invalid ui/main.slint");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new()
            .set_icon("assets/icon.ico")
            .compile()
            .expect("cannot embed the icon");
    }
}
