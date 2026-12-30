//! The anchor's right column: where `helm pane open|view` puts a new pane
//! when neither `--below` nor `--size` is given.
//!
//! The operator's layout keeps the anchor (usually a po session) on the left
//! at half width and stacks every other pane — helm panes, po subagents — in
//! ONE column to its right. The column is geometric, not tagged: po applies
//! the same rule from its side (po `open_in_column`), so whichever tool opens
//! first, the other joins its column instead of halving the anchor again.
//!
//! Heights are the only geometry touched after the first split. A width call
//! (`resize-pane -x`, `select-layout`, `-E`) walks up to the root split and
//! re-widths every column — measured on the po side.

use super::{tmux_act, tmux_capture};
use anyhow::{Result, anyhow};

/// One pane of the anchor's right column.
#[derive(Debug, PartialEq)]
pub(super) struct ColPane {
    pub(super) id: String,
    pub(super) top: u32,
    pub(super) height: u32,
}

/// What `column` asks `list-panes` for — the field order `parse_column` reads.
const COL_FMT: &str = "#{pane_id} #{pane_left} #{pane_width} #{pane_top} #{pane_height}";

/// The width share of the anchor's first split, when its column is empty.
const COL_PCT: &str = "50%";

/// The anchor's right column, top to bottom. `-t anchor`, ALWAYS: an
/// untargeted list-panes lists the ATTACHED CLIENT's current window, not the
/// anchor's.
fn column(anchor: &str) -> Result<Vec<ColPane>> {
    let list = tmux_capture(&["list-panes", "-t", anchor, "-F", COL_FMT])?;
    parse_column(&list, anchor).ok_or_else(|| anyhow!("pane {anchor} not in its own window"))
}

/// The pure half of `column`: keep the panes in the NEAREST sub-column past
/// the anchor's right edge (tmux puts a 1-column border between them).
/// Nearest only, so a pane split `-h` inside the column, or a third column,
/// is never split or resized as if it were the column. A pane below the
/// anchor shares its left edge, so it stays out. None when the anchor is not
/// in the list.
pub(super) fn parse_column(list: &str, anchor: &str) -> Option<Vec<ColPane>> {
    let rows: Vec<(&str, [u32; 4])> = list
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let id = it.next()?;
            let mut n = [0u32; 4];
            for v in &mut n {
                *v = it.next()?.parse().ok()?;
            }
            Some((id, n))
        })
        .collect();
    let &(_, [left, width, ..]) = rows.iter().find(|r| r.0 == anchor)?;
    let Some(near) = rows
        .iter()
        .map(|r| r.1[0])
        .filter(|&l| l > left + width)
        .min()
    else {
        return Some(Vec::new());
    };
    let mut col: Vec<ColPane> = rows
        .iter()
        .filter(|r| r.1[0] == near)
        .map(|&(id, [_, _, top, height])| ColPane {
            id: id.into(),
            top,
            height,
        })
        .collect();
    col.sort_unstable_by_key(|p| p.top);
    Some(col)
}

/// The equal height for each pane of `col` (sorted by top): the column's own
/// span, less the n-1 borders, split n ways. The span is the column's, not
/// the window's, so a full-width pane below the column keeps its rows. None
/// when there is nothing to even.
pub(super) fn even_share(col: &[ColPane]) -> Option<u32> {
    let (first, last) = (col.first()?, col.last()?);
    let n = col.len() as u32;
    if n < 2 {
        return None;
    }
    let span = last.top + last.height - first.top;
    Some(span.saturating_sub(n - 1) / n)
}

/// Split a new pane off `anchor`, returning its pane id. `pane_cmd` is the
/// trailing command tmux runs in the pane (a viewport's attach); `None` leaves
/// a default shell. Neither `--below` nor `--size` → the right column (`open`);
/// either one splits the anchor itself, as before the column existed.
pub(super) fn split(
    anchor: &str,
    below: bool,
    size: Option<u32>,
    pane_cmd: Option<&str>,
) -> Result<String> {
    if !below && size.is_none() {
        return open(anchor, pane_cmd);
    }
    let mut v: Vec<String> = vec![
        "split-window".into(),
        "-d".into(),
        if below { "-v".into() } else { "-h".into() },
        "-t".into(),
        anchor.into(),
    ];
    if let Some(s) = size {
        v.push("-l".into());
        v.push(s.to_string());
    }
    v.push("-P".into());
    v.push("-F".into());
    v.push("#{pane_id}".into());
    if let Some(cmd) = pane_cmd {
        v.push(cmd.into());
    }
    let refs: Vec<&str> = v.iter().map(String::as_str).collect();
    Ok(tmux_capture(&refs)?.trim().to_string())
}

/// Open a pane in `anchor`'s right column and return its id. A column that
/// exists gets a `-v` split of its TALLEST pane, then even heights; an empty
/// one gets the anchor split `-h` at `COL_PCT`.
fn open(anchor: &str, pane_cmd: Option<&str>) -> Result<String> {
    let col = column(anchor)?;
    let tallest = col.iter().max_by_key(|p| p.height).map(|p| p.id.clone());
    let mut v = vec!["split-window", "-d", "-P", "-F", "#{pane_id}"];
    match &tallest {
        Some(t) => v.extend(["-v", "-t", t]),
        None => v.extend(["-h", "-l", COL_PCT, "-t", anchor]),
    }
    v.extend(pane_cmd);
    let pane = tmux_capture(&v)?.trim().to_string();
    if tallest.is_some() {
        even(anchor);
    }
    Ok(pane)
}

/// Set each column pane but the LAST to the equal share; the last absorbs
/// the remainder (sizing it too would push the stack back up). Best effort:
/// the new pane exists already, so a failed resize is no reason to fail.
fn even(anchor: &str) {
    let Ok(col) = column(anchor) else {
        return;
    };
    let Some(each) = even_share(&col) else {
        return;
    };
    let each = each.to_string();
    for p in &col[..col.len() - 1] {
        let _ = tmux_act(&["resize-pane", "-t", &p.id, "-y", &each]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // id left width top height. Anchor %0 is the left half of a 254x68
    // window; its column starts at 128 (127 + the 1-column border).
    const WIN: &str = "%0 0 127 0 50\n\
                       %1 128 126 0 34\n\
                       %2 128 126 35 33\n\
                       %3 0 127 51 17\n";

    fn ids(col: &[ColPane]) -> Vec<&str> {
        col.iter().map(|p| p.id.as_str()).collect()
    }

    #[test]
    fn column_keeps_stacked_panes_right_of_anchor() {
        // %1 a helm pane, %2 a po subagent: both count, no tag needed.
        // %3, an editor below the anchor, shares its left edge: out.
        let col = parse_column(WIN, "%0").unwrap();
        assert_eq!(ids(&col), ["%1", "%2"]);
        assert_eq!((col[1].top, col[1].height), (35, 33));
    }

    #[test]
    fn column_is_nearest_only() {
        // %4 is a third column past %1/%2: never part of the anchor's column.
        let list = "%4 200 54 0 68\n%2 128 71 35 33\n%0 0 127 0 68\n%1 128 71 0 34\n";
        assert_eq!(ids(&parse_column(list, "%0").unwrap()), ["%1", "%2"]);
    }

    #[test]
    fn column_empty_or_missing_anchor() {
        assert!(parse_column("%0 0 254 0 68\n", "%0").unwrap().is_empty());
        assert!(parse_column(WIN, "%9").is_none());
    }

    #[test]
    fn even_share_splits_the_column_span_not_the_window() {
        let col = parse_column(WIN, "%0").unwrap();
        // span 68, minus 1 border, two ways.
        assert_eq!(even_share(&col), Some(33));
        assert_eq!(even_share(&col[..1]), None);
        assert_eq!(even_share(&[]), None);
    }
}
