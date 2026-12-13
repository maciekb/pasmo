use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=PASMO_GIT_COMMIT");
    // Release builders may supply the commit when building from a source archive.
    let commit = std::env::var("PASMO_GIT_COMMIT").ok().or_else(|| {
        let output = Command::new("git")
            .args(["rev-parse", "HEAD"])
            .output()
            .ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    });
    let commit =
        commit.filter(|s| (7..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit()));
    println!(
        "cargo:rustc-env=PASMO_BUILD_COMMIT={}",
        commit.as_deref().unwrap_or("unknown")
    );
    if let Ok(output) = Command::new("git")
        .args(["rev-parse", "--git-path", "HEAD"])
        .output()
        && output.status.success()
    {
        let path = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        println!("cargo:rerun-if-changed={path}");
        if let Ok(head) = std::fs::read_to_string(&path)
            && let Some(reference) = head.trim().strip_prefix("ref: ")
            && let Ok(output) = Command::new("git")
                .args(["rev-parse", "--git-path", reference])
                .output()
            && output.status.success()
        {
            println!(
                "cargo:rerun-if-changed={}",
                String::from_utf8_lossy(&output.stdout).trim()
            );
        }
    }
}
