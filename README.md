# helm

One tmux session, two sets of hands: yours and your coding agent's.

helm is a small Rust CLI. The agent uses it to run commands in a tmux pane or session, on this machine or on any host you can ssh to. You watch the same pane, live. You can type in it, answer the password prompt, or hit Ctrl-C, because it is your tmux and always was.

There is no daemon, no account, no plugin store and no new terminal to install.

![helm lists a fleet, splits a pane in the current tmux window, runs a command for its output and exit code, and prints the audit log](docs/demo.gif)

> Not the Kubernetes package manager. Same name, nothing in common.

## Who this is for

- You already live in tmux and you have no plan to leave.
- You run one coding agent at a time, maybe two, and you want to see what it does.
- You have real machines: a VPS, a router, a box in the closet. You want the agent to work on them without handing it a blind ssh pipe.
- You use `doas` or `sudo` with a password, and you want to be the one who types it.

It is not for you if:

- You want twenty agents on twenty branches and a dashboard to feel busy with. helm does not spawn agents.
- You want an app with a sidebar. This prints text and exits.
- You are on Windows.

## Why I built it

Most coding agents run a command in a hidden subprocess and hand back the text. That is fine for `ls`. It is bad for everything that matters. You can't see it, you can't step in, a password prompt hangs it, and the shell is gone when the call returns.

tmux solved this long before anybody had an agent. A session stays alive, and any number of clients can look at it. The agent only needs a sane way to drive it.

Raw `tmux send-keys` is not that. The agent types into a pane without looking, lands a shell command inside vim, sleeps five seconds, reads the whole scrollback, and does it again. So helm does the parts agents get wrong:

- **It refuses to type into a busy pane.** `run` checks for a shell prompt first.
- **It waits, so the model doesn't.** `run`, `wait` and `watch` block in one call and return when the work is done. No sleep loops that burn tokens.
- **It reads only what is new.** `read --delta` never sends the same scrollback twice.
- **It writes everything down.** Every call adds one line to an audit log.

helm started as a full-screen dashboard with a daemon behind it. I stopped using the dashboard, so I deleted it, and the daemon, and the async runtime. What is left is the part I use every day.

## Why tmux, and not the new thing

Every few weeks there is a new terminal for the age of agents. It has a sidebar, a waitlist or a marketplace, and a launch post that explains why the terminal had to be reinvented. Under the paint it is a server that keeps your shells alive and clients that attach to it.

That is tmux. It has been in the [OpenBSD base system since 4.6](https://www.openbsd.org/46.html), in 2009.

I kept tmux because:

1. **It is already there.** It runs on my laptop and on every server I own, OpenBSD included. I can attach from anything that speaks ssh, including a phone.
2. **It works in the terminal I already have.** I like my terminal. I am not replacing it so that an agent can have a tab.
3. **It is finished in the good sense.** ISC license, plain C, old enough to be boring. Nobody has to make their money back on it.
4. **It is already scriptable.** `send-keys`, `capture-pane` and `wait-for` are the whole API that helm needs.
5. **I want fewer things running.** Agents did not create a need for another server that owns my shells. I had one.

Agents are new. Keeping a shell open is not.

### The others, honestly

Checked in December 2026.

| | What it is | Why I don't use it |
|---|---|---|
| [Rex](https://www.superlogical.com/rex) | A terminal app and multiplexer in one, from the Ghostty team. Free, [closed source](https://www.superlogical.com/terms). | [No Linux client yet](https://www.superlogical.com/rex/docs/installation), and no OpenBSD server at all, so it can't run on my machines. The license is revocable, and they can end it at any time. My shells don't go in there. |
| [herdr](https://github.com/herdrdev/herdr) | An open source multiplexer built around agents. Own server, socket API, plugin marketplace. | It is the best of the bunch, and it had one idea I wanted: show if an agent is working, blocked or done. helm does that on top of tmux, with no second server. |
| [cmux](https://github.com/manaflow-ai/cmux) | An open source macOS terminal with tabs and notifications for agents. | macOS only. |
| [Warp](https://github.com/warpdotdev/warp) | A terminal that now calls itself an "agentic development environment". | I wanted a terminal. |
| [Zellij](https://github.com/zellij-org/zellij) | A modern open source multiplexer with friendly defaults. | Nothing wrong with it. tmux is already on my servers. |
| [TmuxAI](https://github.com/alvinunreal/tmuxai) | An AI assistant that lives in tmux. | It brings its own assistant. helm works with the agent you have. |
| [tmux-mcp](https://github.com/bnomei/tmux-mcp) | tmux as an MCP server. | I can't type an MCP call. I can type `helm pane run`. |
| [CLI Agent Orchestrator](https://github.com/awslabs/cli-agent-orchestrator), [amux](https://github.com/mixpeek/amux) and friends | Many agents in parallel, one pane each. | A different job. helm is one agent and one human in the same shell. |

If you run ten agents across three Macs and like a sidebar, use one of those. You will be happier.

## Install

You need tmux, the system `ssh`, and a recent stable Rust toolchain.

```sh
git clone https://github.com/crodorg/helm
cd helm
cargo build --release
install -Dm755 target/release/helm ~/.local/bin/helm
```

I run it on Linux against Linux and OpenBSD hosts. The macOS code is still there, but I no longer own a Mac, so treat it as untested.

Then give your agent the skill. It is one Markdown file, [`.pi/skills/helm/SKILL.md`](.pi/skills/helm/SKILL.md), and it teaches the agent when to look, when to type and when to stop. For Claude Code:

```sh
mkdir -p ~/.claude/skills
cp -r .pi/skills/helm ~/.claude/skills/
```

Any agent that can run a shell command can use helm.

## Use

In your own tmux window:

```sh
helm pane open                   # split a pane here
helm pane run 'cargo test'       # run it; get the output and the exit code
helm pane send 'doas rcctl restart httpd'
helm pane wait                   # you type the password; this returns when it's done
helm pane read --delta           # only the new lines
helm pane key C-c                # raw keys, for vim, htop, a pager
helm pane close
```

On another machine:

```sh
helm pane view web               # you watch the remote session in a pane
helm shell run web 'uptime'      # the agent drives it
helm shell send web 'cd /srv'    # the shell keeps its state
helm shell read web
helm open web                    # or attach to it yourself
```

`web` is any Host in your `~/.ssh/config`. `web:deploy` is a second session on the same host. `local` is this machine.

### The rules

The skill gives the agent three rules. They are the point of the tool.

1. **Look before you type.** `read` first, or use `run`, which checks for you.
2. **Say what you will do.** Two sentences at most, before any key lands. The human gets time to say no.
3. **Never type a password.** Stop and tell the human, who types it in the pane.

helm enforces the first one in `run`. The other two are instructions, and an agent can ignore instructions. That is why you watch.

### Verbs

`helm shell <verb> <target>` drives a tmux session on a host. `helm pane <verb> [-l LABEL]` drives a pane in your current window.

| Verb | What it does |
|---|---|
| `open` | Attach to the session, or split the pane. Creates it if it is missing. `helm shell open -d` creates it and stays detached. |
| `run` | Run one command. Prints its output and `exit: N`. Refuses if the pane is busy. Default timeout 30 s. |
| `send` | Type a line and press Enter. |
| `key` | Send raw tmux keys with no Enter: `Up`, `C-c`, `Escape`. |
| `read` | Print the scrollback. `--delta` prints only the lines since the last `--delta`. |
| `wait` | Block until the shell is back at a prompt. |
| `watch` | Block until something happens: `--idle` (same as `wait`), `--match REGEX` in new output, or `--agent`. |
| `list` | List sessions or panes, and the state of what runs in them. |
| `close` | Kill it. |

Only for `helm pane`: `view <target>` opens a viewport onto a remote session, `resize [-x COLS] [-y ROWS]` sets the size, and `reconcile` clears a stale marker.

`wait` and `watch` exit 0 when the condition holds, 124 on a timeout, and 1 when the session is gone.

`helm exec <host> <cmd>` is the plain one-shot: ssh, stream the output, record it, done. Never use it for `sudo` or `doas`. There is no pane, so nobody can answer the prompt.

### Watching another agent

`list` shows a state for each session: `idle`, `working`, `blocked`, `done`, or `busy` for anything it does not know. `watch --agent` blocks until the agent in that pane needs you, and prints the state as its first line.

This matches patterns against the visible screen. It is a good guess, not a promise. The built-in patterns fit the pi CLI. For another agent, set your own in `[agent_state]`; [`config.example.toml`](config.example.toml) shows how.

## Your agent's sandbox does not cover tmux

Read this one if you fence your agent.

The tmux server runs outside the sandbox, so a command that goes through `helm pane`, `helm shell ... local` or `helm exec local` runs outside it too. That is often what you want, and it is why `helm exec local` works that way. If it is not what you want, hide the tmux socket from the sandbox. helm then fails with an error and does not fall back to anything.

This is true of any tool that can reach your tmux socket. helm only says so.

## The audit log

Every `exec`, `shell` and `pane` call adds one JSON line to `~/.local/state/helm/activity.jsonl` (`$XDG_STATE_HOME` is respected; macOS uses `~/Library/Application Support/helm/`). A line records the time, target, command, exit status and the first two lines of any output helm read back. It marks commands that use `doas` or `sudo`.

```sh
helm activity -n 50
```

The log is plain text on your disk and helm does not redact it. Don't put a secret on a command line, and don't print one.

## Looking at your machines

helm also has a few read-only verbs for the hosts behind those sessions. Each one reads over ssh and prints a table. Add `--json` for machine output.

| Verb | Shows |
|---|---|
| `helm ls` | hosts from the config and `~/.ssh/config` |
| `helm show <host>` | one host, and the sites that run on it |
| `helm svc <host>` | services (`rcctl`, `systemctl` or `launchctl`) |
| `helm ps <host>` | top processes by CPU |
| `helm ports <host>` | listening sockets |
| `helm logs <host> [key] [-f]` | the host's logs |
| `helm history [id]` | past `helm exec` runs, with their output |
| `helm auth` | whether ssh-agent holds the keys your hosts need; `--load` adds them |
| `helm vultr` | Vultr instances and monthly cost; needs `$VULTR_API_KEY` |

Two verbs change things: `helm vultr reboot|halt|start|snapshot <id>` and `helm run <key> <host>`, which runs a shortcut from your config. Both refuse without `--yes`. The skill tells the agent to leave them to you.

## Configuration

`helm pane` and `helm shell` need none. For the host verbs:

```sh
mkdir -p ~/.config/helm
cp config.example.toml ~/.config/helm/config.toml
```

The example file explains every option. Two that matter:

- **`os`**: each host is `openbsd`, `linux` or `macos`, and the default is `openbsd`. Set it, or `helm svc` asks a Debian box about `rcctl`. For hosts that come from `~/.ssh/config`, use the `[ssh_config.os]` table.
- **OpenBSD and `helm svc`**: it needs three lines in `doas.conf`:

  ```
  permit nopass <user> cmd rcctl args ls on
  permit nopass <user> cmd rcctl args ls started
  permit nopass <user> cmd rcctl args ls failed
  ```

helm uses the system `ssh` and `ssh-agent`. Ports, keys and jump hosts belong in `~/.ssh/config`. helm never reads a private key and has no passphrase prompt.

## Limits

- `run` takes one line and no interactive programs. For those, use `send`, `wait` and `read --delta`.
- `wait` tells you the prompt is back. It does not tell you if the command worked.
- Busy detection compares the foreground process with a list of known shells. An unusual shell defeats it.
- `read --delta` starts over after `clear` or a full-screen program.
- `watch --match` looks at one screen line at a time, so it misses text that wraps.
- `helm svc` does not know runit or OpenRC.
- A session lives until the host reboots. tmux does not survive that, and neither does your build.

## Development

```sh
make check-fast     # fmt, clippy, tests, file-size cap, debt scan
make check          # the same, plus the coverage floor
```

The tests need no live ssh or tmux.

## License

MIT. See [LICENSE](LICENSE).
