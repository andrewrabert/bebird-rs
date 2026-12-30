#[cfg(not(target_os = "android"))]
fn main() -> eframe::Result {
    bebird_rs::run_desktop()
}

#[cfg(target_os = "android")]
fn main() {}
