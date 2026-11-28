fn main() {
    // Recompile embedded sqlx::migrate!() whenever a new migration SQL file is added.
    println!("cargo:rerun-if-changed=migrations");
}
