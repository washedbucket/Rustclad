//! The desktop program; calls `rustclad_ui::run`.

fn main() {
    #[cfg(not(target_arch = "wasm32"))]
    if let Err(e) = rustclad_ui::run() {
        eprintln!("rustclad: {e}");
        std::process::exit(1);
    }
}
