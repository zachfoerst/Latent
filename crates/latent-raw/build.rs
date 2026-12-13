//! Build script: locate LibRaw and compile the C++ shim that wraps its C++ API.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=cpp/latent_raw_shim.cpp");

    let probed = latent_build::probe("libraw", "libraw", "0.21", "LIBRAW");
    println!(
        "cargo:warning=latent-raw: linking LibRaw {} (pkg-config name `libraw`)",
        probed.version
    );

    let mut build = cc::Build::new();
    build.cpp(true);
    build.file("cpp/latent_raw_shim.cpp");
    build.flag_if_supported("-std=c++17");
    build.flag_if_supported("-Wall");
    build.flag_if_supported("-Wextra");
    build.flag_if_supported("-Wno-unused-parameter");
    // LibRaw is built with exceptions on; the shim catches everything at its own
    // boundary so nothing can escape into Rust.
    build.flag_if_supported("-fexceptions");
    build.opt_level(2);
    probed.add_include_to(&mut build);
    // Homebrew's libraw.pc advertises `<prefix>/include/libraw`, while other builds
    // advertise `<prefix>/include`. Add the parent too so that both layouts let the
    // shim write `#include <libraw.h>` regardless of which one pkg-config reported.
    if let Some(dir) = &probed.include_dir {
        if dir.file_name().map(|n| n == "libraw").unwrap_or(false) {
            if let Some(parent) = dir.parent() {
                build.include(parent);
            }
        }
    }
    build.compile("latent_raw_shim");
}
