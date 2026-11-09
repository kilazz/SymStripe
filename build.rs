use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=po/ru/LC_MESSAGES/SymStripe.po");
    println!("cargo:rerun-if-changed=ui");

    let manifest_dir =
        PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set"));
    let po_dir = manifest_dir.join("po");
    let config = slint_build::CompilerConfiguration::new()
        .with_bundled_translations(po_dir)
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);

    slint_build::compile_with_config("ui/appwindow.slint", config)
        .expect("Failed to compile Slint UI definitions");

    #[cfg(target_os = "windows")]
    winfsp::build::winfsp_link_delayload();
}
