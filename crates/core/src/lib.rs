//! Everything MultiHarness does apart from drawing: running agent CLIs, asking
//! for approvals, git checkpoints and the chat history.

pub mod activity;
pub mod agent;
pub mod approval;
pub mod claude;
pub mod git;
pub mod process;
pub mod store;
pub mod transcript;
pub mod workspace;
