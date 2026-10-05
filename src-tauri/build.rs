fn main() {
    // Re-embed the browser UI whenever Vite produces new hashed assets.
    println!("cargo:rerun-if-changed=../dist");
    tauri_build::build()
}
