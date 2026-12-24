fn main() {
    // The manifest pins the actual engine dependency; release automation changes
    // this exact field in its isolated build checkout, never the application.
    let manifest = std::fs::read_to_string("Cargo.toml").unwrap();
    let line = manifest
        .lines()
        .find(|l| l.starts_with("labelize = "))
        .unwrap();
    let version = line.split('"').nth(1).unwrap().trim_start_matches('=');
    // A scheduled build of the legacy adapter may already own revision 1
    // for this SDK. Never let a bundled build alias an older package.
    let revisions: std::collections::BTreeMap<String, u32> =
        serde_json::from_str(include_str!("adapter-revisions.json")).unwrap();
    let minimum = revisions.get(version).copied().unwrap_or(1);
    let revision = std::env::var("LABELIZE_ENGINE_REVISION")
        .map(|s| s.parse::<u32>().expect("numeric adapter revision"))
        .unwrap_or(minimum);
    assert!(
        (minimum..=99999).contains(&revision),
        "invalid adapter revision for {version}"
    );
    println!("cargo:rustc-env=LABELIZE_ENGINE_VERSION={version}");
    println!("cargo:rerun-if-changed=adapter-revisions.json");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-env-changed=LABELIZE_ENGINE_REVISION");
    println!("cargo:rustc-env=LABELIZE_ENGINE_REVISION={revision}");
}
