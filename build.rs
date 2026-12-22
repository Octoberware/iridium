use std::borrow::Cow;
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

    let git_hash = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|x| String::from_utf8(x.stdout).ok())
        .or_else(|| option_env!("").map(std::string::ToString::to_string));

    let ver_string = format!("{MAJOR}.{MINOR}.{PATCH}");

    let version: Cow<_> = match &git_hash {
        Some(git_hash) => {
            format!("{ver_string} ({})", git_hash.get(..8).unwrap_or_default()).into()
        }
        None => ver_string.into(),
    };

    println!("cargo:rustc-env=VERSION_AND_GIT_HASH={version}");
}
