use std::{
    collections::BTreeMap,
    io::Write,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use super::{
    Message, Outcome, agent_name, git, git_at, io_error, json_string, line, lock_file,
    project_path, require_branch, require_clean,
};

const STATE_REF: &str = "refs/heads/dibs-state";
/// The branch's name before the tool was renamed.
const OLD_STATE_REF: &str = "refs/heads/apm-state";
const STATE_CACHE: &str = "refs/apm/github/state";
const BASE_CACHE: &str = "refs/apm/github/base";
const HELP: &str = "GitHub mode (uses Git remote origin)
  init [BRANCH]
  attach AGENT
  claim AGENT PATH
  claims
  release AGENT PATH
  send AGENT MESSAGE [--to AGENT]
  inbox AGENT [--after ID] [--limit COUNT] [--wait]
  sync AGENT
  publish AGENT";

pub(super) fn dispatch(args: &[&str]) -> Option<Outcome<()>> {
    let ["github", args @ ..] = args else { return None };
    Some(run(args))
}

fn git_input(args: &[&str], input: &[u8]) -> Outcome<String> {
    let mut child = Command::new("git")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(io_error)?;
    let written = child.stdin.take().ok_or("Missing Git input.")?.write_all(input);
    let output = child.wait_with_output().map_err(io_error)?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim_end().to_string());
    }
    written.map_err(io_error)?;
    String::from_utf8(output.stdout).map_err(|_| "Git output was not UTF-8.".into())
}

fn oid(args: &[&str]) -> Outcome<String> {
    Ok(line(&git(args)?).to_owned())
}

fn blob(data: &str) -> Outcome<String> {
    Ok(line(&git_input(&["hash-object", "-w", "--stdin"], data.as_bytes())?).to_owned())
}

fn fetch(source: &str, destination: &str) -> Outcome<String> {
    git(&["fetch", "--no-tags", "--no-write-fetch-head", "origin", &format!("+{source}:{destination}")])?;
    oid(&["rev-parse", "--verify", destination])
}

/// Copies claims and messages made under the old name to the new branch.
fn adopt_old_state() -> Outcome<()> {
    let absent = |name| git(&["ls-remote", "--refs", "origin", name]).map(|found| found.is_empty());
    if !absent(STATE_REF)? || absent(OLD_STATE_REF)? {
        return Ok(());
    }
    let head = fetch(OLD_STATE_REF, STATE_CACHE)?;
    let copy = format!("{head}:{STATE_REF}");
    let pushed = git(&["push", &format!("--force-with-lease={STATE_REF}:"), "origin", &copy]);
    // Another agent may have copied it first.
    if absent(STATE_REF)? {
        pushed?;
    }
    Ok(())
}

struct State {
    head: Option<String>,
    entries: BTreeMap<String, String>,
}

impl State {
    fn fetch() -> Outcome<Self> {
        adopt_old_state()?;
        let head = fetch(STATE_REF, STATE_CACHE)?;
        let records = git(&["ls-tree", "-z", &head])?;
        let mut entries = BTreeMap::new();
        for record in records.split_terminator('\0') {
            let (metadata, name) = record.split_once('\t').ok_or("Invalid Dibs state tree.")?;
            let id = metadata.strip_prefix("100644 blob ").ok_or("Invalid Dibs state entry.")?;
            entries.insert(name.to_owned(), id.to_owned());
        }
        Ok(Self { head: Some(head), entries })
    }

    fn get(&self, name: &str) -> Outcome<String> {
        let id = self.entries.get(name).ok_or("Missing Dibs state record.")?;
        git(&["cat-file", "blob", id])
    }

    fn set(&mut self, name: String, data: &str) -> Outcome<()> {
        self.entries.insert(name, blob(data)?);
        Ok(())
    }

    fn commit(&self, message: &str) -> Outcome<String> {
        let tree: String = self.entries.iter().map(|(name, id)| {
            format!("100644 blob {id}\t{name}\n")
        }).collect();
        let tree = git_input(&["mktree"], tree.as_bytes())?;
        let mut args = vec!["commit-tree", line(&tree), "-m", message];
        if let Some(head) = &self.head {
            args.extend(["-p", head]);
        }
        oid(&args)
    }

    fn push(&self, next: &str, project: Option<(&str, &str, &str)>) -> Outcome<()> {
        let lease = format!("--force-with-lease={STATE_REF}:{}", self.head.as_deref().unwrap_or(""));
        let state = format!("{next}:{STATE_REF}");
        if let Some((source, destination, expected)) = project {
            let project = format!("{source}:{destination}");
            let source_lease = format!("--force-with-lease={destination}:{expected}");
            git(&["push", "--atomic", &lease, &source_lease, "origin", &state, &project])?;
        } else {
            git(&["push", &lease, "origin", &state])?;
        }
        Ok(())
    }

    fn base(&self) -> Outcome<String> {
        let branch = self.get("branch.txt")?;
        let reference = format!("refs/heads/{}", line(&branch));
        git(&["check-ref-format", &reference])?;
        if reference == STATE_REF {
            return Err("The Dibs state branch cannot be the project branch.".into());
        }
        Ok(reference)
    }

    fn claims(&self) -> Outcome<Vec<(String, String, String)>> {
        let mut claims = Vec::new();
        for name in self.entries.keys().filter(|name| name.starts_with("claim-")) {
            let record = self.get(name)?;
            let (owner, path) = record.split_once('\n').ok_or("Invalid claim record.")?;
            agent_name(owner)?;
            project_path(path)?;
            claims.push((name.clone(), owner.to_owned(), path.to_owned()));
        }
        Ok(claims)
    }
}

fn initialize(branch: &str) -> Outcome<()> {
    let base = format!("refs/heads/{branch}");
    git(&["check-ref-format", &base])?;
    adopt_old_state()?;
    if base == STATE_REF {
        return Err("Choose a project branch other than dibs-state.".into());
    }
    if !git(&["ls-remote", "--refs", "origin", STATE_REF])?.is_empty() {
        let state = State::fetch()?;
        if state.base()? != base {
            return Err(format!("Dibs already uses {}.", state.base()?));
        }
        println!("Dibs state is active on origin/dibs-state.");
        return Ok(());
    }
    fetch(&base, BASE_CACHE)?;
    let mut state = State { head: None, entries: BTreeMap::new() };
    state.set("branch.txt".into(), &format!("{branch}\n"))?;
    state.set("README.md".into(), "# Dibs shared state\n\nThis branch is managed by Dibs. Each claim record contains an owner and one project-relative path. Each message is stored as its own record. All repository readers can read the branch and its history.\n")?;
    let next = state.commit("Initialize shared Dibs state")?;
    state.push(&next, None)?;
    println!("Initialized origin/dibs-state.");
    Ok(())
}

fn paths_overlap(left: &str, right: &str) -> bool {
    left == right
        || left.strip_prefix(right).is_some_and(|suffix| suffix.starts_with('/'))
        || right.strip_prefix(left).is_some_and(|suffix| suffix.starts_with('/'))
}

fn record_name(file: &str) -> Outcome<String> {
    let id = git_input(&["hash-object", "--stdin"], file.as_bytes())?;
    Ok(format!("claim-{}.txt", line(&id)))
}

fn message_id(name: &str) -> Option<u64> {
    name.strip_prefix("message-")?.strip_suffix(".txt")?.parse().ok()
}

fn agent_branch(agent: &str) -> String {
    format!("apm-github/{agent}")
}

fn require_workspace(agent: &str) -> Outcome<()> {
    let root = oid(&["rev-parse", "--show-toplevel"])?;
    require_branch(&root, &format!("refs/heads/{}", agent_branch(agent)))
}

fn require_no_pending_change(base: &str, file: &str) -> Outcome<()> {
    let status = git(&["--literal-pathspecs", "status", "--porcelain", "--untracked-files=all", "--", file])?;
    let pending = git(&["--literal-pathspecs", "diff", "--name-only", &format!("{base}...HEAD"), "--", file])?;
    if !status.is_empty() || !pending.is_empty() {
        return Err(format!("Publish or discard pending changes to {file} before releasing its claim."));
    }
    Ok(())
}

fn update(args: &[&str]) -> Outcome<()> {
    for _ in 0..5 {
        let mut state = State::fetch()?;
        let (summary, success) = match args {
            ["claim", agent, file] => {
                project_path(file)?;
                for (_, owner, claimed) in state.claims()? {
                    if &claimed == file && &owner == agent {
                        println!("Claimed {}.", json_string(file));
                        return Ok(());
                    }
                    if paths_overlap(&claimed, file) {
                        return Err(format!("{claimed} is claimed by {owner}."));
                    }
                }
                state.set(record_name(file)?, &format!("{agent}\n{file}"))?;
                ("Claim project file", format!("Claimed {}.", json_string(file)))
            }
            ["release", agent, file] => {
                project_path(file)?;
                let name = record_name(file)?;
                let record = state.get(&name)?;
                if record != format!("{agent}\n{file}") {
                    return Err("Only the current owner can release that file.".into());
                }
                let base = fetch(&state.base()?, BASE_CACHE)?;
                require_no_pending_change(&base, file)?;
                state.entries.remove(&name);
                ("Release project file", format!("Released {}.", json_string(file)))
            }
            ["send", agent, body, ..] => {
                let recipient = args.get(4).copied().unwrap_or("");
                if !recipient.is_empty() {
                    agent_name(recipient)?;
                }
                if body.trim().is_empty() || body.len() > 16_000 || body.contains('\0') {
                    return Err("Messages must contain 1–16,000 UTF-8 bytes and no NUL bytes.".into());
                }
                let id = state.entries.keys().filter_map(|name| message_id(name)).max().unwrap_or(0)
                    .checked_add(1).ok_or("Message IDs exhausted.")?;
                state.set(format!("message-{id:020}.txt"), &format!("{agent}\n{recipient}\n{body}"))?;
                ("Send Dibs message", id.to_string())
            }
            _ => return Err(HELP.into()),
        };
        let next = state.commit(summary)?;
        match state.push(&next, None) {
            Ok(()) => {
                println!("{success}");
                return Ok(());
            }
            Err(error) => {
                let current = State::fetch()?;
                let current_head = current.head.as_deref().ok_or("Missing shared state.")?;
                if oid(&["merge-base", &next, current_head])? == next {
                    println!("{success}");
                    return Ok(());
                }
                if current.head == state.head {
                    return Err(error);
                }
            }
        }
    }
    Err("Dibs state changed repeatedly. Retry the command.".into())
}

fn inbox(common_dir: &str, agent: &str, mut options: &[&str]) -> Outcome<()> {
    let (mut cursor, mut limit, mut wait) = (None, None, false);
    while !options.is_empty() {
        options = match options {
            ["--after", id, rest @ ..] if cursor.is_none() => {
                cursor = Some(id.parse::<u64>().map_err(|_| "Expected a nonnegative message ID.")?);
                rest
            }
            ["--limit", count, rest @ ..] if limit.is_none() => {
                let count = count.parse::<usize>().map_err(|_| "Expected a limit from 1 to 200.")?;
                if !(1..=200).contains(&count) {
                    return Err("Expected a limit from 1 to 200.".into());
                }
                limit = Some(count);
                rest
            }
            ["--wait", rest @ ..] if !wait => {
                wait = true;
                rest
            }
            _ => return Err(HELP.into()),
        };
    }
    let mut cursor = cursor.unwrap_or(0);
    let limit = limit.unwrap_or(5);
    let started = Instant::now();
    loop {
        let state = {
            let _lock = lock_file(&format!("{common_dir}/apm-github.lock"))?;
            State::fetch()?
        };
        let mut shown = 0;
        for name in state.entries.keys() {
            let Some(id) = message_id(name).filter(|id| *id > cursor) else { continue };
            cursor = id;
            let record = state.get(name)?.replacen('\n', "\0", 2);
            let message = Message::parse(&record)?;
            if message.visible_to(agent) {
                let recipient = if message.recipient.is_empty() { "null".into() } else { json_string(message.recipient) };
                println!("{{\"id\":{id},\"sender\":{},\"recipient\":{recipient},\"body\":{}}}",
                    json_string(message.sender), json_string(message.body));
                shown += 1;
                if shown == limit { break; }
            }
        }
        if shown > 0 || !wait || started.elapsed() >= Duration::from_secs(60) {
            return Ok(());
        }
        thread::sleep(Duration::from_secs(3));
    }
}

fn workspace(command: &str, agent: &str, common_dir: &str) -> Outcome<()> {
    let state = State::fetch()?;
    let base = state.base()?;
    let published = fetch(&base, BASE_CACHE)?;
    if command == "attach" {
        let directory = format!("{common_dir}/apm-github-worktrees");
        std::fs::create_dir_all(&directory).map_err(io_error)?;
        let path = format!("{directory}/{agent}");
        let branch = agent_branch(agent);
        if !std::fs::exists(&path).map_err(io_error)? {
            git(&["worktree", "add", "-b", &branch, &path, &published])?;
        }
        require_branch(&path, &format!("refs/heads/{branch}"))?;
        println!("{path}");
        return Ok(());
    }
    require_workspace(agent)?;
    let root = oid(&["rev-parse", "--show-toplevel"])?;
    require_clean(&root)?;
    if command == "sync" {
        print!("{}", git_at(&root, &["merge", "--no-edit", &published])?);
        return Ok(());
    }
    let head = oid(&["rev-parse", "HEAD"])?;
    let common = oid(&["merge-base", &published, &head])?;
    if common == head {
        println!("The project branch already contains these commits.");
        return Ok(());
    }
    if common != published {
        return Err(format!("The project branch moved. Run dibs github sync {agent} before pushing."));
    }
    let changed = git(&["diff", "--name-only", "--no-renames", "-z", &published, &head, "--"])?;
    for file in changed.split_terminator('\0') {
        project_path(file)?;
        let record = state.get(&record_name(file)?).map_err(|_| format!("Claim {file} before publishing it."))?;
        if record != format!("{agent}\n{file}") {
            return Err(format!("{agent} does not hold the claim for {file}."));
        }
    }
    let next = state.commit(&format!("Publish {head} as {agent}"))?;
    state.push(&next, Some((&head, &base, &published)))?;
    println!("Pushed {head} to origin/{}.", base.trim_start_matches("refs/heads/"));
    Ok(())
}

fn run(args: &[&str]) -> Outcome<()> {
    match args {
        [] | ["--help"] => { println!("{HELP}"); return Ok(()); }
        ["init"] | ["init", _] | ["claims"] => {}
        ["attach" | "sync" | "publish", agent]
        | ["claim" | "release", agent, _]
        | ["inbox", agent, ..]
        | ["send", agent, _]
        | ["send", agent, _, "--to", _] => agent_name(agent)?,
        _ => return Err(HELP.into()),
    }
    let common_dir = oid(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
    if let ["inbox", agent, options @ ..] = args {
        return inbox(&common_dir, agent, options);
    }
    let _lock = lock_file(&format!("{common_dir}/apm-github.lock"))?;
    match args {
        ["init"] => initialize(&oid(&["symbolic-ref", "--short", "HEAD"])?),
        ["init", branch] => initialize(branch),
        ["attach" | "sync" | "publish", agent] => workspace(args[0], agent, &common_dir),
        ["claims"] => {
            for (_, owner, path) in State::fetch()?.claims()? {
                println!("{{\"path\":{},\"owner\":{}}}", json_string(&path), json_string(&owner));
            }
            Ok(())
        }
        ["claim" | "release", agent, _] => {
            require_workspace(agent)?;
            update(args)
        }
        ["send", ..] => update(args),
        _ => Err(HELP.into()),
    }
}
