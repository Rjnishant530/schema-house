//! Embeds the application icon into the Windows executable (Explorer,
//! taskbar before the window opens). A no-op on other targets; a missing
//! resource compiler only prints a warning so builds never fail over it.

fn main() {
    println!("cargo:rerun-if-changed=assets/icons/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/icons/icon.ico");
    if let Err(e) = res.compile() {
        println!("cargo:warning=the Windows icon was not embedded: {e}");
    }
}
