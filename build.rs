//! Compiles in the commit being built (the image's `REVISION` build argument,
//! passed as `RIPSTACK_REVISION`), so `ripstack --version` shows it.

fn main() {
    println!("cargo::rerun-if-env-changed=RIPSTACK_REVISION");

    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let version = match std::env::var("RIPSTACK_REVISION") {
        Ok(revision) if !revision.is_empty() && revision != "unknown" => {
            let short: String = revision.chars().take(12).collect();
            format!("{version} ({short})")
        }
        _ => version,
    };
    println!("cargo::rustc-env=RIPSTACK_VERSION={version}");
}
