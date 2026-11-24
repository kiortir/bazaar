//! Системные библиотеки, которые нужны захватчику экрана из WebRTC.

use std::env;

fn main() {
    // На Linux захватчик экрана в libwebrtc содержит код портала PipeWire (Wayland): ему нужны
    // glib, gobject и gio, без них линковка падает на `g_dbus_*`. Их заголовки и так требует
    // webrtc-sys, так что пакеты разработки уже стоят.
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        for library in ["glib-2.0", "gobject-2.0", "gio-2.0"] {
            pkg_config::probe_library(library)
                .expect("захватчику экрана на Linux нужны glib, gobject и gio (пакеты разработки)");
        }
    }
}
