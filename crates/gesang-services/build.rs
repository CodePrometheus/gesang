//! Tracks schema changes for reproducible builds.

fn main() {
    println!("cargo::rerun-if-changed=migrations-sqlite");
}
