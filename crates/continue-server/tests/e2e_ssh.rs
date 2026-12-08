//! Real OpenSSH skills and transport E2E tests (run by `make test-ssh-skills`).
#![cfg(unix)]
mod common;
use common::*;
#[path = "support/ssh.rs"]
mod ssh_e2e;
