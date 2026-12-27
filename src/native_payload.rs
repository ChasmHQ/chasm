//! Locations of the native debugger executables bundled with Chasm.
//!
//! Development builds use this checkout's `native-debugger/target/<profile>`; installed
//! builds use their own payload. Neither path is taken from the opened workspace or PATH.

use std::path::{Path, PathBuf};

const CLI: &str = "chasm-native";
const WORKER: &str = "chasm-native-worker";

fn executable_name(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

/// The running program. macOS reports the path it was started by, so a link
/// such as `/usr/local/bin/chasm` has to be followed to find the payload.
pub(crate) fn current_exe() -> std::io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    if cfg!(windows) { Ok(exe) } else { exe.canonicalize() }
}

fn payload(exe: &Path, checkout: &Path, cargo_profile: &Path, name: &str) -> PathBuf {
    let bin = exe.parent().unwrap_or(exe);
    let canonical = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_owned());
    if canonical(bin).starts_with(canonical(cargo_profile)) {
        let profile = cargo_profile.file_name().unwrap_or_default();
        return checkout.join("native-debugger").join("target").join(profile).join(executable_name(name));
    }
    let directory = if cfg!(windows) {
        bin.join("native-debugger")
    } else {
        bin.parent().unwrap_or(bin).join("share/chasm/native-debugger/bin")
    };
    directory.join(executable_name(name))
}

/// `<target>/<profile>` of this build, also with a custom target dir. OUT_DIR is
/// `build/<package>-<hash>/out` in it, or `build/<package>/<hash>/out` with newer Cargo versions.
pub(crate) fn cargo_profile() -> &'static Path {
    profile_of(Path::new(env!("OUT_DIR")))
}

fn profile_of(out_dir: &Path) -> &Path {
    let build = out_dir.ancestors().find(|path| path.file_name().is_some_and(|name| name == "build"));
    build.and_then(Path::parent).expect("Cargo profile directory")
}

fn resolve(name: &str) -> std::io::Result<PathBuf> {
    let exe = current_exe()?;
    let checkout = Path::new(env!("CARGO_MANIFEST_DIR"));
    Ok(payload(&exe, checkout, cargo_profile(), name))
}

pub(crate) fn cli() -> std::io::Result<PathBuf> {
    resolve(CLI)
}

pub(crate) fn worker() -> std::io::Result<PathBuf> {
    resolve(WORKER)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_profile_folder_is_found_in_both_cargo_layouts() {
        for out in ["work/build/app/target/debug/build/chainsmith-0a1b/out", "work/build/app/target/debug/build/chainsmith/0a1b/out"] {
            assert_eq!(profile_of(Path::new(out)), Path::new("work/build/app/target/debug"), "{out}");
        }
        assert!(current_exe().unwrap().starts_with(cargo_profile()), "this test runs from the profile folder");
    }

    #[test]
    fn development_and_installed_paths_stay_outside_the_workspace() {
        let root = tempfile::tempdir().unwrap();
        let checkout = root.path().join("checkout");
        let profile = root.path().join("target/debug");
        let name = executable_name(CLI);
        assert_eq!(
            payload(&profile.join("deps/test"), &checkout, &profile, CLI),
            checkout.join("native-debugger/target/debug").join(&name),
        );
        let bin = root.path().join("install/bin");
        let directory = if cfg!(windows) {
            bin.join("native-debugger")
        } else {
            root.path().join("install/share/chasm/native-debugger/bin")
        };
        assert_eq!(payload(&bin.join("desktop"), &checkout, &profile, CLI), directory.join(name));
    }

    #[test]
    fn custom_profiles_and_similarly_named_directories_are_not_confused() {
        let root = tempfile::tempdir().unwrap();
        let checkout = root.path().join("workspace with spaces");
        let profile = root.path().join("custom target/profile-x");
        let worker = executable_name(WORKER);
        assert_eq!(
            payload(&profile.join("deps/test"), &checkout, &profile, WORKER),
            checkout.join("native-debugger/target/profile-x").join(&worker),
        );
        // A sibling whose name begins with the profile name is not a descendant.
        let installed_bin = root.path().join("custom target/profile-x-other");
        let expected = if cfg!(windows) {
            installed_bin.join("native-debugger")
        } else {
            root.path().join("custom target/share/chasm/native-debugger/bin")
        };
        assert_eq!(payload(&installed_bin.join("desktop"), &checkout, &profile, WORKER), expected.join(worker));
    }
}
