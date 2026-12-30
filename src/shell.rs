//! `helm shell` subcommands: persistent tmux sessions (local or over ssh)
//! plus the agent-facing `run`/`key`/`read` verbs. Split out of `main.rs` to
//! keep both files under the per-file size cap. Handlers call back into
//! `crate::log_action` for the shared activity log.

use crate::activity;
use crate::config::Config;
use crate::log_action;
use crate::opts;
use crate::readcursor;
use crate::runcmd;
use crate::tmux;
use crate::watch;

fn print_shell_help() {
    eprintln!(
        "helm shell — persistent tmux shell sessions on a chosen host

Sessions live on the chosen host. Each `<target>` is `<alias>` (default
session `helm`) or `<alias>:<label>` (session `helm-<label>`). The
reserved alias `local` runs against your own machine instead of ssh —
use it for shells that need interactive doas/sudo password entry or a
separate history from your own terminal. Persistence survives helm
restarts, network drops, and operator-machine reboots for remote
sessions; local sessions survive until your machine reboots or its
tmux server is killed.

usage:
  helm shell open <target>            attach this terminal to the
                                      session (creates if missing)
  helm shell open -d <target>         create the session detached; do
                                      not attach
  helm shell send <target> <text...>  send a line of text (auto-Enter)
                                      to the session's active pane;
                                      creates the session if missing
  helm shell run <target> <cmd...>    send a command, wait for it to
                                      finish, print only its output and
   [--timeout SECS]                   `exit: N`; one ssh round-trip
                                      (default timeout 30s). Single-line,
                                      non-interactive commands only
  helm shell wait <target>            block until the session is back at a
   [--timeout SECS]                   shell prompt (default 60s). No exit
                                      code (nothing wrapped) — for the
                                      interactive flows `run` refuses; pair
                                      with `send` + `read --delta`
  helm shell watch <target>           block until a predicate holds, then
   [--idle | --match REGEX | --agent] park (default 60s). --idle = back at a
   [--timeout SECS]                   shell prompt (same as wait); --match =
                                      a line matching the extended regex
                                      appears in NEW output; --agent = the
                                      agent CLI needs attention (blocked/
                                      done/idle — the state word is the
                                      first stdout line). Exit 0 held /
                                      124 timeout / 1 gone; pair with
                                      `send` + `read --delta`
  helm shell key <target> <key...>    send raw tmux key specs (no Enter):
                                      Up Down C-c Escape F1 … to drive a
                                      TUI (vim, htop, menus) on the host
  helm shell read <target> [-n LINES] capture the active pane's
   [--raw | --delta]                  scrollback (default 200; trailing
                                      blank padding stripped unless
                                      --raw); creates if missing.
                                      --delta prints only lines NEW since
                                      the previous --delta read (-n caps
                                      them); first/lost cursor = full read
  helm shell list <alias>             list helm-* sessions on the
                                      alias's tmux server with agent
                                      state (idle/blocked/working/done/
                                      busy; `local` = your own machine)
  helm shell close <target>           kill the session

tip: `helm open <target>` is shorthand for `helm shell open <target>`.

Every tmux call helm makes carries the flags from `tmux_flags` in
config.toml (default `[\"-u\"]`, force UTF-8). Set `tmux_flags = []` to
disable, or list your own."
    );
}

pub(crate) fn run_cli(args: &[String]) -> std::process::ExitCode {
    let Some(sub) = args.first() else {
        print_shell_help();
        return std::process::ExitCode::from(2);
    };
    // Every tmux-touching subcommand needs the configured global tmux flags
    // (e.g. `-u`) installed before it shells out. The shell CLI doesn't
    // otherwise read config, so load it here — silently, since the agent
    // calls these repeatedly. `help` touches no tmux, so skip the load.
    if !matches!(sub.as_str(), "help" | "--help" | "-h") {
        let flags = Config::load_silent()
            .map(|c| c.tmux_flags())
            .unwrap_or_else(|e| {
                eprintln!("helm: warning — config load failed ({e}); using default tmux flags");
                Config::default().tmux_flags()
            });
        tmux::set_flags(flags);
    }
    match sub.as_str() {
        "help" | "--help" | "-h" => {
            print_shell_help();
            std::process::ExitCode::SUCCESS
        }
        "open" => shell_open(&args[1..]),
        "send" => shell_send(&args[1..]),
        "run" => shell_run(&args[1..]),
        "wait" => shell_wait(&args[1..]),
        "watch" => shell_watch(&args[1..]),
        "key" => shell_key(&args[1..]),
        "read" => shell_read(&args[1..]),
        "list" => shell_list(&args[1..]),
        "close" => shell_close(&args[1..]),
        other => {
            eprintln!("helm shell: unknown subcommand `{other}`");
            print_shell_help();
            std::process::ExitCode::from(2)
        }
    }
}

/// Reject a shell target whose label can't be a safe tmux token (see
/// [`tmux::valid_label`]). Returns the exit code to bail with, or `None` to
/// proceed. Called at each verb's entry — the one place a target enters from
/// argv — so the deeper `parse_target` re-parses stay infallible.
fn reject_bad_label(target: &str) -> Option<std::process::ExitCode> {
    let label = tmux_label_from_target(target);
    if !label.is_empty() && !tmux::valid_label(&label) {
        eprintln!("helm shell: label must be [A-Za-z0-9._-]: `{label}`");
        return Some(std::process::ExitCode::from(2));
    }
    None
}

fn shell_open(args: &[String]) -> std::process::ExitCode {
    // Parse optional -d flag.
    let (detached, target) = match args {
        [flag, t] if flag == "-d" => (true, t.as_str()),
        [t] => (false, t.as_str()),
        _ => {
            eprintln!("usage: helm shell open [-d] <target>");
            return std::process::ExitCode::from(2);
        }
    };
    if let Some(code) = reject_bad_label(target) {
        return code;
    }
    let (alias, session) = tmux::parse_target(target);
    let session_label = tmux_label_from_target(target);
    if detached {
        let result = tmux::ensure_session(target);
        log_action(
            activity::ActivityKind::ShellOpen,
            &alias,
            &session_label,
            &format!("-d {target}"),
            "",
            match &result {
                Ok(()) => Some(0),
                Err(_) => Some(1),
            },
        );
        if let Err(e) = result {
            eprintln!("helm: {e}");
            return std::process::ExitCode::FAILURE;
        }
        eprintln!("helm: session ready on {alias} — attach with `helm shell open {target}`");
        return std::process::ExitCode::SUCCESS;
    }
    // Attach path replaces the current process via exec(); log BEFORE the
    // exec call since we never return on success. Exit is `None` because
    // we can't observe the attached tmux's eventual exit code.
    log_action(
        activity::ActivityKind::ShellOpen,
        &alias,
        &session_label,
        &format!("attach {target}"),
        "",
        None,
    );
    // Replace current process with `tmux new-session -A -s <session>` —
    // directly when the alias is `local`, otherwise via `ssh -t <alias>`.
    // `-A` makes new-session idempotent: attach if exists, create
    // otherwise. Never returns on success. The remote script is wrapped
    // with `tmux::with_remote_path` so macOS/Homebrew installs of tmux
    // resolve under a non-interactive ssh shell.
    use std::os::unix::process::CommandExt;
    let err = if alias == tmux::LOCAL_ALIAS {
        let mut cmd = std::process::Command::new("tmux");
        cmd.args(tmux::flags());
        cmd.arg("new-session").arg("-A").arg("-s").arg(&session);
        cmd.exec()
    } else {
        // The session name embeds a user-controlled label and rides into a
        // remote shell as a single string, so it must be shell-quoted (see
        // `tmux::attach_session_script`) — a raw interpolation here would let a
        // label like `; rm -rf ~` break out of the `ssh <alias> <script>` slot.
        let remote = tmux::attach_session_script(&session);
        // Pick mosh vs ssh BEFORE exec — exec replaces this process, so a
        // post-failure fallback is impossible. mosh parses no shell syntax
        // itself, so the script rides in `sh -c` after `--`; mosh always
        // allocates a PTY, hence no `-t`.
        match crate::mosh::decide(&alias) {
            crate::mosh::Transport::Mosh => std::process::Command::new("mosh")
                .arg(&alias)
                .arg("--")
                .arg("sh")
                .arg("-c")
                .arg(&remote)
                .exec(),
            crate::mosh::Transport::Ssh => std::process::Command::new("ssh")
                .arg("-t")
                // `--`: end-of-options so a `-`-leading alias isn't an ssh flag
                // (see ssh::run::spawn_remote). The mosh arm above can't use the
                // same guard — mosh's `--` marks the start of the remote command,
                // not end-of-options — but mosh rejects an unknown `-…` host
                // rather than executing it, so the exposure there is far smaller.
                .arg("--")
                .arg(&alias)
                .arg(&remote)
                .exec(),
        }
    };
    eprintln!("helm: exec attach failed: {err}");
    std::process::ExitCode::FAILURE
}

fn shell_send(args: &[String]) -> std::process::ExitCode {
    if args.len() < 2 {
        eprintln!("usage: helm shell send <target> <text...>");
        return std::process::ExitCode::from(2);
    }
    let target = &args[0];
    let text = args[1..].join(" ");
    if let Some(code) = reject_bad_label(target) {
        return code;
    }
    let (alias, _) = tmux::parse_target(target);
    let session_label = tmux_label_from_target(target);
    let ensure = tmux::ensure_session(target);
    if let Err(e) = &ensure {
        log_action(
            activity::ActivityKind::ShellSend,
            &alias,
            &session_label,
            &text,
            "",
            Some(1),
        );
        eprintln!("helm: {e}");
        return std::process::ExitCode::FAILURE;
    }
    let send = tmux::send_keys(target, &text);
    log_action(
        activity::ActivityKind::ShellSend,
        &alias,
        &session_label,
        &text,
        "",
        match &send {
            Ok(()) => Some(0),
            Err(_) => Some(1),
        },
    );
    if let Err(e) = send {
        eprintln!("helm: {e}");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

/// Parsed `helm shell run` invocation. Split from `shell_run` so the flag and
/// validation logic is unit-tested without spawning tmux. `Err` carries the
/// usage message to print (all are exit-2 argument errors).
struct RunArgs {
    target: String,
    cmd: String,
    timeout: u32,
}

const RUN_USAGE: &str = "usage: helm shell run <target> [--timeout SECS] <cmd...>";

fn parse_run_args(args: &[String]) -> Result<RunArgs, String> {
    let target = args.first().ok_or_else(|| RUN_USAGE.to_string())?;
    let mut timeout = runcmd::DEFAULT_RUN_TIMEOUT_SECS;
    let mut cmd_parts: Vec<String> = Vec::new();
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--timeout" {
            let v = args.get(i + 1).ok_or_else(|| {
                "helm shell run: --timeout requires a value (seconds)".to_string()
            })?;
            timeout = opts::parse_timeout(v).map_err(|e| format!("helm shell run: {e}"))?;
            i += 2;
        } else {
            cmd_parts.push(args[i].clone());
            i += 1;
        }
    }
    let cmd = opts::single_line_command(&cmd_parts).map_err(|e| match e {
        opts::CommandError::Empty => RUN_USAGE.to_string(),
        opts::CommandError::MultiLine => {
            "helm shell run: command must be a single line (no newlines)".to_string()
        }
    })?;
    Ok(RunArgs {
        target: target.clone(),
        cmd,
        timeout,
    })
}

fn shell_run(args: &[String]) -> std::process::ExitCode {
    let RunArgs {
        target,
        cmd,
        timeout,
    } = match parse_run_args(args) {
        Ok(p) => p,
        Err(msg) => {
            eprintln!("{msg}");
            return std::process::ExitCode::from(2);
        }
    };
    if let Some(code) = reject_bad_label(&target) {
        return code;
    }
    let (alias, _) = tmux::parse_target(&target);
    let session_label = tmux_label_from_target(&target);
    match runcmd::run_command(&target, &cmd, timeout) {
        Ok(outcome) => {
            // Per-state narration + audit; the process exit byte is decided
            // by the pure `opts::run_exit_byte`.
            let logged = if outcome.busy {
                eprintln!(
                    "helm: shell busy (not at a prompt — pager/editor/long command). \
                     Use `read`/`send`, or `key` for a TUI."
                );
                "busy".to_string()
            } else if outcome.gone {
                eprintln!(
                    "helm: the command terminated the shell session ({target} is gone). \
                     Reopen with `helm shell open -d {target}`."
                );
                "gone".to_string()
            } else {
                if !outcome.output.is_empty() {
                    println!("{}", outcome.output);
                }
                match outcome.exit {
                    Some(code) => eprintln!("exit: {code}"),
                    None => eprintln!(
                        "helm: command still running after {timeout}s (timeout). \
                         Poll with `helm shell read {target}`."
                    ),
                }
                activity::preview(&outcome.output)
            };
            log_action(
                activity::ActivityKind::ShellRun,
                &alias,
                &session_label,
                &cmd,
                &logged,
                outcome.exit.or(if outcome.busy || outcome.gone {
                    Some(1)
                } else {
                    None
                }),
            );
            std::process::ExitCode::from(opts::run_exit_byte(
                outcome.busy,
                outcome.gone,
                outcome.exit,
            ))
        }
        Err(e) => {
            log_action(
                activity::ActivityKind::ShellRun,
                &alias,
                &session_label,
                &cmd,
                "",
                Some(1),
            );
            eprintln!("helm: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

const WAIT_USAGE: &str = "usage: helm shell wait <target> [--timeout SECS]";

fn shell_wait(args: &[String]) -> std::process::ExitCode {
    let Some(target) = args.first() else {
        eprintln!("{WAIT_USAGE}");
        return std::process::ExitCode::from(2);
    };
    let timeout = match opts::parse_wait_timeout(&args[1..], watch::DEFAULT_WATCH_TIMEOUT_SECS) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("helm shell wait: {e}\n{WAIT_USAGE}");
            return std::process::ExitCode::from(2);
        }
    };
    // `wait` is `watch --idle` under a stable name.
    run_shell_watch(target, &watch::Predicate::Idle, timeout)
}

const WATCH_USAGE: &str =
    "usage: helm shell watch <target> [--idle | --match REGEX | --agent] [--timeout SECS]";

fn shell_watch(args: &[String]) -> std::process::ExitCode {
    let Some(target) = args.first() else {
        eprintln!("{WATCH_USAGE}");
        return std::process::ExitCode::from(2);
    };
    let (pred, timeout) = match watch::parse_args(&args[1..], watch::DEFAULT_WATCH_TIMEOUT_SECS) {
        Ok(pt) => pt,
        Err(e) => {
            eprintln!("helm shell watch: {e}\n{WATCH_USAGE}");
            return std::process::ExitCode::from(2);
        }
    };
    run_shell_watch(target, &pred, timeout)
}

/// Shared engine for `shell wait` (idle) and `shell watch` (any predicate):
/// block host-side, log, and report. Both surfaces keep the same activity
/// kind + exit contract.
fn run_shell_watch(target: &str, pred: &watch::Predicate, timeout: u32) -> std::process::ExitCode {
    if let Some(code) = reject_bad_label(target) {
        return code;
    }
    let (alias, _) = tmux::parse_target(target);
    let session_label = tmux_label_from_target(target);
    let res = watch::watch_session(target, pred, timeout);
    let (logged, exit) = match &res {
        Ok((o, _)) => o.logged(),
        Err(_) => ("", Some(1)),
    };
    let kind = match pred {
        watch::Predicate::Idle => activity::ActivityKind::ShellWait,
        watch::Predicate::Match(_) | watch::Predicate::Agent => activity::ActivityKind::ShellWatch,
    };
    log_action(kind, &alias, &session_label, "", logged, exit);
    match res {
        Ok((o, detail)) => {
            // `--agent` contract: the bare state word is the first stdout
            // line, so scripted callers branch without parsing the report.
            if o == watch::WatchOutcome::Done && *pred == watch::Predicate::Agent {
                println!("{detail}");
            }
            eprintln!(
                "helm: {}",
                o.report(
                    pred,
                    &detail,
                    &format!("session {target}"),
                    timeout,
                    &format!("helm shell read {target} --delta"),
                    &format!("helm shell open -d {target}"),
                )
            );
            std::process::ExitCode::from(o.exit_byte())
        }
        Err(e) => {
            eprintln!("helm: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn shell_key(args: &[String]) -> std::process::ExitCode {
    if args.len() < 2 {
        eprintln!("usage: helm shell key <target> <key...>  (e.g. Up Up Enter, C-c, Escape)");
        return std::process::ExitCode::from(2);
    }
    let target = &args[0];
    let keys = &args[1..];
    if let Some(code) = reject_bad_label(target) {
        return code;
    }
    let (alias, _) = tmux::parse_target(target);
    let session_label = tmux_label_from_target(target);
    if let Err(e) = tmux::ensure_session(target) {
        log_action(
            activity::ActivityKind::ShellKey,
            &alias,
            &session_label,
            &keys.join(" "),
            "",
            Some(1),
        );
        eprintln!("helm: {e}");
        return std::process::ExitCode::FAILURE;
    }
    let res = tmux::send_raw_keys(target, keys);
    log_action(
        activity::ActivityKind::ShellKey,
        &alias,
        &session_label,
        &keys.join(" "),
        "",
        match &res {
            Ok(()) => Some(0),
            Err(_) => Some(1),
        },
    );
    if let Err(e) = res {
        eprintln!("helm: {e}");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

/// Parsed `helm shell read` invocation. Split from `shell_read` for the same
/// reason as `RunArgs`. `Err` carries the message to print (all exit-2).
struct ReadArgs {
    target: String,
    lines: u32,
    raw: bool,
    delta: bool,
}

const READ_USAGE: &str = "usage: helm shell read <target> [-n LINES] [--raw | --delta]";

fn parse_read_args(args: &[String]) -> Result<ReadArgs, String> {
    let mut target: Option<&str> = None;
    let mut lines = tmux::DEFAULT_CAPTURE_LINES;
    let mut raw = false;
    let mut delta = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-n" => {
                let v = args
                    .get(i + 1)
                    .ok_or_else(|| "helm shell read: -n requires a positive integer".to_string())?;
                let n: u32 = v
                    .parse()
                    .map_err(|_| "helm shell read: -n requires a positive integer".to_string())?;
                if n == 0 {
                    // `-S -0` is the whole visible pane, not "0 lines"; reject so
                    // the value matches the "positive integer" the message promises.
                    return Err("helm shell read: -n requires a positive integer".to_string());
                }
                lines = n;
                i += 2;
            }
            "--raw" => {
                raw = true;
                i += 1;
            }
            "--delta" => {
                delta = true;
                i += 1;
            }
            other => {
                if target.is_some() {
                    return Err(READ_USAGE.to_string());
                }
                target = Some(other);
                i += 1;
            }
        }
    }
    let target = target.ok_or_else(|| READ_USAGE.to_string())?;
    if delta && raw {
        // --raw keeps the pane's trailing blank padding, which the delta
        // cursor math strips by design; the combination is contradictory.
        return Err("helm shell read: --delta and --raw are mutually exclusive".to_string());
    }
    Ok(ReadArgs {
        target: target.to_string(),
        lines,
        raw,
        delta,
    })
}

fn shell_read(args: &[String]) -> std::process::ExitCode {
    let ReadArgs {
        target,
        lines,
        raw,
        delta,
    } = match parse_read_args(args) {
        Ok(p) => p,
        Err(msg) => {
            eprintln!("{msg}");
            return std::process::ExitCode::from(2);
        }
    };
    if let Some(code) = reject_bad_label(&target) {
        return code;
    }
    let (alias, _) = tmux::parse_target(&target);
    let session_label = tmux_label_from_target(&target);
    if let Err(e) = tmux::ensure_session(&target) {
        log_action(
            activity::ActivityKind::ShellRead,
            &alias,
            &session_label,
            &format!("-n {lines}"),
            "",
            Some(1),
        );
        eprintln!("helm: {e}");
        return std::process::ExitCode::FAILURE;
    }
    if delta {
        let (_, session) = tmux::parse_target(&target);
        let key = readcursor::key_shell(&alias, &session);
        let logged = format!("-n {lines} --delta");
        return match readcursor::delta_read(&alias, &session, &key, lines) {
            Ok(res) => {
                if let Some(note) = res.note(lines) {
                    eprintln!("helm: {note}");
                }
                if !res.stdout().is_empty() {
                    println!("{}", res.stdout());
                }
                log_action(
                    activity::ActivityKind::ShellRead,
                    &alias,
                    &session_label,
                    &logged,
                    &activity::preview(res.stdout()),
                    Some(0),
                );
                std::process::ExitCode::SUCCESS
            }
            Err(e) => {
                log_action(
                    activity::ActivityKind::ShellRead,
                    &alias,
                    &session_label,
                    &logged,
                    "",
                    Some(1),
                );
                eprintln!("helm: {e}");
                std::process::ExitCode::FAILURE
            }
        };
    }
    match tmux::capture(&target, lines) {
        Ok(s) => {
            // Strip the pane's trailing blank padding (a 50-row headless pane
            // is mostly empty) unless the caller asked for the raw capture.
            let s = if raw {
                s
            } else {
                runcmd::strip_trailing_blank(&s)
            };
            log_action(
                activity::ActivityKind::ShellRead,
                &alias,
                &session_label,
                &format!("-n {lines}"),
                &activity::preview(&s),
                Some(0),
            );
            if raw {
                print!("{s}");
            } else {
                println!("{s}");
            }
            std::process::ExitCode::SUCCESS
        }
        Err(e) => {
            log_action(
                activity::ActivityKind::ShellRead,
                &alias,
                &session_label,
                &format!("-n {lines}"),
                "",
                Some(1),
            );
            eprintln!("helm: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn shell_list(args: &[String]) -> std::process::ExitCode {
    let Some(alias) = args.first() else {
        eprintln!("usage: helm shell list <alias>");
        return std::process::ExitCode::from(2);
    };
    match crate::agentstate::session_states(alias) {
        Ok(rows) => {
            let count = rows.len();
            if rows.is_empty() {
                eprintln!("(no helm-* tmux sessions on {alias})");
            } else {
                for (t, state) in &rows {
                    println!("{t}\t{state}");
                }
            }
            log_action(
                activity::ActivityKind::ShellList,
                alias,
                "",
                "",
                &format!("{count} sessions"),
                Some(0),
            );
            std::process::ExitCode::SUCCESS
        }
        Err(e) => {
            log_action(
                activity::ActivityKind::ShellList,
                alias,
                "",
                "",
                "",
                Some(1),
            );
            eprintln!("helm: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn shell_close(args: &[String]) -> std::process::ExitCode {
    let Some(target) = args.first() else {
        eprintln!("usage: helm shell close <target>");
        return std::process::ExitCode::from(2);
    };
    if let Some(code) = reject_bad_label(target) {
        return code;
    }
    let (alias, _) = tmux::parse_target(target);
    let session_label = tmux_label_from_target(target);
    match tmux::kill(target) {
        Ok(()) => {
            log_action(
                activity::ActivityKind::ShellClose,
                &alias,
                &session_label,
                target,
                "",
                Some(0),
            );
            std::process::ExitCode::SUCCESS
        }
        Err(e) => {
            log_action(
                activity::ActivityKind::ShellClose,
                &alias,
                &session_label,
                target,
                "",
                Some(1),
            );
            eprintln!("helm: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

/// Returns just the label after the `:` for an `alias:label` target, or
/// the empty string for a bare `alias` target. Used for the activity
/// log's `session` column.
fn tmux_label_from_target(target: &str) -> String {
    match target.split_once(':') {
        Some((_, label)) => label.to_string(),
        None => String::new(),
    }
}

#[cfg(test)]
#[path = "shell_tests.rs"]
mod tests;
