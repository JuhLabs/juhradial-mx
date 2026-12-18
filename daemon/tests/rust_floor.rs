//! The installer builds the daemon with the user's cargo when that is new
//! enough and bootstraps a toolchain when it is not. "New enough" is
//! `MIN_CARGO_MINOR` in install.sh: the highest rust-version among the crates
//! the committed Cargo.lock pins for this platform.
//!
//! A dependency bump that raises it (zip 9.9.0 needs 1.89, notify 9.0.0 needs
//! 1.91) leaves CI green, because CI builds with a current toolchain. A user
//! whose cargo sits between the old floor and the new need then gets a cargo
//! error where the installer should have bootstrapped. This test turns such a
//! bump red until the floor moves with it.

use std::collections::HashSet;
use std::process::Command;

fn run(program: &str, args: &[&str]) -> Result<String, String> {
    let output = Command::new(program)
        .args(args)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .map_err(|error| format!("{program} did not start: {error}"))?;
    if !output.status.success() {
        return Err(format!("{program} {args:?}: {}", String::from_utf8_lossy(&output.stderr)));
    }
    Ok(String::from_utf8(output.stdout).expect("utf-8 output"))
}

#[test]
fn the_installers_rust_floor_covers_every_locked_crate() {
    let floor: u32 = include_str!("../../install.sh")
        .lines()
        .find_map(|line| line.strip_prefix("MIN_CARGO_MINOR="))
        .expect("install.sh sets MIN_CARGO_MINOR")
        .trim()
        .parse()
        .expect("MIN_CARGO_MINOR is a number");

    // Only what is built here: crates for other platforms are in the lockfile
    // too, and cargo would have to download them to read their manifests.
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
    let host = run(&rustc, &["-vV"])
        .expect("rustc -vV")
        .lines()
        .find_map(|line| line.strip_prefix("host: ").map(str::to_string))
        .expect("rustc -vV names the host");
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    // cargo reads the crates' manifests from its registry cache. A build with
    // no registry at hand (a packager's offline build) has nothing to check
    // against: this guard is for CI, where it must run.
    let metadata = match run(&cargo, &["metadata", "--locked", "--format-version", "1", "--filter-platform", &host]) {
        Ok(metadata) => metadata,
        Err(error) if std::env::var_os("CI").is_none() => {
            eprintln!("skipped, cargo metadata is not available here: {error}");
            return;
        }
        Err(error) => panic!("{error}"),
    };
    let metadata: serde_json::Value = serde_json::from_str(&metadata).expect("cargo metadata prints JSON");
    let resolved: HashSet<&str> = metadata["resolve"]["nodes"]
        .as_array()
        .expect("resolve.nodes")
        .iter()
        .filter_map(|node| node["id"].as_str())
        .collect();

    let mut too_new = Vec::new();
    for package in metadata["packages"].as_array().expect("packages") {
        let (Some(id), Some(rust_version)) = (package["id"].as_str(), package["rust_version"].as_str()) else {
            continue;
        };
        let mut parts = rust_version.split('.').map(|part| part.parse::<u32>().unwrap_or(0));
        let (major, minor) = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
        if resolved.contains(id) && (major > 1 || minor > floor) {
            too_new.push(format!(
                "{} {} needs Rust {rust_version}",
                package["name"].as_str().unwrap_or("?"),
                package["version"].as_str().unwrap_or("?")
            ));
        }
    }
    assert!(
        too_new.is_empty(),
        "install.sh accepts any cargo from 1.{floor} (MIN_CARGO_MINOR), but Cargo.lock pins crates that need more:\n  {}\n\
         Raise MIN_CARGO_MINOR, and the version in docs/installation.md, in the same change.",
        too_new.join("\n  ")
    );

    // The documented requirement is the installer's.
    let docs = include_str!("../../docs/installation.md");
    assert!(
        docs.matches(&format!("1.{floor}")).count() >= 3,
        "docs/installation.md does not name Rust 1.{floor} as the requirement in its three places"
    );
}
