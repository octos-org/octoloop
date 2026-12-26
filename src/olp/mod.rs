//! OctoLoop tools in Rust (docs/OLP_CLI.md): the scripts under `scripts/`
//! move here one command at a time, with the command line, the output and
//! the exit codes unchanged. `board` is the one reader of the blackboard's
//! Markdown; every command shares it. `log` is the JSON Lines event log
//! that replaces that Markdown as the place data is kept.

pub mod answer;
pub mod append;
pub(crate) mod approval;
pub mod archive;
pub mod board;
pub mod capacity;
pub mod card;
pub mod cards;
pub mod client;
pub mod compact;
pub mod dashboard;
pub mod dispatch;
pub mod doctor;
pub mod duty;
pub mod evo;
pub mod evoharvest;
pub mod evolib;
pub mod evometrics;
pub mod evoretro;
pub(crate) mod execution;
pub mod forward;
mod frozen;
mod health;
pub mod import;
pub mod inbox;
pub mod init;
pub mod keepalive;
pub mod localpr;
pub mod log;
pub mod mdremote;
pub(crate) mod merge;
pub mod metrics;
pub(crate) mod notes;
mod ops;
pub mod outer;
pub mod outerwatch;
pub mod phase;
pub mod policy;
pub mod policy_status;
pub mod proc;
pub(crate) mod project;
pub(crate) mod protect;
pub(crate) mod reader;
mod reconcile;
pub mod relay;
pub mod render;
pub mod repo;
pub mod reviewcargo;
pub mod reviewclassify;
pub mod reviewevidence;
pub mod reviewmonitor;
pub mod reviewpeer;
pub mod reviewstate;
pub mod sentinel;
pub mod serve;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) mod session;
pub(crate) mod shadow;
pub mod stall;
pub(crate) mod subscriptions;
pub mod summary;
pub mod symptom;
mod system;
pub(crate) mod task;
pub(crate) mod transaction;
pub mod tune;
pub mod unit;
pub mod unithost;
pub(crate) mod watcher;
pub mod who;
