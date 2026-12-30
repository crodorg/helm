//! `helm pane resize` — set a helm pane's width/height in absolute cells.
//! Resolve-only like `wait`/`watch`: it never creates a pane. Split out of
//! pane.rs to keep that file under the per-file line cap.

use std::process::ExitCode;

use anyhow::{Result, anyhow, bail};

use super::{current_pane, find_tagged, log_pane, take_val, tmux_act, tmux_capture, window_of};
use crate::activity::ActivityKind;
use crate::tmux::valid_label;

const USAGE: &str = "usage: helm pane resize [-l LABEL] [-x COLS] [-y ROWS]";

/// Parse `[-l LABEL] [-x COLS] [-y ROWS]`. At least one of -x/-y; each > 0.
pub(super) fn parse_resize(args: &[String]) -> Result<(Option<String>, Option<u32>, Option<u32>)> {
    let (mut label, mut x, mut y) = (None, None, None);
    let cells = |v: String, flag: &str| -> Result<u32> {
        match v.parse::<u32>() {
            Ok(n) if n > 0 => Ok(n),
            _ => bail!("helm pane resize: {flag} requires a positive integer, got `{v}`\n{USAGE}"),
        }
    };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-l" | "--label" => label = Some(take_val(args, &mut i, "-l")?),
            "-x" => x = Some(cells(take_val(args, &mut i, "-x")?, "-x")?),
            "-y" => y = Some(cells(take_val(args, &mut i, "-y")?, "-y")?),
            other => bail!("helm pane resize: unexpected argument `{other}`\n{USAGE}"),
        }
    }
    if x.is_none() && y.is_none() {
        return Err(anyhow!("helm pane resize: give -x and/or -y\n{USAGE}"));
    }
    if let Some(l) = label.as_deref()
        && !valid_target(l)
    {
        bail!(
            "helm pane resize: label must be [A-Za-z0-9._-] (a viewport target may add `:label`): `{l}`"
        );
    }
    Ok((label, x, y))
}

/// A viewport's tag is its target (`alias` or `alias:label`); only those
/// characters may reach the tmux `-f` filter.
pub(super) fn valid_target(t: &str) -> bool {
    let mut parts = t.splitn(2, ':');
    let alias = parts.next().unwrap_or("");
    !alias.is_empty() && valid_label(alias) && parts.next().is_none_or(valid_label)
}

pub(super) fn cmd_resize(args: &[String]) -> Result<ExitCode> {
    let (label, x, y) = parse_resize(args)?;
    let anchor = current_pane()?;
    let win = window_of(&anchor)?;
    let tag = label
        .as_deref()
        .map_or("helm".to_string(), |l| format!("helm-{l}"));
    let mut pane = find_tagged(&win, "@helm_label", &tag)?;
    if pane.is_none()
        && let Some(l) = label.as_deref()
    {
        pane = find_tagged(&win, "@helm_viewport", l)?;
    }
    let Some(pane) = pane else {
        log_pane(ActivityKind::ShellResize, &tag, "", Some(1));
        eprintln!("helm: no drivable pane `{tag}` in this window — open one with `helm pane open`");
        return Ok(ExitCode::FAILURE);
    };
    let (xs, ys) = (x.map(|n| n.to_string()), y.map(|n| n.to_string()));
    let mut v = vec!["resize-pane", "-t", pane.as_str()];
    if let Some(s) = xs.as_deref() {
        v.extend(["-x", s]);
    }
    if let Some(s) = ys.as_deref() {
        v.extend(["-y", s]);
    }
    tmux_act(&v)?;
    log_pane(ActivityKind::ShellResize, &tag, &v[3..].join(" "), Some(0));
    // tmux clamps to what the layout allows — report the real size.
    let size = tmux_capture(&[
        "display-message",
        "-p",
        "-t",
        &pane,
        "#{pane_width}x#{pane_height}",
    ])?;
    println!("{}", size.trim());
    Ok(ExitCode::SUCCESS)
}
