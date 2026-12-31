//! The local source of assigned Mail: who an assignment belongs to, and how far
//! its notices got.

pub(in crate::mail_address) mod checks;
pub(crate) mod index;
pub(in crate::mail_address) mod progress;
pub(crate) mod service;
pub(crate) mod task;
pub(crate) mod tool;
