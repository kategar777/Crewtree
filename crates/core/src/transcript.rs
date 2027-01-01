//! What a chat shows, built up from the agent's events.

use serde::{Deserialize, Serialize};

use crate::agent::{Access, AgentEvent, StepKind};
use crate::guard::Stale;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Block {
    User {
        text: String,
    },
    Text {
        text: String,
        /// Still being written.
        #[serde(skip)]
        open: bool,
    },
    Step {
        id: String,
        kind: StepKind,
        label: String,
        /// `None` while it runs.
        ok: Option<bool>,
        #[serde(default)]
        output: String,
        /// Whether it was allowed to run. `None` if nothing had to decide.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        access: Option<Access>,
    },
    /// A line from MultiHarness itself, such as why a run failed.
    Note {
        text: String,
        error: bool,
    },
}

/// Adds one event to the blocks. Events with nothing to show are ignored.
pub fn apply(blocks: &mut Vec<Block>, event: &AgentEvent) {
    let writing = matches!(blocks.last(), Some(Block::Text { open: true, .. }));
    match event {
        AgentEvent::TextDelta(delta) => match blocks.last_mut() {
            Some(Block::Text { text, open: true }) => text.push_str(delta),
            _ => blocks.push(Block::Text {
                text: delta.clone(),
                open: true,
            }),
        },
        AgentEvent::TextDone(full) => {
            let done = Block::Text {
                text: full.clone(),
                open: false,
            };
            match blocks.last_mut() {
                Some(last) if writing => *last = done,
                _ => blocks.push(done),
            }
        }
        AgentEvent::StepStarted { id, kind, label } => start_step(blocks, id, *kind, label),
        AgentEvent::StepDone { id, ok, output } => {
            let step = blocks.iter_mut().rev().find_map(|block| match block {
                Block::Step {
                    id: other,
                    ok: state,
                    output: text,
                    ..
                } if other == id => Some((state, text)),
                _ => None,
            });
            if let Some((state, text)) = step {
                *state = Some(*ok);
                text.clone_from(output);
            }
        }
        AgentEvent::Gated { id, access } => gate_step(blocks, id, *access),
        AgentEvent::Stale(stale) => {
            let note = stale_note(stale);
            if blocks.last() != Some(&note) {
                blocks.push(note);
            }
        }
        AgentEvent::Finished(finished) if !finished.ok => blocks.push(Block::Note {
            text: finished.error.clone(),
            error: true,
        }),
        _ => {}
    }
}

fn new_step(id: &str, kind: StepKind, label: &str, access: Option<Access>) -> Block {
    Block::Step {
        id: id.into(),
        kind,
        label: label.into(),
        ok: None,
        output: String::new(),
        access,
    }
}

/// Fills in the placeholder left by an earlier decision, or adds the step.
fn start_step(blocks: &mut Vec<Block>, id: &str, kind: StepKind, label: &str) {
    let placeholder = blocks.iter_mut().rev().find_map(|block| match block {
        Block::Step {
            id: other,
            kind: old_kind @ StepKind::Other,
            label: old_label,
            access: Some(_),
            ..
        } if other == id && old_label.is_empty() => Some((old_kind, old_label)),
        _ => None,
    });
    match placeholder {
        Some((old_kind, old_label)) => {
            *old_kind = kind;
            *old_label = label.into();
        }
        None => blocks.push(new_step(id, kind, label, None)),
    }
}

/// Records the decision on the newest step with this ID. It may come before
/// the step itself.
fn gate_step(blocks: &mut Vec<Block>, id: &str, access: Access) {
    let state = blocks.iter_mut().rev().find_map(|block| match block {
        Block::Step {
            id: other,
            access: state,
            ..
        } if other == id => Some(state),
        _ => None,
    });
    match state {
        Some(state) => *state = Some(access),
        None => blocks.push(new_step(id, StepKind::Other, "", Some(access))),
    }
}

fn stale_note(stale: &Stale) -> Block {
    let (what, names) = if stale.files.is_empty() {
        ("there are new commits", stale.commits.join(", "))
    } else {
        let paths: Vec<&str> = stale.files.iter().map(|file| file.path.as_str()).collect();
        ("files changed", paths.join(", "))
    };
    Block::Note {
        text: format!(
            "{}: a write was blocked because {what}: {names}",
            stale.code
        ),
        error: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guard::{STALE, StaleFile};

    #[test]
    fn deltas_grow_one_block_until_it_is_done() {
        let mut blocks = Vec::new();
        apply(&mut blocks, &AgentEvent::TextDelta("Hel".into()));
        apply(&mut blocks, &AgentEvent::TextDelta("lo".into()));
        apply(&mut blocks, &AgentEvent::TextDone("Hello".into()));
        apply(&mut blocks, &AgentEvent::TextDone("Again".into()));
        assert_eq!(blocks.len(), 2);
        assert!(matches!(&blocks[0], Block::Text { text, open: false } if text == "Hello"));
    }

    fn started(id: &str) -> AgentEvent {
        AgentEvent::StepStarted {
            id: id.into(),
            kind: StepKind::Command,
            label: "ls".into(),
        }
    }

    fn gated(id: &str, access: Access) -> AgentEvent {
        AgentEvent::Gated {
            id: id.into(),
            access,
        }
    }

    fn stale(paths: &[&str], commits: &[&str]) -> AgentEvent {
        AgentEvent::Stale(Stale {
            code: STALE.into(),
            base: "base".into(),
            files: paths
                .iter()
                .map(|path| StaleFile {
                    status: 'M',
                    path: (*path).into(),
                })
                .collect(),
            commits: commits.iter().map(|commit| (*commit).into()).collect(),
        })
    }

    #[test]
    fn a_decision_marks_the_newest_step_with_its_id() {
        let mut blocks = Vec::new();
        apply(&mut blocks, &started("a"));
        apply(&mut blocks, &started("a"));
        apply(&mut blocks, &gated("a", Access::PendingApproval));
        apply(&mut blocks, &gated("a", Access::Approved));
        assert_eq!(
            blocks,
            [
                new_step("a", StepKind::Command, "ls", None),
                new_step("a", StepKind::Command, "ls", Some(Access::Approved)),
            ]
        );
    }

    #[test]
    fn a_decision_before_its_step_makes_one_block() {
        let mut blocks = Vec::new();
        apply(&mut blocks, &gated("a", Access::Blocked));
        apply(&mut blocks, &started("a"));
        assert_eq!(
            blocks,
            [new_step(
                "a",
                StepKind::Command,
                "ls",
                Some(Access::Blocked)
            )]
        );
    }

    #[test]
    fn a_stale_write_is_noted_once() {
        let mut blocks = Vec::new();
        apply(&mut blocks, &stale(&["a", "b"], &[]));
        apply(&mut blocks, &stale(&["a", "b"], &[]));
        apply(&mut blocks, &stale(&[], &["c1"]));
        let note = |text: &str| Block::Note {
            text: text.into(),
            error: true,
        };
        assert_eq!(
            blocks,
            [
                note("STALE_WORKING_TREE: a write was blocked because files changed: a, b"),
                note("STALE_WORKING_TREE: a write was blocked because there are new commits: c1"),
            ]
        );
    }

    #[test]
    fn steps_saved_without_access_still_load() {
        let kind = serde_json::to_string(&StepKind::Other).unwrap();
        let old = format!(r#"{{"type":"step","id":"a","kind":{kind},"label":"x","ok":true}}"#);
        let block: Block = serde_json::from_str(&old).unwrap();
        assert!(matches!(block, Block::Step { access: None, .. }));
        assert!(!serde_json::to_string(&block).unwrap().contains("access"));
    }
}
