//! Release builds hold the web UI, so they're rebuilt when it changes. (Debug builds read it from disk.)

fn main() {
    if std::env::var("PROFILE").as_deref() == Ok("release") {
        println!("cargo::rerun-if-changed=ui/dist");
    } else {
        println!("cargo::rerun-if-changed=build.rs");
    }
}
