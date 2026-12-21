//! Model gateway contracts: providers, structured output, budgets and the ledger.
//! Transports live in adapters; this module has no HTTP or SQL.

mod budget;
mod checkpoint;
mod contract;
mod gateway;
mod route_plan;
mod router;
mod structured;

pub use budget::*;
pub use checkpoint::*;
pub use contract::*;
pub use gateway::*;
pub use route_plan::*;
pub use router::*;
pub use structured::{parse_output, repair_messages};
