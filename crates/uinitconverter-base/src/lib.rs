//! What every uinitconverter crate shares: unit file parsing and loading,
//! uinitconverter.conf and the programs it names, the per-unit state files, the generated database's index,
//! and the fd store protocol.

pub mod acceptspec;
pub mod calendar;
pub mod config;
#[cfg(test)]
mod fake_store;
pub mod fdstore;
pub mod genout;
pub mod index;
pub mod inotify;
pub mod keyvalue;
pub mod loader;
pub mod mountunit;
pub mod owndir;
pub mod pathspec;
pub mod servicedir;
pub mod snapshot;
pub mod state;
pub mod timerspec;
pub mod tools;
pub mod unit;
pub mod util;
