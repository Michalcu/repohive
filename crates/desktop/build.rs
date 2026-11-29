fn main() {
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent-dark".into())
        .with_bundled_translations(concat!(env!("CARGO_MANIFEST_DIR"), "/lang"))
        // One translation per text, whichever component shows it.
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    slint_build::compile_with_config("ui/main.slint", config).expect("Slint UI compilation failed");
    println!("cargo:rerun-if-changed=lang");
    println!("cargo:rerun-if-changed=../../packaging/update-key.pub");

    // Icon and metadata of the .exe, also when cross-compiling with mingw.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=../../packaging/icons/repohive.ico");
        let mut resource = winresource::WindowsResource::new();
        resource
            .set_icon("../../packaging/icons/repohive.ico")
            .set("ProductName", "RepoHive")
            .set("FileDescription", "RepoHive");
        resource
            .compile()
            .expect("Windows resource compilation failed");
    }
}
