fn main() {
    // Tauri does not rebuild the program when only its icon changes.
    println!("cargo:rerun-if-changed=icons");
    tauri_build::build()
}
