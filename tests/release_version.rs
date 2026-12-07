use std::process::Command;

fn run(cargo: &str, tags: &[&str]) -> std::process::Output {
    Command::new("bash")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/.github/next-version.sh"))
        .arg(cargo)
        .args(tags)
        .output()
        .unwrap()
}

fn next(cargo: &str, tags: &[&str]) -> String {
    let out = run(cargo, tags);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

#[test]
fn picks_next_patch() {
    assert_eq!(next("0.2.0-dev", &[]), "0.2.0");
    assert_eq!(next("0.2.0-dev", &["v0.1.5", "v0.2.0", "v0.2.3", "v0.2.10"]), "0.2.11");
    assert_eq!(next("0.2.0-dev", &["v0.1.5", "v0.20.4", "v0.2.1-rc1"]), "0.2.0");
    assert_eq!(next("0.2.0", &["v0.2.0"]), "0.2.1");
    assert_eq!(next("1.4.0-dev+abc", &["v1.4.2"]), "1.4.3");
}

#[test]
fn rejects_version_without_major_minor() {
    let out = run("dev", &[]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("no MAJOR.MINOR in version 'dev'"), "{err}");
}
