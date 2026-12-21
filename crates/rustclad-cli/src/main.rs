//! The `rustclad-cli` program: passes its arguments to `rustclad_cli::run`.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = rustclad_cli::run(&args) {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
