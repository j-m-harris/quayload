//! One-way folder sync from this computer to a phone over MTP.
//!
//! [`scan`] reads both sides, [`plan`] decides what to do without touching anything, and [`execute`] does it. [`session`]
//! joins them up for the command line and the interface, and [`progress`] tells both how it's going.

pub mod browse;
pub mod computer;
pub mod execute;
pub mod plan;
pub mod progress;
pub mod remove;
pub mod scan;
pub mod session;
pub mod state;
pub mod storage;
pub mod treemap;
pub mod usage;
