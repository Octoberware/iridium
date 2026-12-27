use std::borrow::Cow;
use std::path::Path;
use std::process::Command;

const VERSION: &str = include_str!("./VERSION");

const MAJOR: &str = env!("CARGO_PKG_VERSION_MAJOR");
const MINOR: &str = env!("CARGO_PKG_VERSION_MINOR");
const PATCH: &str = env!("CARGO_PKG_VERSION_PATCH");

fn main() {
    #[cfg(windows)]
    {
        let _ = embed_resource::compile("assets/windows/iridium.rc", embed_resource::NONE);
        windows_exe_info::versioninfo::link_cargo_env();
    }

    println!("cargo:rerun-if-changed=./VERSION");
    println!("cargo:rustc-env=VERSION={VERSION}");

    // Rebuild when HEAD moves (commit, checkout, reset), otherwise incremental
    // builds keep reporting the commit they were first built from. A missing
    // file would make Cargo rerun this script every time, so skip those.
    for file in ["HEAD", "logs/HEAD"] {
        if let Some(path) = git(&["rev-parse", "--git-path", file])
            && Path::new(&path).exists()
        {
            println!("cargo:rerun-if-changed={path}");
        }
    }

    let git_hash = git(&["rev-parse", "HEAD"])
        .or_else(|| option_env!("").map(std::string::ToString::to_string));

    let ver_string = format!("{MAJOR}.{MINOR}.{PATCH}");

    let version: Cow<_> = match &git_hash {
        Some(git_hash) => {
            format!("{ver_string} ({})", git_hash.get(..8).unwrap_or_default()).into()
        }
        None => ver_string.into(),
    };

    println!("cargo:rustc-env=VERSION_AND_GIT_HASH={version}");

    if let Some(short_hash) = git_hash.as_deref().and_then(|hash| hash.get(..8)) {
        println!("cargo:rustc-env=GIT_HASH={short_hash}");
    }
}

/// Trimmed output of a git command, or `None` if git or the repository is
/// missing (e.g. when building from a source archive)
fn git(args: &[&str]) -> Option<String> {
    Command::new("git")
        .args(args)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|output| output.trim().to_owned())
}
