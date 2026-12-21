//! Compares the HTTP 5xx rate of two Kubernetes Deployment revisions from
//! OpenTelemetry SERVER spans stored in IMBH or ClickHouse.

pub mod aligned;
pub mod cli;
pub mod clickhouse;
#[cfg(feature = "kubernetes")]
pub mod cluster;
pub mod diagnosis;
pub mod domain;
pub mod imbh;
#[cfg(feature = "mcp")]
pub mod mcp;
#[cfg(feature = "policy")]
pub mod policy;
pub mod prometheus;
pub mod report;
pub mod rows;
pub mod send;
pub mod store;
pub mod target;
pub mod tempo;
pub mod trace;
pub mod verdict;

mod evidence;
pub mod input;
