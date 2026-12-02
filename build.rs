use std::env;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");

    // The Linux release packages already require glibc 2.39, which supports RELR.
    if env::var("PROFILE").as_deref() == Ok("release")
        && env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux")
        && env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu")
        && matches!(
            env::var("CARGO_CFG_TARGET_ARCH").as_deref(),
            Ok("x86_64" | "aarch64")
        )
    {
        println!("cargo::rustc-link-arg-bin=patchfolio=-Wl,-z,pack-relative-relocs");
    }
}
