use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=../../.git/HEAD");
    println!("cargo:rerun-if-changed=../../.git/refs/heads/main");

    let count = Command::new("git")
        .args(["rev-list", "--count", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let short_sha = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let build_label = match (count, short_sha) {
        (Some(n), Some(sha)) => format!("Build {n} ({sha})"),
        (Some(n), None) => format!("Build {n}"),
        (None, Some(sha)) => format!("Build {sha}"),
        (None, None) => "Local build".to_string(),
    };
    println!("cargo:rustc-env=DOCK_BUILD_LABEL={build_label}");
}
