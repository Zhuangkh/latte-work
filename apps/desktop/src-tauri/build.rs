fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        cc::Build::new()
            .file("src/macos_quit.m")
            .file("src/macos_browser.m")
            .file("src/macos_site_info.m")
            .file("src/macos_site_data.m")
            .flag("-fobjc-arc")
            .compile("latte_macos_quit");
        println!("cargo:rustc-link-arg=-ObjC");
        println!("cargo:rustc-link-lib=framework=Security");
        println!("cargo:rerun-if-changed=src/macos_quit.m");
        println!("cargo:rerun-if-changed=src/macos_browser.m");
        println!("cargo:rerun-if-changed=src/macos_site_info.m");
        println!("cargo:rerun-if-changed=src/macos_site_data.m");
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        // `tauri_build`'s default app manifest is embedded via `rustc-link-arg-bins`,
        // which omits `--lib` unit-test binaries even though `tauri-plugin-dialog`
        // imports `TaskDialogIndirect` from ComCtl32 v6. Omit the duplicate RC
        // manifest and embed ComCtl32 v6 across all bin and test targets via MSVC.
        tauri_build::try_build(
            tauri_build::Attributes::new()
                .windows_attributes(tauri_build::WindowsAttributes::new_without_app_manifest()),
        )
        .expect("failed to run tauri-build");
        println!(
            "cargo:rustc-link-arg=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'"
        );
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
    } else {
        tauri_build::build();
    }
}
