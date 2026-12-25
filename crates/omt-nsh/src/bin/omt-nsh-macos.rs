//! Finder does not inherit the development PATH. Replace this process with
//! the NSH host after putting the bundle's own helpers first in its search path.
use std::{env, io, os::unix::process::CommandExt, process::Command};

fn main() -> io::Result<()> {
    let mut bin = env::current_exe()?;
    bin.pop();
    let path = env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
    let search = env::join_paths(std::iter::once(bin.clone()).chain(env::split_paths(&path)))
        .map_err(io::Error::other)?;
    Err(Command::new(bin.join("nsh-host"))
        .args(env::args_os().skip(1))
        .env("PATH", search)
        .exec())
}
