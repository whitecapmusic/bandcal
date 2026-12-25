fn main() {
    // sqlx::migrate! bemerkt neue Migrationsdateien nicht von selbst.
    println!("cargo:rerun-if-changed=migrations");
    // Ohne diese Zeile bleibt nach einem Icon-Tausch das alte Icon in der exe.
    println!("cargo:rerun-if-changed=icons");
    tauri_build::build()
}
