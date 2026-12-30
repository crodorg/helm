//! Agent-state awareness — herdr-inspired screen-rule classification of the
//! agent CLI running inside a tmux session or pane.
//!
//! States, in classification precedence order:
//!   idle     foreground command is a known shell ([`IDLE_SHELLS`])
//!   blocked  a blocked-pattern matches the visible screen (agent waits on a human)
//!   working  a working-pattern matches (agent is thinking/editing)
//!   done     a done-pattern matches (turn finished, prompt waiting)
//!   busy     none of the above (unknown non-shell foreground process)
//!
//! Mechanism (herdr's "screen authority"): capture the *visible screen only*
//! (`capture-pane -p`, no `-S -`) and `grep -E` each class's union regex
//! against it. Visible-screen-only is what keeps it sound — old prompts
//! scroll out of the window, so stale approval boxes can't false-match. It is
//! a heuristic, not a guarantee; `watch --agent` keeps its `--timeout`
//! backstop and two-consecutive-sample confirmation.
//!
//! Built-in patterns are calibrated against real captures of the pi CLI (see
//! plans/agent-state.md task 1); an `[agent_state]` section in config.toml
//! replaces them wholesale.

use anyhow::{Context, Result, anyhow};
use serde::Deserialize;

use crate::runcmd::IDLE_SHELLS;
use crate::tmux::{runner_cmd, shell_quote, tmux_prefix};

/// The three screen-rule pattern classes (extended regexes, `grep -E`).
/// Doubles as the `[agent_state]` config section: when the section is present
/// it REPLACES these defaults wholesale (no merge ambiguity).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct StateRules {
    #[serde(default)]
    pub blocked: Vec<String>,
    #[serde(default)]
    pub working: Vec<String>,
    #[serde(default)]
    pub done: Vec<String>,
}

impl Default for StateRules {
    /// Built-in defaults, each proven against a captured pi screen:
    /// - blocked: the ask-overlay footer (`j/k move … q/Esc cancel`)
    /// - working: the live status widget (disappears once the turn settles)
    /// - done:    the input editor's mode line (absent while the overlay is up)
    fn default() -> Self {
        StateRules {
            blocked: vec!["j/k move.*q/Esc cancel".into()],
            working: vec![r"Working\.\.\.".into()],
            done: vec!["(INSERT|NORMAL|VISUAL) ─$".into()],
        }
    }
}

impl StateRules {
    /// The rules in force: the `[agent_state]` config section when present,
    /// else the built-ins. Config load errors fall back to built-ins — state
    /// classification is advisory and must not break `list`/`watch`.
    pub fn effective() -> Self {
        crate::config::Config::load_silent()
            .ok()
            .and_then(|c| c.agent_state)
            .unwrap_or_default()
    }
}

/// Join a pattern class into one alternation regex: each pattern wrapped in
/// `(…)`, joined with `|`. `None` when the class is empty — an empty ERE
/// matches everything and must never reach grep.
fn union(patterns: &[String]) -> Option<String> {
    if patterns.is_empty() {
        return None;
    }
    Some(
        patterns
            .iter()
            .map(|p| format!("({p})"))
            .collect::<Vec<_>>()
            .join("|"),
    )
}

/// POSIX-sh fragment that classifies one live target into `$__state`.
/// `q_target` is the shell-ready `-t` argument (a quoted session name or a
/// `"$var"` reference); the caller has already handled gone/dead targets.
/// Composed by the `watch --agent` scripts and both list loops so the state
/// machine exists exactly once.
pub(crate) fn classify_fragment(tmux: &str, q_target: &str, rules: &StateRules) -> String {
    let mut greps = String::new();
    let mut first = true;
    for (class, pats) in [
        ("blocked", &rules.blocked),
        ("working", &rules.working),
        ("done", &rules.done),
    ] {
        if let Some(re) = union(pats) {
            let kw = if first { "if" } else { "elif" };
            first = false;
            greps.push_str(&format!(
                "{kw} printf '%s\\n' \"$__scr\" | grep -E -q -- {q}; then __state={class}; ",
                q = shell_quote(&re)
            ));
        }
    }
    let tail = if first {
        // No patterns configured at all: every non-shell process is busy.
        "__state=busy".to_string()
    } else {
        format!("{greps}else __state=busy; fi")
    };
    format!(
        "__c=$({tmux} display-message -p -t {q_target} '#{{pane_current_command}}' 2>/dev/null); \
         __c=${{__c#-}}; \
         case \"$__c\" in {IDLE_SHELLS}) __state=idle ;; *) \
           __scr=$({tmux} capture-pane -p -t {q_target} 2>/dev/null); \
           {tail} ;; \
         esac"
    )
}

/// Host-side loop for `helm shell list`: classify every `helm`/`helm-*`
/// session on the alias's tmux server in ONE runner invocation. Emits
/// `session<TAB>state` per line.
fn build_session_list_script(tmux: &str, rules: &StateRules) -> String {
    let frag = classify_fragment(tmux, "\"$__s\"", rules);
    format!(
        "for __s in $({tmux} list-sessions -F '#{{session_name}}' 2>/dev/null); do \
           case \"$__s\" in helm|helm-*) ;; *) continue ;; esac; \
           {frag}; \
           printf '%s\\t%s\\n' \"$__s\" \"$__state\"; \
         done"
    )
}

/// Host-side loop for `helm pane list`: classify the given panes (ids from a
/// prior `list-panes`) in one local runner invocation. A pane that died in
/// between reports `gone`. Emits `pane_id<TAB>state` per line.
fn build_pane_list_script(tmux: &str, pane_ids: &[String], rules: &StateRules) -> String {
    let frag = classify_fragment(tmux, "\"$__p\"", rules);
    let ids = pane_ids
        .iter()
        .map(|p| shell_quote(p))
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "for __p in {ids}; do \
           __d=$({tmux} display-message -p -t \"$__p\" '#{{pane_dead}}' 2>/dev/null); \
           case \"$__d\" in 1|'') printf '%s\\tgone\\n' \"$__p\"; continue ;; esac; \
           {frag}; \
           printf '%s\\t%s\\n' \"$__p\" \"$__state\"; \
         done"
    )
}

/// Parse the list scripts' `key<TAB>state` output. Pure.
fn parse_state_lines(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in raw.lines() {
        if let Some((k, v)) = line.split_once('\t')
            && !k.is_empty()
            && !v.is_empty()
        {
            out.push((k.to_string(), v.to_string()));
        }
    }
    out
}

/// Map a `helm`/`helm-*` session name to the user-facing target form
/// (`alias` / `alias:label`), e.g. `vps1`, `vps1:deploy`. Pure.
fn session_to_target(alias: &str, session: &str) -> Option<String> {
    if session == "helm" {
        Some(alias.to_string())
    } else {
        session
            .strip_prefix("helm-")
            .map(|label| format!("{alias}:{label}"))
    }
}

/// `helm shell list` engine: helm-* sessions on the alias with their agent
/// state, one runner round-trip. Returns `(target, state)` rows.
pub fn session_states(alias: &str) -> Result<Vec<(String, String)>> {
    let rules = StateRules::effective();
    let script = build_session_list_script(&tmux_prefix(), &rules);
    let out = runner_cmd(alias, &script)
        .output()
        .context("spawn tmux state-list runner")?;
    if !out.status.success() {
        return Err(anyhow!(
            "tmux state-list on {alias} failed (exit {}): {}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(parse_state_lines(&String::from_utf8_lossy(&out.stdout))
        .into_iter()
        .filter_map(|(s, state)| session_to_target(alias, &s).map(|t| (t, state)))
        .collect())
}

/// `helm pane list` helper: agent state for the given local pane ids, one
/// runner round-trip. Returns a `(pane_id, state)` map-like vec; a pane
/// missing from the result should render `-`.
pub fn pane_states(pane_ids: &[String]) -> Result<Vec<(String, String)>> {
    if pane_ids.is_empty() {
        return Ok(Vec::new());
    }
    let rules = StateRules::effective();
    let script = build_pane_list_script(&tmux_prefix(), pane_ids, &rules);
    let out = runner_cmd(crate::tmux::LOCAL_ALIAS, &script)
        .output()
        .context("spawn pane state-list runner")?;
    if !out.status.success() {
        return Err(anyhow!(
            "pane state-list failed (exit {}): {}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(parse_state_lines(&String::from_utf8_lossy(&out.stdout)))
}

/// The pane ids of the `drivable` rows in `helm pane list` output
/// (`name<TAB>kind<TAB>pane_id` rows from `render_pane_list`). Only drivable
/// panes get a state — viewports mirror a remote session and background panes
/// are parked processes. Pure.
pub fn drivable_ids(rows: &[String]) -> Vec<String> {
    rows.iter()
        .filter_map(|r| {
            let mut it = r.split('\t');
            let _name = it.next()?;
            let kind = it.next()?;
            let id = it.next()?;
            (kind == "drivable").then(|| id.to_string())
        })
        .collect()
}

/// Append the agent-state column to `helm pane list` rows: drivable panes get
/// their fetched state (or `-` when missing), everything else `-`. Pure.
pub fn merge_pane_rows(rows: &[String], states: &[(String, String)]) -> Vec<String> {
    rows.iter()
        .map(|r| {
            let mut it = r.split('\t');
            let (_name, kind, id) = (it.next(), it.next(), it.next());
            let state = match (kind, id) {
                (Some("drivable"), Some(id)) => states
                    .iter()
                    .find(|(k, _)| k == id)
                    .map(|(_, v)| v.as_str())
                    .unwrap_or("-"),
                _ => "-",
            };
            format!("{r}\t{state}")
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|p| p.to_string()).collect()
    }

    #[test]
    fn union_wraps_and_joins() {
        assert_eq!(union(&[]), None);
        assert_eq!(union(&s(&["a"])), Some("(a)".into()));
        assert_eq!(union(&s(&["a", "b$"])), Some("(a)|(b$)".into()));
    }

    #[test]
    fn default_rules_carry_the_calibrated_patterns() {
        let r = StateRules::default();
        assert_eq!(r.blocked, s(&["j/k move.*q/Esc cancel"]));
        assert_eq!(r.working, s(&[r"Working\.\.\."]));
        assert_eq!(r.done, s(&["(INSERT|NORMAL|VISUAL) ─$"]));
    }

    #[test]
    fn classify_fragment_orders_blocked_working_done_then_busy() {
        let f = classify_fragment("tmux", "'helm-web'", &StateRules::default());
        // Idle test first, on the foreground command.
        assert!(f.contains("#{pane_current_command}"));
        assert!(f.contains("sh|bash|zsh"));
        assert!(f.contains("__state=idle"));
        // Visible screen only: no `-S -` scrollback flag.
        assert!(f.contains("capture-pane -p -t 'helm-web'"));
        assert!(!f.contains("-S -"));
        // Precedence via if/elif chain.
        let b = f.find("__state=blocked").unwrap();
        let w = f.find("__state=working").unwrap();
        let d = f.find("__state=done").unwrap();
        let u = f.find("__state=busy").unwrap();
        assert!(b < w && w < d && d < u);
    }

    #[test]
    fn classify_fragment_skips_empty_classes() {
        let rules = StateRules {
            blocked: vec![],
            working: s(&["Working"]),
            done: vec![],
        };
        let f = classify_fragment("tmux", "'x'", &rules);
        assert!(!f.contains("__state=blocked"));
        assert!(f.contains("__state=working"));
        assert!(!f.contains("__state=done"));
        assert!(f.contains("__state=busy"));
        // No patterns at all: never greps, everything non-shell is busy.
        let none = StateRules {
            blocked: vec![],
            working: vec![],
            done: vec![],
        };
        let f = classify_fragment("tmux", "'x'", &none);
        assert!(!f.contains("grep"));
        assert!(f.contains("__state=busy"));
    }

    #[test]
    fn session_list_script_filters_helm_sessions() {
        let sc = build_session_list_script("tmux -u", &StateRules::default());
        assert!(sc.contains("list-sessions -F '#{session_name}'"));
        assert!(sc.contains("helm|helm-*"));
        assert!(sc.contains("printf '%s\\t%s\\n' \"$__s\" \"$__state\""));
        assert!(!sc.contains("new-session"));
    }

    #[test]
    fn pane_list_script_checks_death_per_pane() {
        let sc = build_pane_list_script("tmux", &s(&["%3", "%7"]), &StateRules::default());
        assert!(sc.contains("'%3' '%7'"));
        assert!(sc.contains("#{pane_dead}"));
        assert!(sc.contains("\\tgone"));
        assert!(sc.contains("printf '%s\\t%s\\n' \"$__p\" \"$__state\""));
    }

    #[test]
    fn parse_state_lines_keeps_only_wellformed_rows() {
        let rows = parse_state_lines("helm\tdone\nhelm-web\tblocked\nnoise\n\t\nx\t\n");
        assert_eq!(
            rows,
            vec![
                ("helm".to_string(), "done".to_string()),
                ("helm-web".to_string(), "blocked".to_string()),
            ]
        );
    }

    #[test]
    fn session_to_target_maps_like_tmux_list() {
        assert_eq!(session_to_target("vps1", "helm"), Some("vps1".into()));
        assert_eq!(
            session_to_target("vps1", "helm-deploy"),
            Some("vps1:deploy".into())
        );
        assert_eq!(session_to_target("vps1", "other"), None);
    }

    #[test]
    fn drivable_ids_picks_only_drivable_rows() {
        let rows = s(&[
            "helm\tdrivable\t%1",
            "web\tviewport\t%2",
            "build\tbackground\t%3",
            "helm-logs\tdrivable\t%4",
        ]);
        assert_eq!(drivable_ids(&rows), s(&["%1", "%4"]));
        assert!(drivable_ids(&[]).is_empty());
    }

    #[test]
    fn merge_pane_rows_appends_state_or_dash() {
        let rows = s(&["helm\tdrivable\t%1", "web\tviewport\t%2", "x\tdrivable\t%9"]);
        let states = vec![("%1".to_string(), "blocked".to_string())];
        assert_eq!(
            merge_pane_rows(&rows, &states),
            s(&[
                "helm\tdrivable\t%1\tblocked",
                "web\tviewport\t%2\t-",
                "x\tdrivable\t%9\t-",
            ])
        );
    }
}
