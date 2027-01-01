//! Everything MultiHarness does apart from drawing: running agent CLIs, asking
//! for approvals, git checkpoints and the chat history.

pub mod activity;
pub mod agent;
pub mod approval;
pub mod claude;
pub mod gate;
pub mod git;
pub mod guard;
pub mod plan;
pub mod process;
pub mod rpc;
pub mod store;
pub mod swarm;
pub mod transcript;
pub mod update;
pub mod workspace;
