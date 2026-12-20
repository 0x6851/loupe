fn main() {
    #[cfg(target_os = "macos")]
    macos_build();
}

#[cfg(target_os = "macos")]
fn macos_build() {
    println!("cargo:rerun-if-changed=src/macos/bridge.m");
    let mut build = cc::Build::new();
    build
        .file("src/macos/bridge.m")
        .flag("-fobjc-arc")
        .flag("-Wall")
        .flag("-Wextra");
    if std::env::var_os("MACOSX_DEPLOYMENT_TARGET").is_none() {
        build.flag("-mmacosx-version-min=11.0");
    }
    build.compile("loupe_menubar_bridge");
    println!("cargo:rustc-link-lib=framework=Cocoa");
    println!("cargo:rustc-link-lib=framework=UserNotifications");
}
