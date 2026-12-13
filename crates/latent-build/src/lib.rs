//! Build-time helper for locating native libraries on macOS.
//!
//! Latent links two native libraries that are expected to come from Homebrew:
//! LibRaw and Little CMS 2. Both are found through `pkg-config`. This helper exists so
//! that the two `build.rs` files that need it do not each carry their own copy of the
//! same fallback logic, and so that a failure produces an actionable message naming the
//! `brew install` command instead of a bare "library not found".

use std::path::PathBuf;

/// Candidate Homebrew prefixes, in order of preference.
///
/// `pkg-config` normally finds these on its own when Homebrew's `bin` directory is on
/// `PATH`. They are listed here so that a build launched from an environment with a
/// minimal `PATH` (CI runners, Xcode build phases, CMake-driven builds) still works,
/// and so we can point `PKG_CONFIG_PATH` at the right directory ourselves.
const BREW_PREFIXES: &[&str] = &["/opt/homebrew", "/usr/local"];

/// Locate a library by its `pkg-config` name and emit the cargo link directives for it.
///
/// `brew_formula` is the Homebrew formula name used in the error message and to build
/// the fallback `PKG_CONFIG_PATH`. `min_version` is enforced by pkg-config.
///
/// Honours two overrides so a non-Homebrew install can be used without editing code:
/// * `<ENV>_LIB_DIR` — directory containing `lib<name>.dylib`
/// * `<ENV>_INCLUDE_DIR` — directory containing the headers
///
/// where `<ENV>` is the uppercased pkg-config name with `-` replaced by `_`
/// (for `lcms2`, that is `LCMS2_LIB_DIR`).
pub fn probe(pkg_name: &str, brew_formula: &str, min_version: &str, env_prefix: &str) -> Probed {
    let lib_override = std::env::var(format!("{env_prefix}_LIB_DIR")).ok().map(PathBuf::from);
    let inc_override = std::env::var(format!("{env_prefix}_INCLUDE_DIR"))
        .ok()
        .map(PathBuf::from);

    if let Some(lib_dir) = lib_override {
        println!("cargo:rustc-link-search=native={}", lib_dir.display());
        println!("cargo:rustc-link-lib=dylib={pkg_name}");
        println!("cargo:rerun-if-env-changed={env_prefix}_LIB_DIR");
        println!("cargo:rerun-if-env-changed={env_prefix}_INCLUDE_DIR");
        return Probed {
            include_dir: inc_override,
            version: format!("(override in {lib_dir:?})"),
        };
    }

    // Make sure pkg-config can see the Homebrew directories even with a minimal PATH.
    let extra_pc_path: Vec<String> = BREW_PREFIXES
        .iter()
        .map(|p| format!("{p}/lib/pkgconfig"))
        .collect();
    let mut joined = extra_pc_path.join(":");
    if let Ok(existing) = std::env::var("PKG_CONFIG_PATH") {
        if !existing.is_empty() {
            joined = format!("{existing}:{joined}");
        }
    }
    std::env::set_var("PKG_CONFIG_PATH", joined);

    let probe = pkg_config::Config::new()
        .atleast_version(min_version)
        // Emitted by hand below rather than by pkg-config, because Homebrew's
        // `libraw.pc` carries `Libs: -lraw -lstdc++ -Xpreprocessor -fopenmp` and Apple
        // removed libstdc++ from macOS years ago. Passing it through verbatim fails the
        // link with "library 'stdc++' not found".
        .cargo_metadata(false)
        .probe(pkg_name);

    let lib = match probe {
        Ok(lib) => lib,
        Err(e) => {
            panic!(
                "\n\
                 \n=== Latent build error ============================================\n\
                 Could not locate `{pkg_name}` (>= {min_version}) via pkg-config.\n\
                 \n\
                 pkg-config said: {e}\n\
                 \n\
                 On macOS install it with Homebrew:\n\
                 \n\
                 \x20    brew install {brew_formula}\n\
                 \n\
                 Or point the build at an existing install:\n\
                 \n\
                 \x20    {env_prefix}_LIB_DIR=/path/to/lib \\\n\
                 \x20    {env_prefix}_INCLUDE_DIR=/path/to/include \\\n\
                 \x20    cargo build\n\
                 ======================================================================\n"
            );
        }
    };

    for path in &lib.link_paths {
        println!("cargo:rustc-link-search=native={}", path.display());
    }
    for name in &lib.libs {
        if SKIP_LIBS.contains(&name.as_str()) {
            println!(
                "cargo:warning=latent-build: ignoring `-l{name}` from {pkg_name}.pc \
                 (not available on this platform; the C++ runtime is linked as libc++)"
            );
            continue;
        }
        println!("cargo:rustc-link-lib=dylib={name}");
    }
    for framework in &lib.frameworks {
        println!("cargo:rustc-link-lib=framework={framework}");
    }

    println!("cargo:rerun-if-env-changed={env_prefix}_LIB_DIR");
    println!("cargo:rerun-if-env-changed={env_prefix}_INCLUDE_DIR");
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");

    let version = if lib.version.is_empty() {
        "(version not reported by pkg-config)".to_string()
    } else {
        lib.version.clone()
    };

    Probed {
        include_dir: inc_override.or_else(|| lib.include_paths.first().cloned()),
        version,
    }
}

/// Libraries that pkg-config files advertise but that must not be passed to the linker
/// on Apple platforms.
const SKIP_LIBS: &[&str] = &["stdc++"];

/// What [`probe`] found, for the caller to use when compiling a shim.
#[derive(Debug)]
pub struct Probed {
    /// Include directory to add to a `cc::Build`, if one was resolved.
    pub include_dir: Option<PathBuf>,
    /// Version string, echoed into the build log so it can be recorded in docs.
    pub version: String,
}

impl Probed {
    /// Add the resolved include directory to a C/C++ build, if known.
    pub fn add_include_to<'a>(&self, build: &'a mut cc::Build) -> &'a mut cc::Build {
        if let Some(dir) = &self.include_dir {
            build.include(dir);
        }
        build
    }
}
