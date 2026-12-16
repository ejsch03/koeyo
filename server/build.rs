fn main() {
    // `sqlx::migrate!` builds the migrations in, but cargo can't tell when one is added.
    println!("cargo:rerun-if-changed=migrations");
}
