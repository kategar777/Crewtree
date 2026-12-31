use std::{
    env, fs,
    io::{self, Read, Write},
    path::Path,
    process::{Command, Stdio},
};

use super::{
    Outcome, agent_name, claims, git, git_at, io_error, json_string, line, lock,
    lock_worktree, project_path, require_branch, require_claim, run, workspace, write_contents,
};

const MAX_ARGS: usize = 16;
const MAX_ARG_BYTES: usize = 16_000;
const MAX_FILE_BYTES: usize = 32 * 1024 * 1024;
const HEADER: &[u8; 4] = b"APW1";
const SSH_COMMAND: &str = "agent-project-workflow-protocol-v1";

const REMOTE_HELP: &str = "Remote commands
  join
  claim PATH
  claims
  read PATH
  write PATH LOCAL_SOURCE
  delete PATH
  files
  status
  commit MESSAGE
  release PATH
  sync
  abort-sync
  publish
  send MESSAGE [--to AGENT]
  inbox [OPTIONS...]";

pub(super) fn dispatch(args: &[&str]) -> Option<Outcome<()>> {
    match args {
        ["remote", host, command @ ..] => Some(connect(host, command)),
        ["remote"] => Some(Err(format!("Usage: remote HOST COMMAND [ARGS...]\n{REMOTE_HELP}"))),
        ["serve", repository, agent] => Some(serve(repository, agent)),
        ["serve", ..] => Some(Err("Usage: serve REPOSITORY AGENT".into())),
        _ => None,
    }
}

fn write_u32(output: &mut impl Write, value: usize) -> io::Result<()> {
    output.write_all(&(value as u32).to_be_bytes())
}

fn read_u32(input: &mut impl Read) -> io::Result<usize> {
    let mut bytes = [0; 4];
    input.read_exact(&mut bytes)?;
    Ok(u32::from_be_bytes(bytes) as usize)
}

fn read_field(input: &mut impl Read, limit: usize) -> Outcome<Vec<u8>> {
    let length = read_u32(input).map_err(io_error)?;
    if length > limit {
        return Err(format!("Remote request field exceeds {limit} bytes."));
    }
    let mut bytes = vec![0; length];
    input.read_exact(&mut bytes).map_err(io_error)?;
    Ok(bytes)
}

fn read_request(input: &mut impl Read) -> Outcome<(Vec<String>, Vec<u8>)> {
    let mut header = [0; HEADER.len()];
    input.read_exact(&mut header).map_err(io_error)?;
    if &header != HEADER {
        return Err("Invalid remote request header.".into());
    }
    let count = read_u32(input).map_err(io_error)?;
    if count == 0 || count > MAX_ARGS {
        return Err("Invalid remote argument count.".into());
    }
    let mut args = Vec::with_capacity(count);
    for _ in 0..count {
        let field = read_field(input, MAX_ARG_BYTES)?;
        let arg = String::from_utf8(field).map_err(|_| "Remote arguments must be UTF-8.")?;
        if arg.contains('\0') {
            return Err("Remote arguments cannot contain NUL bytes.".into());
        }
        args.push(arg);
    }
    let limit = if args[0] == "write" { MAX_FILE_BYTES } else { 0 };
    Ok((args, read_field(input, limit)?))
}

fn write_request(output: &mut impl Write, args: &[&str], payload: &[u8]) -> Outcome<()> {
    output.write_all(HEADER).map_err(io_error)?;
    write_u32(output, args.len()).map_err(io_error)?;
    for arg in args {
        write_u32(output, arg.len()).map_err(io_error)?;
        output.write_all(arg.as_bytes()).map_err(io_error)?;
    }
    write_u32(output, payload.len()).map_err(io_error)?;
    output.write_all(payload).map_err(io_error)
}

fn bounded_file(path: impl AsRef<Path>) -> Outcome<Vec<u8>> {
    let mut contents = Vec::new();
    fs::File::open(path)
        .map_err(io_error)?
        .take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut contents)
        .map_err(io_error)?;
    if contents.len() > MAX_FILE_BYTES {
        return Err(format!("Remote files are limited to {MAX_FILE_BYTES} bytes."));
    }
    Ok(contents)
}

fn connect(host: &str, args: &[&str]) -> Outcome<()> {
    if args.is_empty() || args == ["--help"] {
        println!("{REMOTE_HELP}");
        return Ok(());
    }
    if host.is_empty()
        || host.starts_with('-')
        || host.chars().any(|c| !c.is_ascii_alphanumeric() && !"-_.@:[%]".contains(c))
    {
        return Err("Use an SSH host or a configured SSH host alias.".into());
    }
    let (args, payload) = match args {
        ["write", _, source] => (&args[..2], bounded_file(source)?),
        ["write", ..] => return Err("Usage: remote HOST write PATH LOCAL_SOURCE".into()),
        _ => (args, Vec::new()),
    };
    if args.len() > MAX_ARGS || args.iter().any(|arg| arg.len() > MAX_ARG_BYTES) {
        return Err("Remote command arguments are too large.".into());
    }
    let mut ssh = Command::new("ssh")
        .args([
            "-T",
            "-o", "BatchMode=yes",
            "-o", "ClearAllForwardings=yes",
            "-o", "ControlPath=none",
            "-o", "StrictHostKeyChecking=yes",
            "--", host, SSH_COMMAND,
        ])
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|err| format!("Could not start SSH ({err})."))?;
    let written = write_request(
        &mut ssh.stdin.take().expect("SSH stdin was configured as a pipe"),
        args,
        &payload,
    );
    let result = ssh.wait().map_err(io_error)?;
    if !result.success() {
        return Err(format!("Remote command exited with {result}."));
    }
    written
}

fn serve(repository: &str, agent: &str) -> Outcome<()> {
    agent_name(agent)?;
    if let Some(command) = env::var_os("SSH_ORIGINAL_COMMAND") {
        if command != SSH_COMMAND {
            return Err("Use agent_project_workflow remote to access this SSH account.".into());
        }
    }
    if !Path::new(repository).is_absolute() {
        return Err("The SSH command must name an absolute repository path.".into());
    }
    env::set_current_dir(repository).map_err(io_error)?;

    let (args, payload) = read_request(&mut io::stdin().lock())?;
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["claims"] => run(&args),
        ["sync" | "publish"] => run(&[args[0], agent]),
        ["claim" | "release", file] => run(&[args[0], agent, file]),
        ["send", body] => run(&["send", agent, body]),
        ["send", body, "--to", recipient] => run(&["send", agent, body, "--to", recipient]),
        ["inbox", options @ ..] => {
            if options.windows(2).any(|pair| {
                pair[0] == "--timeout" && pair[1].parse::<u64>().is_ok_and(|seconds| seconds > 300)
            }) {
                return Err("Remote inbox timeouts are limited to 300 seconds.".into());
            }
            let mut forwarded = vec!["inbox", agent];
            forwarded.extend_from_slice(options);
            run(&forwarded)
        }
        ["join" | "files" | "status" | "abort-sync"]
        | ["read" | "write" | "delete" | "commit", _] => {
            worktree_request(agent, &args, payload)
        }
        _ => Err("This command is unavailable over SSH.".into()),
    }
}

fn worktree_request(agent: &str, args: &[&str], payload: Vec<u8>) -> Outcome<()> {
    let common_dir = git(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
    let state = format!("{}/agent-project-workflow-rattle", line(&common_dir));
    let metadata = format!("{state}/project");
    let config = fs::read_to_string(metadata)
        .map_err(|_| "The operator must initialize the server repository first.")?;
    let (_, base) = config.split_once('\0').ok_or("Invalid project metadata.")?;
    let _worktree_lock = lock_worktree(&state, agent)?;
    let branch = format!("workflow/{agent}");
    if args == ["join"] {
        let _lock = lock(&state)?;
        let directory = format!("{state}/workspaces");
        fs::create_dir_all(&directory).map_err(io_error)?;
        let path = format!("{directory}/{agent}");
        if !fs::exists(&path).map_err(io_error)? {
            git(&["worktree", "add", "-b", &branch, &path, base])?;
        }
        workspace(&state, agent)?;
        println!("Joined as {agent}.");
        return Ok(());
    }
    let root = workspace(&state, agent)?;
    require_branch(&root, &format!("refs/heads/{branch}"))?;
    match args {
        ["files"] => {
            let files = git_at(&root, &["ls-files", "-z", "--cached", "--others", "--exclude-standard"])?;
            for file in files.split_terminator('\0') {
                println!("{}", json_string(file));
            }
            Ok(())
        }
        ["status"] => {
            print!("{}", git_at(&root, &["status", "--short", "--untracked-files=all"])?);
            Ok(())
        }
        ["abort-sync"] => {
            print!("{}", git_at(&root, &["merge", "--abort"])?);
            Ok(())
        }
        ["read", file] => {
            let path = regular_file(&root, file)?;
            let contents = bounded_file(path)?;
            io::stdout().write_all(&contents).map_err(io_error)
        }
        ["write", file] => {
            project_path(file)?;
            write_contents(&state, &root, file, agent, || Ok(payload))
        }
        ["delete", file] => {
            project_path(file)?;
            require_claim(&claims(&state)?, file, agent)?;
            fs::remove_file(regular_file(&root, file)?).map_err(io_error)
        }
        ["commit", message] => commit(&state, &root, agent, message),
        _ => unreachable!("remote worktree commands are validated by serve"),
    }
}

fn regular_file(root: &str, file: &str) -> Outcome<String> {
    project_path(file)?;
    let mut path = root.to_string();
    for component in file.split('/') {
        path.push('/');
        path.push_str(component);
        if fs::symlink_metadata(&path).map_err(io_error)?.is_symlink() {
            return Err("Remote file access does not follow symlinks.".into());
        }
    }
    if !fs::metadata(&path).map_err(io_error)?.is_file() {
        return Err("Expected a regular project file.".into());
    }
    Ok(path)
}

fn commit(state: &str, root: &str, agent: &str, message: &str) -> Outcome<()> {
    if message.trim().is_empty() {
        return Err("Provide a commit message.".into());
    }
    let ledger = claims(state)?;
    for args in [
        &["ls-files", "--modified", "--deleted", "--others", "--exclude-standard", "-z"][..],
        &["diff", "--cached", "--name-only", "--no-renames", "-z"][..],
    ] {
        let changed = git_at(root, args)?;
        for file in changed.split_terminator('\0') {
            require_claim(&ledger, file, agent)?;
        }
    }
    git_at(root, &["add", "-A", "--", "."])?;
    let name = format!("user.name={agent}");
    let email = format!("user.email={agent}@workflow.invalid");
    let result = git_at(root, &[
        "-c", &name, "-c", &email, "commit", "-m", message,
    ])?;
    print!("{result}");
    Ok(())
}
