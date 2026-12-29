//! The output of a run.

pub mod badge;
pub mod compact;
pub mod deps;
pub mod error;
pub mod github;
pub mod human;
pub mod markdown;
pub mod mutants;
pub mod output;
pub mod part;
pub mod review;
pub mod sarif;
pub mod saved;
pub mod single;
pub mod visibility;

use std::collections::BTreeMap;

use fallow_report_protocol::GateOutcome;

use crate::report::RustGateName;

/// The human gate block of the parse gate, with the files that do not parse.
pub fn parse_human(gates: &BTreeMap<RustGateName, GateOutcome>) -> String {
    human::gates_block(gates)
}
