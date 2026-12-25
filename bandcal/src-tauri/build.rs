fn main() {
    // sqlx::migrate! bemerkt neue Migrationsdateien nicht von selbst.
    println!("cargo:rerun-if-changed=migrations");
    tauri_build::build()
}
