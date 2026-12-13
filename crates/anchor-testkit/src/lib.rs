//! Test infrastructure for Anchor Download Manager: deterministic content, a chaos
//! HTTP server, and (later) a proxy and engine harness.

pub mod content;
pub mod server;

pub use content::{VerifyError, byte_at, fill, first_mismatch, generate_file, verify_file};
pub use server::{
    ChaosServer, GIB, Head, KIB, MIB, RangeLie, Ranges, RequestSnapshot, Resource, Stats,
};
