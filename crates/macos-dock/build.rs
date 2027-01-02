use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=../../.git/HEAD");
    println!("cargo:rerun-if-changed=../../.git/refs/heads/main");

    let count = git(&["rev-list", "--count", "HEAD"]);
    let short_sha = git(&["rev-parse", "--short", "HEAD"]);
    let build_label = match (count, short_sha) {
        (Some(n), Some(sha)) => format!("Build {n} ({sha})"),
        (Some(n), None) => format!("Build {n}"),
        (None, Some(sha)) => format!("Build {sha}"),
        (None, None) => "Local build".to_string(),
    };
    println!("cargo:rustc-env=DOCK_BUILD_LABEL={build_label}");
}

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?.trim().to_string();
    (output.status.success() && !text.is_empty()).then_some(text)
}
