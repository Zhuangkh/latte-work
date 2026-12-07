use std::{io, path::PathBuf};

pub const PATH_SYNTAX: latte_work_protocol::PathSyntax = latte_work_protocol::PathSyntax::Posix;

pub fn provider_directory(state: &std::path::Path) -> io::Result<PathBuf> {
    Ok(state.to_owned())
}
pub fn launch_directory(settings: &std::path::Path) -> PathBuf {
    settings.to_owned()
}

pub fn default_state_dir() -> io::Result<PathBuf> {
    state_under_home(&latte_work_platform::dirs::home_dir()?)
}

pub fn state_under_home(home: &std::path::Path) -> io::Result<PathBuf> {
    let root = home.join(".latte/continue");
    std::fs::create_dir_all(root.parent().unwrap())?;
    let directory = latte_work_platform::fs::PrivateDir::prepare(&root)?;
    Ok(directory.path().join("data"))
}
