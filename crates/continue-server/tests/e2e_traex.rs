//! Traex adapter E2E tests.
#![cfg(unix)]
mod common;
use common::*;
#[path = "support/traex.rs"]
mod traex_e2e;
