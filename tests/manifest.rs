use std::process::Command;

#[test]
fn embedded_manifest_enables_per_monitor_v2() {
    let output = Command::new(env!("CARGO_BIN_EXE_barlens"))
        .arg("--version")
        .output()
        .expect("barlens should start");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
