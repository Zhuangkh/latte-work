//! Cursor adapter E2E tests.
#![cfg(unix)]
mod common;
use common::*;
#[path = "support/cursor.rs"]
mod cursor_e2e;
