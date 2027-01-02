//! Plane-agnostic substrate for the ck-cerebellum organ.
//!
//! ck-cerebellum serves multiple execution planes that share one
//! motor-execution substrate. Every plane uses the SAME foundations — three-fact
//! bind identity, insulated health-v2, dispatch timing atomics and a monotonic
//! clock, principal default-deny, and configuration parsing — and none of those
//! foundations depends on a plane's technology.
//!
//! This crate is that shared substrate. Each plane's module crate vendors it
//! one-way: a plane depends on `cerebellum-core`, never the reverse. Keeping the
//! substrate in one place means the bind-identity policy, the health semantics,
//! the default-deny backstop, and the config surface are defined once and cannot
//! drift between the planes.
//!
//! # Why the plane-agnostic boundary is enforced mechanically
//!
//! The whole value of this crate is that it is provably plane-agnostic: no
//! execution-framework dependency and no plane-specific type may appear here.
//! If a plane's technology leaks in, the boundary is drawn wrong — the substrate
//! would quietly couple to one plane and could no longer be shared by the other.
//! Rather than assert this in a comment,
//! the crate carries tests (see `tests/plane_agnostic.rs`) that read this
//! crate's own manifest and source and fail if a forbidden plane dependency or
//! type appears. Extending those explicit forbidden lists is the intended way to
//! cover a new plane.

#![forbid(unsafe_code)]

pub mod action_result_line;
pub mod activity;
pub mod argument_check;
pub mod artifact_bytes;
pub mod backup_exclusion;
pub mod blocking_permits;
pub mod budgets;
pub mod call;
pub mod call_context;
pub mod call_queue;
pub mod clock;
pub mod config;
pub mod consent;
pub mod consent_ending;
pub mod dispatch;
pub mod dispatch_witness;
pub mod engram_catalog;
pub mod file_replace;
pub mod flat_dispatch;
pub mod flush_receipt;
pub mod format_floor;
pub mod health;
pub mod identity;
pub mod journal;
pub mod launch_nonce;
pub mod must_finish;
pub mod peer_route;
pub mod permission_feature;
pub mod person_wait;
pub mod platform_dirs;
pub mod principal;
pub mod private_content;
pub mod private_fs;
pub mod refusal_text;
pub mod reply_notes;
pub mod restore_note;
pub mod runtime;
pub mod scope_key;
pub mod serde_base64;
pub mod thread_entry;
pub mod vision;
pub mod wall_time;
