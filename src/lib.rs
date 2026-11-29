//! Compares the HTTP 5xx rate of two Kubernetes Deployment revisions from
//! OpenTelemetry SERVER spans stored in IMBH.

pub mod cli;
#[cfg(feature = "kubernetes")]
pub mod cluster;
pub mod diagnosis;
pub mod domain;
pub mod imbh;
pub mod report;
pub mod send;
pub mod target;
pub mod trace;
pub mod verdict;
