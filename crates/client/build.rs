//! Системные библиотеки и ресурсы, которые нужны захватчику экрана из WebRTC.

// В build-скрипте окружение гарантировано cargo: рабочая папка и переменные есть всегда.
#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "окружение build-скрипта гарантировано cargo"
)]

use std::env;

fn main() {
    match env::var("CARGO_CFG_TARGET_OS").as_deref() {
        // На Linux захватчик экрана в libwebrtc содержит код портала PipeWire (Wayland): ему нужны
        // glib, gobject и gio, без них линковка падает на `g_dbus_*`. Их заголовки и так требует
        // webrtc-sys, так что пакеты разработки уже стоят.
        Ok("linux") => link_glib(),
        // На Windows захватчику нужен манифест совместимости: без него `GetVersionEx` отдаёт
        // программе «Windows 8», и Windows Graphics Capture для мониторов отбрасывается.
        // У Rust-программ манифеста нет, поэтому он лежит рядом и встраивается в исполняемый файл.
        Ok("windows") => embed_manifest(),
        _ => {}
    }
}

fn link_glib() {
    for library in ["glib-2.0", "gobject-2.0", "gio-2.0"] {
        pkg_config::probe_library(library)
            .expect("захватчику экрана на Linux нужны glib, gobject и gio (пакеты разработки)");
    }
}

fn embed_manifest() {
    let manifest = "windows.manifest";
    assert!(
        env::current_dir().unwrap().join(manifest).exists(),
        "рядом со сборкой нет {manifest}: манифест совместимости нужен захвату экрана на Windows"
    );
    println!("cargo:rerun-if-changed={manifest}");
    println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    let path = env::current_dir().unwrap().join(manifest);
    println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}", path.display());
}
