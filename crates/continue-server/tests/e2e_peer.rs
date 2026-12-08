//! Cross-host peer session coordination E2E tests.
#![cfg(unix)]
mod common;
use common::*;
#[path = "support/peer_sessions.rs"]
mod peer_sessions_e2e;
