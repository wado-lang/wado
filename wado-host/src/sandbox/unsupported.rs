//! A host with no backend: it cannot confine a child, so it offers no spawning.

use std::fs::File;
use std::io;
use std::os::fd::RawFd;
use std::path::PathBuf;

use super::{Availability, Command, Spawned};

pub(super) fn availability() -> Availability {
    Availability::Unsupported(format!(
        "{} cannot confine a child; under Windows, run wado in WSL2",
        std::env::consts::OS
    ))
}

pub(super) fn spawn(_command: &Command<'_>, _terminal: Option<RawFd>) -> io::Result<Spawned> {
    unreachable!("`sandbox::spawn` asserts availability first")
}

pub(super) fn descriptor_path(_file: &File) -> io::Result<PathBuf> {
    unreachable!("a granted directory is resolved only where a child can be confined")
}

pub(super) fn group_is_gone(_err: &io::Error) -> bool {
    unreachable!("no child was spawned to signal")
}

pub(super) fn settle(_group: libc::pid_t) {
    unreachable!("no child was spawned to continue")
}
