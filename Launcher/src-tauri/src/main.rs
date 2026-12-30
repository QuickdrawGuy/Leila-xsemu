#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    leila_lib::own_dlls_only();
    leila_lib::run()
}
