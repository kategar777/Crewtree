mod github;
mod remote;

use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, Write},
    process::{self, Command},
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

type Outcome<T> = Result<T, String>;

const HELP: &str = "Agent Project Workflow
  attach [AGENT]
  init
  status
  join AGENT
  claim AGENT PATH
  claims
  write AGENT PATH SOURCE
  release AGENT PATH
  recover PATH --from OWNER --to AGENT
  sync AGENT
  publish AGENT
  send AGENT MESSAGE [--to AGENT]
  inbox AGENT [--after ID | --resume [--ack ID]] [--limit COUNT] [--wait [--timeout SECONDS]]
  inbox AGENT --ack ID
  chat AGENT [--to AGENT]
  github COMMAND [ARGS...]
  remote HOST COMMAND [ARGS...]
  serve REPOSITORY AGENT";

fn git(args: &[&str]) -> Outcome<String> {
    let output = Command::new("git")
        .args(["-c", "core.quotePath=false"])
        .args(args)
        .output()
        .map_err(|error| format!("Could not run Git ({error})."))?;
    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let details = format!("{stdout}{stderr}");
        return Err(format!("Git failed ({}).\n{}", output.status, details.trim_end()));
    }
    String::from_utf8(output.stdout).map_err(|_| "Git output was not valid UTF-8.".to_string())
}

fn line(output: &str) -> &str {
    output.strip_suffix('\n').unwrap_or(output)
}

fn git_at(root: &str, args: &[&str]) -> Outcome<String> {
    let mut command = vec!["-C", root];
    command.extend_from_slice(args);
    git(&command)
}

fn lock(state: &str) -> Outcome<File> {
    lock_file(&format!("{state}/lock"))
}

fn lock_claims(state: &str) -> Outcome<File> {
    lock_file(&format!("{state}/claims.lock"))
}

fn lock_worktree(state: &str, agent: &str) -> Outcome<File> {
    agent_name(agent)?;
    let directory = format!("{state}/worktree-locks");
    fs::create_dir_all(&directory).map_err(io_error)?;
    lock_file(&format!("{directory}/{agent}"))
}

fn lock_file(path: &str) -> Outcome<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(io_error)?;
    file.lock()
        .map_err(|error| format!("Could not acquire lock ({error})."))?;
    Ok(file)
}

fn io_error(error: io::Error) -> String {
    format!("{error}")
}

fn atomic_write(path: &str, contents: &str) -> Outcome<()> {
    let temp = format!("{path}.pending");
    fs::write(temp.as_str(), contents).map_err(io_error)?;
    fs::rename(temp.as_str(), path).map_err(io_error)
}

fn agent_name(name: &str) -> Outcome<()> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 48 {
        return Err("Agent names must contain 1–48 characters.".to_string());
    }
    for (index, &byte) in bytes.iter().enumerate() {
        if !(byte >= b'a' && byte <= b'z' || byte >= b'0' && byte <= b'9'
            || index > 0 && (byte == b'_' || byte == b'-'))
        {
            return Err("Use lowercase letters, digits, underscores or hyphens in agent names.".to_string());
        }
    }
    Ok(())
}

fn workspace(state: &str, agent: &str) -> Outcome<String> {
    let path = format!("{state}/workspaces/{agent}");
    let expected = format!("worktree {path}");
    let records = git(&["worktree", "list", "--porcelain", "-z"])?;
    for field in records.as_str().split('\0') {
        if field == expected.as_str()
            && fs::exists(format!("{path}/.git").as_str()).map_err(io_error)?
        {
            return Ok(path);
        }
    }
    Err(format!("Agent {agent} has no workspace. Run join first."))
}

fn require_clean(root: &str) -> Outcome<()> {
    if !git_at(root, &["status", "--porcelain", "--untracked-files=all"])?.is_empty() {
        return Err(format!("Commit or stash changes in {root} before continuing."));
    }
    for name in ["MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "rebase-merge", "rebase-apply"] {
        let path = git_at(root, &["rev-parse", "--path-format=absolute", "--git-path", name])?;
        if fs::exists(line(&path)).map_err(io_error)? {
            return Err(format!("Finish the Git operation in {root} before continuing."));
        }
    }
    Ok(())
}

fn require_branch(root: &str, branch: &str) -> Outcome<()> {
    if line(&git_at(root, &["symbolic-ref", "HEAD"])?) == branch {
        Ok(())
    } else {
        Err(format!("Check out {branch} in {root} before continuing."))
    }
}

fn init(state: &str) -> Outcome<String> {
    fs::create_dir_all(state).map_err(io_error)?;
    let _lock = lock(state)?;
    let config = format!("{state}/project");
    if !fs::exists(config.as_str()).map_err(io_error)? {
        let root = git(&["rev-parse", "--show-toplevel"])?;
        let branch = git(&["symbolic-ref", "HEAD"])?;
        git(&["rev-parse", "--verify", "HEAD"])?;
        atomic_write(&config, &format!("{}\0{}", line(&root), line(&branch)))?;
    }
    let config = fs::read_to_string(config.as_str()).map_err(io_error)?;
    let (root, _) = config.as_str().split_once('\0').ok_or("Invalid project metadata.")?;
    Ok(root.to_string())
}

fn project_path(path: &str) -> Outcome<()> {
    for component in path.split('/') {
        if component.is_empty() || component == "." || component == ".."
            || component.eq_ignore_ascii_case(".git") || component.as_bytes().contains(&0)
        {
            return Err("Use a project-relative file path with no empty, dot or .git components.".to_string());
        }
    }
    Ok(())
}

fn claims(state: &str) -> Outcome<String> {
    let path = format!("{state}/claims");
    if fs::exists(path.as_str()).map_err(io_error)? {
        fs::read_to_string(path.as_str()).map_err(io_error)
    } else {
        Ok(String::new())
    }
}

fn claim_owner<'a>(claims: &'a str, file: &str) -> Outcome<Option<&'a str>> {
    let mut entries = claims.split_terminator('\0');
    while let Some(path) = entries.next() {
        let owner = entries.next().ok_or("Invalid file claims.")?;
        if path == file {
            return Ok(Some(owner));
        }
    }
    Ok(None)
}

fn require_claim(claims: &str, file: &str, agent: &str) -> Outcome<()> {
    match claim_owner(claims, file)? {
        Some(owner) if owner == agent => Ok(()),
        Some(owner) => Err(format!("{file} is claimed by {owner}.")),
        None => Err(format!("Claim {file} before editing or publishing it.")),
    }
}

fn claim_file(state: &str, file: &str, agent: &str) -> Outcome<()> {
    let _claims_lock = lock_claims(state)?;
    let mut ledger = claims(state)?;
    let mut entries = ledger.as_str().split_terminator('\0');
    while let Some(path) = entries.next() {
        let owner = entries.next().ok_or("Invalid file claims.")?;
        if path == file && owner == agent {
            return Ok(());
        }
        let nested = format!("{path}/");
        let target = format!("{file}/");
        if path == file || file.starts_with(nested.as_str()) || path.starts_with(target.as_str()) {
            return Err(format!("{path} is claimed by {owner} and overlaps {file}."));
        }
    }
    ledger.push_str(&format!("{file}\0{agent}\0"));
    atomic_write(&format!("{state}/claims"), &ledger)
}

fn release_file(state: &str, worktree: &str, base: &str, file: &str, agent: &str) -> Outcome<()> {
    let ahead = format!("{base}...HEAD");
    let status = git_at(worktree, &[
        "--literal-pathspecs", "status", "--porcelain", "--untracked-files=all", "--", file,
    ])?;
    let pending = git_at(worktree, &[
        "--literal-pathspecs", "diff", "--name-only", "--no-renames", &ahead, "--", file,
    ])?;
    if !status.is_empty() || !pending.is_empty() {
        return Err(format!("Publish or discard pending changes to {file} before releasing its claim."));
    }
    let _claims_lock = lock_claims(state)?;
    let ledger = claims(state)?;
    require_claim(&ledger, file, agent)?;
    replace_claim(state, &ledger, file, None)
}

fn replace_claim(state: &str, ledger: &str, file: &str, successor: Option<&str>) -> Outcome<()> {
    let mut remaining = String::with_capacity(ledger.len());
    let mut entries = ledger.split_terminator('\0');
    while let Some(path) = entries.next() {
        let owner = entries.next().ok_or("Invalid file claims.")?;
        if path != file {
            remaining.push_str(&format!("{path}\0{owner}\0"));
        } else if let Some(owner) = successor {
            remaining.push_str(&format!("{path}\0{owner}\0"));
        }
    }
    atomic_write(&format!("{state}/claims"), &remaining)
}

fn recover_claim(
    state: &str,
    root: &str,
    base: &str,
    file: &str,
    expected_owner: &str,
    successor: &str,
) -> Outcome<()> {
    if line(&git(&["rev-parse", "--show-toplevel"])?) != root {
        return Err("Run recovery from the project's shared checkout.".to_string());
    }
    require_branch(root, base)?;
    project_path(file)?;
    agent_name(expected_owner)?;
    agent_name(successor)?;
    if expected_owner == successor {
        return Err("Recovery requires a different successor.".to_string());
    }
    workspace(state, successor)?;
    let _owner_lock = lock_worktree(state, expected_owner)?;
    let _claims_lock = lock_claims(state)?;
    let ledger = claims(state)?;
    match claim_owner(&ledger, file)? {
        Some(owner) if owner == expected_owner => {}
        Some(owner) => return Err(format!("{file} is claimed by {owner}, not {expected_owner}.")),
        None => return Err(format!("{file} has no claim to recover.")),
    }
    replace_claim(state, &ledger, file, Some(successor))?;
    println!("Transferred {} to {successor}.", json_string(file));
    Ok(())
}

fn write_file(state: &str, worktree: &str, file: &str, source: &str, agent: &str) -> Outcome<()> {
    write_contents(state, worktree, file, agent, || fs::read(source).map_err(io_error))
}

fn write_contents(
    state: &str,
    worktree: &str,
    file: &str,
    agent: &str,
    read_contents: impl FnOnce() -> Outcome<Vec<u8>>,
) -> Outcome<()> {
    require_claim(&claims(state)?, file, agent)?;
    let mut target = String::from(worktree);
    for component in file.split('/') {
        target.push('/');
        target.push_str(component);
        match fs::symlink_metadata(target.as_str()) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(format!("Refusing to follow a symlink at {target}."));
            }
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(io_error(error)),
            _ => {}
        }
    }
    let permissions = match fs::metadata(target.as_str()) {
        Ok(meta) if meta.is_file() => Some(meta.permissions()),
        Ok(_) => return Err(format!("Expected a regular file at {target}.")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(io_error(error)),
    };
    let (parent, _) = target.as_str().rsplit_once('/').ok_or("Invalid workspace path.")?;
    let contents = read_contents()?;
    fs::create_dir_all(parent).map_err(io_error)?;
    let temp = format!("{state}/write-{}.pending", process::id());
    fs::write(temp.as_str(), contents).map_err(io_error)?;
    if let Some(permissions) = permissions {
        fs::set_permissions(temp.as_str(), permissions).map_err(io_error)?;
    }
    fs::rename(temp.as_str(), target.as_str()).map_err(io_error)
}

fn json_string(value: &str) -> String {
    let mut escaped = String::from("\"");
    for ch in value.chars() {
        match ch {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            _ if (ch as u32) < 32 => escaped.push_str(&format!("\\u{:04x}", ch as u32)),
            _ => escaped.push(ch),
        }
    }
    escaped.push('"');
    escaped
}

fn read_optional(path: &str) -> Outcome<Option<String>> {
    match fs::read_to_string(path) {
        Ok(record) => Ok(Some(record)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_error(error)),
    }
}

fn last_message_id(state: &str) -> Outcome<u64> {
    let path = format!("{state}/messages/latest");
    let mut id = match read_optional(&path)? {
        Some(cursor) => cursor.parse().map_err(|_| "Invalid message counter.")?,
        None => 0u64,
    };
    // A record can be installed before its cursor update completes.
    while let Some(next) = id.checked_add(1) {
        if !fs::exists(format!("{state}/messages/{next}")).map_err(io_error)? {
            break;
        }
        id = next;
    }
    Ok(id)
}

fn send(state: &str, sender: &str, recipient: &str, body: &str) -> Outcome<u64> {
    if body.as_bytes().contains(&0) || body.trim().is_empty() || body.len() > 16_000 {
        return Err("Messages must contain 1–16,000 UTF-8 bytes and no NUL bytes.".to_string());
    }
    if !recipient.is_empty() {
        agent_name(recipient)?;
        workspace(state, recipient)?;
    }
    let _lock = lock_messages(state)?;
    let dir = format!("{state}/messages");
    let id = last_message_id(state)?.checked_add(1).ok_or("Message IDs exhausted.")?;
    atomic_write(&format!("{dir}/{id}"), &format!("{sender}\0{recipient}\0{body}"))?;
    if let Err(error) = atomic_write(&format!("{dir}/latest"), &id.to_string()) {
        eprintln!("Message {id} saved. Could not update the message counter ({error}).");
    }
    Ok(id)
}

fn lock_messages(state: &str) -> Outcome<File> {
    let dir = format!("{state}/messages");
    fs::create_dir_all(&dir).map_err(io_error)?;
    lock_file(&format!("{dir}/lock"))
}

struct Message<'a> {
    sender: &'a str,
    recipient: &'a str,
    body: &'a str,
}

impl<'a> Message<'a> {
    fn parse(record: &'a str) -> Outcome<Self> {
        let mut fields = record.splitn(3, '\0');
        Ok(Self {
            sender: fields.next().ok_or("Invalid message.")?,
            recipient: fields.next().ok_or("Invalid message.")?,
            body: fields.next().ok_or("Invalid message.")?,
        })
    }

    fn visible_to(&self, agent: &str) -> bool {
        self.recipient.is_empty() || self.recipient == agent || self.sender == agent
    }
}

fn visit_messages(
    state: &str,
    after: &mut u64,
    through: u64,
    mut visit: impl FnMut(u64, Message<'_>) -> bool,
) -> Outcome<()> {
    while *after < through {
        let id = *after + 1;
        let Some(record) = read_optional(&format!("{state}/messages/{id}"))? else {
            break;
        };
        let message = Message::parse(&record)?;
        *after = id;
        if !visit(id, message) {
            break;
        }
    }
    Ok(())
}

fn inbox_cursor(path: &str) -> Outcome<u64> {
    match read_optional(path)? {
        Some(value) => value.parse().map_err(|_| "Invalid saved inbox cursor.".to_string()),
        None => Ok(0),
    }
}

fn acknowledge(state: &str, agent: &str, path: &str, id: u64) -> Outcome<()> {
    let _lock = lock_messages(state)?;
    if id <= inbox_cursor(path)? {
        return Ok(());
    }
    let record = read_optional(&format!("{state}/messages/{id}"))?
        .ok_or("No message with that ID.")?;
    if !Message::parse(&record)?.visible_to(agent) {
        return Err("No message with that ID.".to_string());
    }
    atomic_write(path, &id.to_string())
}

fn inbox(state: &str, agent: &str, mut options: &[&str]) -> Outcome<()> {
    agent_name(agent)?;
    workspace(state, agent)?;
    let path = format!("{state}/messages/cursor-{agent}");
    if let ["--ack", value] = options {
        let id = value.parse::<u64>().map_err(|_| "Expected a nonnegative message ID.")?;
        return acknowledge(state, agent, &path, id);
    }

    let (mut after, mut resume, mut ack, mut limit, mut wait, mut timeout) =
        (None, false, None, None, false, None);
    while !options.is_empty() {
        options = match options {
            ["--after", value, rest @ ..] if after.is_none() && !resume => {
                after = Some(value.parse::<u64>().map_err(|_| "Expected a nonnegative message ID.")?);
                rest
            }
            ["--resume", rest @ ..] if after.is_none() && !resume => {
                resume = true;
                rest
            }
            ["--ack", value, rest @ ..] if ack.is_none() => {
                ack = Some(value.parse::<u64>().map_err(|_| "Expected a nonnegative message ID.")?);
                rest
            }
            ["--limit", value, rest @ ..] if limit.is_none() => {
                let count = value.parse::<usize>().map_err(|_| "Expected a limit from 1 to 200.")?;
                if !(1..=200).contains(&count) {
                    return Err("Expected a limit from 1 to 200.".to_string());
                }
                limit = Some(count);
                rest
            }
            ["--wait", rest @ ..] if !wait => {
                wait = true;
                rest
            }
            ["--timeout", value, rest @ ..] if timeout.is_none() => {
                timeout = Some(value.parse::<u64>().map_err(|_| "Expected a nonnegative timeout in seconds.")?);
                rest
            }
            _ => return Err("Usage: inbox AGENT [--after ID | --resume [--ack ID]] [--limit COUNT] [--wait [--timeout SECONDS]]".to_string()),
        };
    }
    if timeout.is_some() && !wait {
        return Err("--timeout requires --wait.".to_string());
    }
    if let Some(id) = ack {
        if !resume {
            return Err("--ack with other options requires --resume.".to_string());
        }
        acknowledge(state, agent, &path, id)?;
    }
    let limit = limit.unwrap_or(5);
    let timeout = Duration::from_secs(if wait { timeout.unwrap_or(60) } else { 0 });
    let started = Instant::now();
    let mut after = if resume { inbox_cursor(&path)? } else { after.unwrap_or(0) };
    loop {
        let mut shown = 0;
        visit_messages(state, &mut after, last_message_id(state)?, |id, message| {
            if message.visible_to(agent) {
                let recipient = if message.recipient.is_empty() {
                    "null".to_string()
                } else {
                    json_string(message.recipient)
                };
                println!("{{\"id\":{id},\"sender\":{},\"recipient\":{recipient},\"body\":{}}}",
                    json_string(message.sender), json_string(message.body));
                shown += 1;
            }
            shown < limit
        })?;
        let remaining = timeout.saturating_sub(started.elapsed());
        if shown > 0 || remaining.is_zero() {
            return Ok(());
        }
        thread::sleep(remaining.min(Duration::from_millis(150)));
    }
}

fn chat(state: &str, agent: &str, peer: &str) -> Outcome<()> {
    agent_name(agent)?;
    workspace(state, agent)?;
    if !peer.is_empty() {
        agent_name(peer)?;
        workspace(state, peer)?;
    }
    let mut after = last_message_id(state)?;
    let (input, commands) = mpsc::sync_channel(16);
    thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            if input.send(line).is_err() {
                break;
            }
        }
    });
    let channel = if peer.is_empty() { "project chat" } else { peer };
    println!("Chatting as {agent} with {channel}. Type a message and press Enter. Use /quit to leave.");
    let mut running = true;
    loop {
        let mut scanned = 0;
        visit_messages(state, &mut after, u64::MAX, |id, message| {
            let visible = if peer.is_empty() {
                message.recipient.is_empty()
            } else {
                (message.sender == agent && message.recipient == peer)
                    || (message.sender == peer && message.recipient == agent)
            };
            if visible {
                let mut body = String::new();
                for ch in message.body.chars() {
                    if ch.is_control() {
                        body.extend(ch.escape_default());
                    } else {
                        body.push(ch);
                    }
                }
                println!("[{id}] {}: {body}", message.sender);
            }
            scanned += 1;
            scanned < 200
        })?;
        io::stdout().flush().map_err(io_error)?;
        if !running {
            return Ok(());
        }
        let delay = if scanned == 200 { Duration::ZERO } else { Duration::from_millis(150) };
        match commands.recv_timeout(delay) {
            Ok(Ok(line)) if line.trim() == "/quit" => running = false,
            Ok(Ok(line)) if !line.trim().is_empty() => {
                if let Err(error) = send(state, agent, peer, &line) {
                    eprintln!("Could not send message: {error}");
                }
            }
            Ok(Err(error)) => return Err(io_error(error)),
            Err(RecvTimeoutError::Disconnected) => running = false,
            Ok(Ok(_)) | Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

fn run(args: &[&str]) -> Outcome<()> {
    if let Some(result) = github::dispatch(args) {
        return result;
    }
    if let Some(result) = remote::dispatch(args) {
        return result;
    }
    match args {
        [] | ["--help"] | ["-h"] => { println!("{HELP}"); return Ok(()); }
        ["attach"] | ["init"] | ["status"] | ["claims"] | ["attach" | "join" | "sync" | "publish" | "chat", _]
        | ["claim" | "release", _, _] | ["write", _, _, _]
        | ["recover", _, "--from", _, "--to", _]
        | ["inbox", _, ..] | ["chat", _, "--to", _] | ["send", _, _] | ["send", _, _, "--to", _] => {}
        _ => return Err(HELP.to_string()),
    }
    let common_dir = git(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
    let state = format!("{}/agent-project-workflow-rattle", line(&common_dir));
    if let ["attach", agent] = args {
        agent_name(agent)?;
    }
    if args[0] == "init" || args[0] == "attach" {
        let root = init(&state)?;
        if args.len() == 1 {
            println!("{root}");
            return Ok(());
        }
    }

    let path = format!("{state}/project");
    if !fs::exists(path.as_str()).map_err(io_error)? {
        return Err("Run init from the project's Git checkout first.".to_string());
    }
    if args[0] == "chat" {
        return chat(&state, args[1], args.get(3).copied().unwrap_or(""));
    }
    if let ["inbox", agent, options @ ..] = args {
        return inbox(&state, agent, options);
    }
    if let ["send", agent, body, ..] = args {
        agent_name(agent)?;
        workspace(&state, agent)?;
        println!("{}", send(&state, agent, args.get(4).copied().unwrap_or(""), body)?);
        return Ok(());
    }
    let config = fs::read_to_string(path.as_str()).map_err(io_error)?;
    let (root, base) = config.as_str().split_once('\0').ok_or("Invalid project metadata.")?;
    let command = args[0];
    if let ["recover", file, "--from", owner, "--to", successor] = args {
        return recover_claim(&state, root, base, file, owner, successor);
    }
    if command == "status" {
        print!("{}", git(&["worktree", "list"])?);
        return Ok(());
    }
    if command == "claims" {
        let ledger = claims(&state)?;
        let mut entries = ledger.as_str().split_terminator('\0');
        while let Some(path) = entries.next() {
            let owner = entries.next().ok_or("Invalid file claims.")?;
            println!("{{\"path\":{},\"owner\":{}}}", json_string(path), json_string(owner));
        }
        return Ok(());
    }
    let agent = args[1];
    agent_name(agent)?;
    let branch = format!("workflow/{agent}");
    // Keep ownership stable during edits and publishing. Recovery also takes
    // the previous owner's worktree lock before replacing a claim.
    let _worktree_lock = lock_worktree(&state, agent)?;

    if command == "join" || command == "attach" {
        let directory = format!("{state}/workspaces");
        fs::create_dir_all(directory.as_str()).map_err(io_error)?;
        let path = format!("{directory}/{agent}");
        if !fs::exists(path.as_str()).map_err(io_error)? {
            git(&["worktree", "add", "-b", &branch, &path, base])?;
        }
        println!("{}", workspace(&state, agent)?);
        return Ok(());
    }

    let path = workspace(&state, agent)?;
    let agent_branch = format!("refs/heads/{branch}");
    if command == "claim" || command == "write" || command == "release" {
        project_path(args[2])?;
        require_branch(&path, &agent_branch)?;
    }
    match command {
        "claim" => {
            claim_file(&state, args[2], agent)?;
            println!("Claimed {}.", json_string(args[2]));
            Ok(())
        }
        "write" => write_file(&state, &path, args[2], args[3], agent),
        "release" => release_file(&state, &path, base, args[2], agent),
        "sync" | "publish" => {
            require_clean(&path)?;
            require_branch(&path, &agent_branch)?;
            if command == "sync" {
                print!("{}", git_at(&path, &["merge", "--no-edit", base])?);
            } else {
                let _publish_lock = lock_file(&format!("{state}/publish.lock"))?;
                require_branch(root, base)?;
                require_clean(root)?;
                let shared_head = git_at(root, &["rev-parse", base])?;
                let agent_head = git_at(root, &["rev-parse", &agent_branch])?;
                let (shared_head, agent_head) = (line(&shared_head), line(&agent_head));
                let common = git_at(root, &["merge-base", shared_head, agent_head])?;
                let common_head = line(&common);
                if common_head == agent_head {
                    println!("The shared branch already contains this agent's commits.");
                    return Ok(());
                }
                if common_head != shared_head {
                    return Err(format!("The shared branch moved. Run sync {agent} before publishing."));
                }
                let ledger = claims(&state)?;
                let changed = git_at(root, &[
                    "diff", "--name-only", "--no-renames", "-z", shared_head, agent_head, "--",
                ])?;
                for file in changed.as_str().split_terminator('\0') {
                    require_claim(&ledger, file, agent)?;
                }
                print!("{}", git_at(root, &["merge", "--ff-only", agent_head])?);
            }
            Ok(())
        }
        _ => Err(HELP.to_string()),
    }
}

fn main() {
    let values: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = values.iter().map(|value| value.as_str()).collect();
    if let Err(error) = run(&args) {
        eprintln!("Error: {error}");
        process::exit(1);
    }
}
