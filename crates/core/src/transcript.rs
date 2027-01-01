//! What a chat shows, built up from the agent's events.

use serde::{Deserialize, Serialize};

use crate::agent::{AgentEvent, StepKind};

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
        AgentEvent::StepStarted { id, kind, label } => blocks.push(Block::Step {
            id: id.clone(),
            kind: *kind,
            label: label.clone(),
            ok: None,
            output: String::new(),
        }),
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
        AgentEvent::Finished(finished) if !finished.ok => blocks.push(Block::Note {
            text: finished.error.clone(),
            error: true,
        }),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
