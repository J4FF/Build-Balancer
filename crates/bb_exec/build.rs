// The stand-in for the desktop (src/fake.rs) is in development builds only: a release cannot be
// told to use one.  (The development profile has debug assertions off, so there is no cfg of
// the compiler's own to go by.)
fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rustc-check-cfg=cfg(bb_fake_desk)");
    if std::env::var("PROFILE").is_ok_and(|p| p == "debug") {
        println!("cargo::rustc-cfg=bb_fake_desk");
    }
}
