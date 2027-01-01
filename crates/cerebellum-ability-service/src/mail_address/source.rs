//! The local source of assigned Mail: who an assignment belongs to, and how far
//! its notices got.

pub(in crate::mail_address) mod checks;
pub mod index;
pub(in crate::mail_address) mod progress;
pub mod service;
pub mod task;
pub mod tool;
