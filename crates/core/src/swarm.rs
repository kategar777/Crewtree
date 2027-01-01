//! Swarm Mode. The chosen agent splits a message into subtasks, that many
//! workers look into them at once, and the agent then does the work with their
//! reports. Workers may only read, so they can't overwrite each other.

use std::sync::Arc;

use anyhow::Result;
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::agent::{
    Adapter, AgentEvent, AgentKind, Approvals, Cancel, Finished, Run, RunRequest, Totals,
};

pub const WORKERS: usize = 7;

pub struct Swarm {
    pub orchestrator: Arc<dyn Adapter>,
    /// The agents workers are started with, taken in turn. Not empty.
    pub workers: Vec<Arc<dyn Adapter>>,
    /// The orchestrator picks a worker for each subtask, instead of turns.
    pub auto: bool,
}

impl Adapter for Swarm {
    fn kind(&self) -> AgentKind {
        self.orchestrator.kind()
    }

    fn start(&self, mut request: RunRequest) -> Result<Run> {
        let (events, receiver) = mpsc::unbounded_channel();
        let (prompts, mut next) = mpsc::unbounded_channel::<String>();
        let cancel = Cancel::default();
        let stop = cancel.clone();
        let orchestrator = self.orchestrator.clone();
        let workers = self.workers.clone();
        let auto = self.auto;
        tokio::spawn(async move {
            let mut prompt = std::mem::take(&mut request.prompt);
            loop {
                if !prompt.is_empty() {
                    let message = answer(&orchestrator, &workers, auto, &request, &prompt, &events);
                    let outcome = tokio::select! {
                        // Dropping the message's future ends every process.
                        () = stop.cancelled() => Err("Cancelled".to_owned()),
                        () = events.closed() => return,
                        outcome = message => outcome,
                    };
                    let done = match outcome {
                        Ok((session, usage)) => {
                            request.session_id = session;
                            Finished {
                                ok: true,
                                error: String::new(),
                                usage,
                            }
                        }
                        Err(error) => Finished {
                            ok: false,
                            error,
                            usage: None,
                        },
                    };
                    let _ = events.send(AgentEvent::Finished(done));
                }
                prompt = tokio::select! {
                    () = stop.cancelled() => return,
                    next = next.recv() => match next {
                        Some(prompt) => prompt,
                        None => return,
                    },
                };
            }
        });
        Ok(Run {
            events: receiver,
            cancel,
            prompts,
        })
    }
}

struct Reply {
    text: String,
    session: Option<String>,
    usage: Option<Totals>,
}

fn add(a: Option<Totals>, b: Option<Totals>) -> Option<Totals> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.plus(b)),
        (a, b) => a.or(b),
    }
}

/// Runs one message on one agent. With `show`, its events reach the window.
async fn once(
    agent: &Arc<dyn Adapter>,
    request: RunRequest,
    show: Option<&mpsc::UnboundedSender<AgentEvent>>,
) -> Result<Reply, String> {
    let mut run = agent.start(request).map_err(|e| format!("{e:#}"))?;
    let mut reply = Reply {
        text: String::new(),
        session: None,
        usage: None,
    };
    while let Some(event) = run.events.recv().await {
        match event {
            AgentEvent::Finished(done) => {
                reply.usage = done.usage;
                return if done.ok { Ok(reply) } else { Err(done.error) };
            }
            AgentEvent::Started { session_id, model } => {
                reply.session = Some(session_id.clone());
                if let Some(show) = show {
                    let _ = show.send(AgentEvent::Started { session_id, model });
                }
            }
            AgentEvent::TextDone(text) => {
                reply.text.push_str(&text);
                if let Some(show) = show {
                    let _ = show.send(AgentEvent::TextDone(text));
                }
            }
            // A hidden run never gets permission.
            AgentEvent::Approval(ask) if show.is_none() => {
                let _ = ask.reply.send(crate::agent::Answer::Deny(String::new()));
            }
            event => {
                if let Some(show) = show {
                    let _ = show.send(event);
                }
            }
        }
    }
    Err("The agent stopped without a result".to_owned())
}

/// The subtasks in the planner's reply, made up to `WORKERS`, each with the
/// agent it asked for.
fn subtasks(plan: &str) -> Vec<(String, Option<String>)> {
    let array = plan.find('[').zip(plan.rfind(']'));
    let listed: Vec<serde_json::Value> = array
        .and_then(|(from, to)| plan.get(from..=to))
        .and_then(|json| serde_json::from_str(json).ok())
        .unwrap_or_default();
    let mut tasks: Vec<_> = listed
        .iter()
        .filter_map(|item| {
            let task = item.as_str().or(item["task"].as_str())?;
            let agent = item["agent"].as_str().map(str::to_owned);
            Some((task.to_owned(), agent))
        })
        .collect();
    let angles = [
        "Find the files and code this involves",
        "Work out the simplest design",
        "List the edge cases and ways it can fail",
        "Check the existing tests and what new ones are needed",
        "Look for security and data-loss risks",
        "Check the documentation that would need to change",
        "Review the likely change for mistakes",
    ];
    let missing = WORKERS.saturating_sub(tasks.len());
    tasks.extend(angles.iter().take(missing).map(|a| ((*a).to_owned(), None)));
    tasks.truncate(WORKERS);
    tasks
}

async fn answer(
    orchestrator: &Arc<dyn Adapter>,
    workers: &[Arc<dyn Adapter>],
    auto: bool,
    request: &RunRequest,
    prompt: &str,
    events: &mpsc::UnboundedSender<AgentEvent>,
) -> Result<(Option<String>, Option<Totals>), String> {
    let ask = |prompt: String, session: Option<String>, approvals| RunRequest {
        prompt,
        session_id: session,
        approvals,
        ..request.clone()
    };
    let shape = if auto {
        let names: Vec<_> = workers.iter().map(|w| w.kind().id()).collect();
        format!(
            "objects like {{\"task\": \"...\", \"agent\": \"...\"}}, choosing the \
             best agent for each from: {}",
            names.join(", ")
        )
    } else {
        "short strings".to_owned()
    };
    let plan = format!(
        "Split the task below into {WORKERS} independent things to investigate. \
         Reply with only a JSON array of {WORKERS} {shape}.\n\nTask: {prompt}"
    );
    let planned = once(
        orchestrator,
        ask(plan, request.session_id.clone(), Approvals::AlwaysDeny),
        None,
    )
    .await?;

    let mut running = JoinSet::new();
    for (index, (task, wanted)) in subtasks(&planned.text).into_iter().enumerate() {
        let chosen = wanted.and_then(|id| workers.iter().find(|w| w.kind().id() == id));
        let agent = chosen.unwrap_or(&workers[index % workers.len()]).clone();
        let id = format!("swarm-{index}");
        let _ = events.send(AgentEvent::TaskStarted {
            id: id.clone(),
            label: task.clone(),
            agent: Some(agent.kind().name().to_owned()),
            background: false,
        });
        let brief = format!(
            "You are one of {WORKERS} workers on a task. Only read; change nothing. \
             Report what you find in under 200 words.\n\nTask: {prompt}\n\nYour part: {task}"
        );
        let mut request = ask(brief, None, Approvals::AlwaysDeny);
        // The chosen model belongs to the orchestrator's CLI.
        request.model = None;
        running.spawn(async move {
            let reply = once(&agent, request, None).await;
            (id, task, reply)
        });
    }
    let mut reports = String::new();
    let mut usage = planned.usage;
    while let Some(joined) = running.join_next().await {
        let Ok((id, task, reply)) = joined else {
            continue;
        };
        let (ok, summary) = match reply {
            Ok(reply) => {
                usage = add(usage, reply.usage);
                reports.push_str(&format!("\n## {task}\n{}\n", reply.text));
                (true, reply.text)
            }
            Err(error) => (false, error),
        };
        let _ = events.send(AgentEvent::TaskDone { id, ok, summary });
    }

    let work = format!(
        "{prompt}\n\nReports from {WORKERS} workers who looked into this. \
         They can be wrong, so check what matters:\n{reports}"
    );
    let done = once(
        orchestrator,
        ask(work, planned.session, request.approvals),
        Some(events),
    )
    .await?;
    Ok((done.session, add(usage, done.usage)))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake;

    impl Adapter for Fake {
        fn kind(&self) -> AgentKind {
            AgentKind::Claude
        }

        fn start(&self, request: RunRequest) -> Result<Run> {
            let (events, receiver) = mpsc::unbounded_channel();
            let (prompts, _) = mpsc::unbounded_channel();
            let reply = if request.prompt.starts_with("Split") {
                r#"Here: ["a","b"]"#
            } else {
                "done"
            };
            let _ = events.send(AgentEvent::TextDone(reply.to_owned()));
            let _ = events.send(AgentEvent::Finished(Finished {
                ok: true,
                error: String::new(),
                usage: None,
            }));
            Ok(Run {
                events: receiver,
                cancel: Cancel::default(),
                prompts,
            })
        }
    }

    #[tokio::test]
    async fn seven_workers_report_then_the_agent_answers() {
        let swarm = Swarm {
            orchestrator: Arc::new(Fake),
            workers: vec![Arc::new(Fake)],
            auto: true,
        };
        let mut run = swarm
            .start(RunRequest {
                cwd: ".".into(),
                prompt: "Fix it".to_owned(),
                session_id: None,
                approvals: Approvals::AskFirst,
                model: None,
                ..RunRequest::default()
            })
            .unwrap();
        let (mut started, mut finished, mut replies) = (0, 0, Vec::new());
        while let Some(event) = run.events.recv().await {
            match event {
                AgentEvent::TaskStarted { .. } => started += 1,
                AgentEvent::TaskDone { ok, .. } => finished += usize::from(ok),
                AgentEvent::TextDone(text) => replies.push(text),
                AgentEvent::Finished(done) => {
                    assert!(done.ok);
                    break;
                }
                _ => {}
            }
        }
        assert_eq!((started, finished), (WORKERS, WORKERS));
        assert_eq!(replies, ["done"]);
    }
}
