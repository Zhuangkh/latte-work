use std::{env, path::PathBuf, process::Command};

fn main() {
    let source = "src/windows_daemon/task_host.rs";
    println!("cargo:rerun-if-changed={source}");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    // Ship the standalone server as one file. Only daemon install materializes
    // the GUI-subsystem task host, leaving the public CLI a console executable.
    let output = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("continue-task-host.exe");
    let status = Command::new(env::var_os("RUSTC").unwrap())
        .args([
            "--edition=2024",
            "-Dwarnings",
            "-Copt-level=s",
            "-Cpanic=abort",
            "-Cdebuginfo=0",
            "--target",
        ])
        .arg(env::var_os("TARGET").unwrap())
        .arg(source)
        .arg("-o")
        .arg(output)
        .status()
        .expect("compile the Windows Task Scheduler host");
    assert!(
        status.success(),
        "Windows Task Scheduler host compilation failed"
    );
}
