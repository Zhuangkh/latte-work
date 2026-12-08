//! Task Scheduler action for the Continue daemon. Keep the task running for
//! the server lifetime and propagate its exit status to Task Scheduler.
#![forbid(unsafe_code)]
#![windows_subsystem = "windows"]
use std::{
    env,
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Command, Stdio},
};

fn main() {
    let mut args = env::args_os().skip(1).map(PathBuf::from);
    let (Some(server), Some(state), None) = (args.next(), args.next(), args.next()) else {
        std::process::exit(2)
    };
    if !server.is_absolute()
        || !state.is_absolute()
        || !server
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("latte-continue-server.exe"))
    {
        std::process::exit(2);
    }
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let status = Command::new(server)
        .args(["serve", "--state-dir"])
        .arg(state)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    std::process::exit(status.ok().and_then(|s| s.code()).unwrap_or(1));
}
