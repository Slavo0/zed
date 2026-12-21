fn main() {
    // Embedded assets track files already known to rustc. Watch the folder
    // as well so new icons appear in incremental release builds.
    println!("cargo:rerun-if-changed=../../assets/icons");
}
