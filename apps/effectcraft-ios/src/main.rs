//! The iOS app's executable; Xcode puts it in the bundle (`packaging/ios`).

#[cfg(target_os = "ios")]
fn main() {
    // UIKit owns the event loop and normally never returns.
    if let Err(e) = effectcraft_ios::run() {
        eprintln!("effectcraft: {e}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "ios"))]
fn main() {
    eprintln!("effectcraft-ios runs on iPhone and iPad: see packaging/ios/README.md. The desktop app is `cargo run -p effectcraft`.");
    std::process::exit(1);
}
