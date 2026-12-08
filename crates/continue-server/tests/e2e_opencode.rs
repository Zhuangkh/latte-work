//! OpenCode adapter E2E tests.
#![cfg(unix)]
mod common;
use common::*;
#[path = "support/opencode.rs"]
mod opencode_e2e;
