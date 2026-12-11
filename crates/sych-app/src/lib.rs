//! The `sych` command line: arguments, one command per subcommand and the services they
//! share. The binary in `bin/sych.rs` only parses arguments and dispatches.

pub mod analysis;
pub mod args;
pub mod backend;
pub mod command;
pub mod commands;
pub mod errors;

pub mod ci;
pub mod config;
pub mod eval;
pub mod fake;
pub mod followup;
pub mod handoff;
pub mod oneoff;
pub mod output;
pub mod probe;
pub mod quality;
pub mod render;
pub mod render_sarif;
pub mod report_view;
pub mod review;
pub mod schema_lint;
pub mod semantic;
pub mod server;
pub mod snapshot;
pub mod storage;
pub mod tour;
pub mod tour_reader;

pub use command::run_command;

/// The commit this reviewer was built from, or `unknown`.
pub const BUILD_COMMIT: &str = env!("SYCH_BUILD_COMMIT");
