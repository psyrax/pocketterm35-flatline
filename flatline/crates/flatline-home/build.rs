fn main() {
    // Embed fonts and images: the device must not depend on files next to the binary.
    // Translations (translations/<lang>/LC_MESSAGES/flatline-home.po) are compiled in too.
    let config = slint_build::CompilerConfiguration::new()
        .embed_resources(slint_build::EmbedResourcesKind::EmbedFiles)
        .with_bundled_translations("translations")
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    slint_build::compile_with_config("ui/home.slint", config).expect("ui/home.slint failed to compile");
    println!("cargo:rerun-if-changed=translations");
}
