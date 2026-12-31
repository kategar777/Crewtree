//! The commands and subagents a chat has run, built from the agent's events.

use std::time::{Duration, Instant};

use crate::agent::{AgentEvent, StepKind};

const NOTES: usize = 40;

#[derive(Clone, Debug)]
pub struct Task {
    /// The step that began it.
    pub id: String,
    pub label: String,
    /// The subagent's type; `None` for a command.
    pub agent: Option<String>,
    pub background: bool,
    /// `None` while it runs.
    pub ok: Option<bool>,
    /// What it has done, oldest first.
    pub notes: Vec<String>,
    pub output: String,
    started: Instant,
    took: Option<Duration>,
}

impl Task {
    fn new(id: &str, label: &str, agent: Option<String>, background: bool) -> Self {
        Self {
            id: id.to_owned(),
            label: label.to_owned(),
            agent,
            background,
            ok: None,
            notes: Vec::new(),
            output: String::new(),
            started: Instant::now(),
            took: None,
        }
    }

    pub fn elapsed(&self) -> Duration {
        self.took.unwrap_or_else(|| self.started.elapsed())
    }

    fn end(&mut self, ok: bool) {
        if self.ok.is_none() {
            self.ok = Some(ok);
            self.took = Some(self.started.elapsed());
        }
    }
}

fn find<'a>(tasks: &'a mut [Task], id: &str) -> Option<&'a mut Task> {
    tasks.iter_mut().rev().find(|task| task.id == id)
}

pub fn apply(tasks: &mut Vec<Task>, event: &AgentEvent) {
    match event {
        AgentEvent::StepStarted {
            id,
            kind: StepKind::Command,
            label,
        } => tasks.push(Task::new(id, label, None, false)),
        AgentEvent::TaskStarted {
            id,
            label,
            agent,
            background,
        } => match find(tasks, id) {
            Some(task) => task.background = *background,
            None => tasks.push(Task::new(id, label, agent.clone(), *background)),
        },
        AgentEvent::TaskNote { id, line } => {
            if let Some(task) = find(tasks, id)
                && task.notes.last() != Some(line)
            {
                task.notes.push(line.clone());
                if task.notes.len() > NOTES {
                    task.notes.remove(0);
                }
            }
        }
        AgentEvent::StepDone { id, ok, output } => {
            if let Some(task) = find(tasks, id) {
                task.output.clone_from(output);
                // A background task's step ends when it starts, not when it is done.
                if !task.background || !ok {
                    task.end(*ok);
                }
            }
        }
        AgentEvent::TaskDone { id, ok, summary } => {
            if let Some(task) = find(tasks, id) {
                if task.output.is_empty() || task.background {
                    task.output.clone_from(summary);
                }
                task.end(*ok);
            }
        }
        AgentEvent::Finished(finished) if !finished.ok => stop(tasks),
        _ => {}
    }
}

/// The process ended, so nothing is running any more.
pub fn stop(tasks: &mut [Task]) {
    for task in tasks {
        task.end(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_background_command_runs_past_its_step() {
        let mut tasks = Vec::new();
        apply(
            &mut tasks,
            &AgentEvent::StepStarted {
                id: "a".into(),
                kind: StepKind::Command,
                label: "sleep 3".into(),
            },
        );
        apply(
            &mut tasks,
            &AgentEvent::TaskStarted {
                id: "a".into(),
                label: "sleep".into(),
                agent: None,
                background: true,
            },
        );
        apply(
            &mut tasks,
            &AgentEvent::StepDone {
                id: "a".into(),
                ok: true,
                output: "started".into(),
            },
        );
        assert_eq!((tasks.len(), tasks[0].ok), (1, None));
        apply(
            &mut tasks,
            &AgentEvent::TaskDone {
                id: "a".into(),
                ok: true,
                summary: "exit 0".into(),
            },
        );
        assert_eq!(tasks[0].ok, Some(true));
        assert_eq!(tasks[0].output, "exit 0");
    }
}
