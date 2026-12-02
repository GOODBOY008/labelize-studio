fn main() {
    // The manifest pins the actual engine dependency; release automation changes
    // this exact field in its isolated build checkout, never the application.
    let manifest = std::fs::read_to_string("Cargo.toml").unwrap();
    let line = manifest
        .lines()
        .find(|l| l.starts_with("labelize = "))
        .unwrap();
    let version = line.split('"').nth(1).unwrap().trim_start_matches('=');
    println!("cargo:rustc-env=LABELIZE_ENGINE_VERSION={version}");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-env-changed=LABELIZE_ENGINE_REVISION");
    println!(
        "cargo:rustc-env=LABELIZE_ENGINE_REVISION={}",
        std::env::var("LABELIZE_ENGINE_REVISION").unwrap_or_else(|_| "1".into())
    );
}
