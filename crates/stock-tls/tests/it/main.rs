//! The member's transport TLS over loopback, through oss-transport's real server and client.

// ARITH: small offsets, lengths and instants in tests.
#![allow(clippy::arithmetic_side_effects, clippy::cast_possible_truncation)]

#[path = "../../src/test_certs.rs"]
mod certs;
mod loopback;
