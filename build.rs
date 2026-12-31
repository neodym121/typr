fn watch_dir(dir: &std::path::Path) {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                watch_dir(&path);
            } else {
                println!("cargo:rerun-if-changed={}", path.display());
            }
        }
    }
}

fn main() {
    // Common Controls v6 manifest for every target (the main window uses
    // TaskDialog APIs through Windows; tests that link the crate need it too).
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os == "windows" && target_env == "msvc" {
        let manifest =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("windows-app-manifest.xml");
        println!("cargo:rerun-if-changed={}", manifest.display());
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg=/MANIFESTINPUT:{}", manifest.display());
    }

    watch_dir(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui"));

    // The quick ask window (src/ask/native), drawn by Slint
    slint_build::compile("ui/ask.slint").expect("failed to compile ui/ask.slint");

    // The main window (src/main_window), compiled to its own Rust file
    // so ask::native keeps using slint::include_modules!() independently.
    let out_dir = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    slint_build::compile_with_output_path(
        "ui/main.slint",
        out_dir.join("main_ui.rs"),
        slint_build::CompilerConfiguration::default(),
    )
    .expect("failed to compile ui/main.slint");
}
