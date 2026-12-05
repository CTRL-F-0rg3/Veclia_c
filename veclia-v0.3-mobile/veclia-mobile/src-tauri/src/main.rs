// Punkt wejscia na desktopie (na Androidzie/iOS uzywany jest `run()` z lib.rs).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    veclia_mobile_lib::run()
}
