//! Plain-text tables for `--list`: columns sized to their widest cell
//! (Unicode display width, no truncation), two spaces between columns, no
//! trailing spaces. Control characters are shown as `?` (bash parity).

use std::fmt::Write as _;

use unicode_width::UnicodeWidthStr as _;

use crate::model::neon_branch::NeonBranchRow;
use crate::model::worktree::{NeonLink, WorktreeRow};
use crate::sys::gh::PrLookup;
use crate::sys::git::FileStatus;

/// Replaces U+0000–U+001F and U+007F with `?`, like the scripts' `display`.
#[must_use]
pub fn sanitize(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c <= '\u{1f}' || c == '\u{7f}' {
                '?'
            } else {
                c
            }
        })
        .collect()
}

/// Renders `headers` and `rows` as aligned text, one line per row, each
/// ending with `\n`. Cells are sanitized; missing cells are empty.
#[must_use]
pub fn render_table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let lines: Vec<Vec<String>> = std::iter::once(headers.iter().map(|h| sanitize(h)).collect())
        .chain(
            rows.iter()
                .map(|r| r.iter().map(|c| sanitize(c)).collect::<Vec<_>>()),
        )
        .collect();
    let columns = lines.iter().map(Vec::len).max().unwrap_or(0);
    let widths: Vec<usize> = (0..columns)
        .map(|i| {
            lines
                .iter()
                .filter_map(|l| l.get(i))
                .map(|c| c.width())
                .max()
                .unwrap_or(0)
        })
        .collect();
    let mut out = String::new();
    for line in &lines {
        let mut text = String::new();
        for (i, width) in widths.iter().enumerate() {
            let cell = line.get(i).map_or("", String::as_str);
            if i > 0 {
                text.push_str("  ");
            }
            text.push_str(cell);
            text.extend(std::iter::repeat_n(' ', width.saturating_sub(cell.width())));
        }
        out.push_str(text.trim_end_matches(' '));
        out.push('\n');
    }
    out
}

/// `YYYY-MM-DD` (UTC) for seconds since the epoch.
#[must_use]
pub fn format_date(unix_time: i64) -> String {
    // Howard Hinnant's civil_from_days.
    let z = unix_time.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// `#N`, `none` or `?`.
fn pr_number(pr: &PrLookup) -> String {
    match pr {
        PrLookup::Found(pr) => format!("#{}", pr.number),
        PrLookup::None => "none".to_owned(),
        PrLookup::Unknown => "?".to_owned(),
    }
}

pub const WORKTREE_HEADERS: [&str; 9] = [
    "BRANCH",
    "FILES",
    "AHEAD/BEHIND",
    "PR",
    "STATE",
    "RISK",
    "NEON",
    "LAST COMMIT",
    "PATH",
];

/// RISK cell: `blocked` for the main checkout (never removable), else the
/// risk label (`safe`, `unmerged,dirty`…). Same text in `--list` and the TUI.
#[must_use]
pub fn risk_cell(row: &WorktreeRow) -> String {
    if row.is_primary {
        "blocked".to_owned()
    } else {
        row.risks.label()
    }
}

/// The cells of one worktree row, in [`WORKTREE_HEADERS`] order.
#[must_use]
pub fn worktree_cells(row: &WorktreeRow) -> Vec<String> {
    let files = match &row.files {
        FileStatus::Clean => "clean".to_owned(),
        FileStatus::Dirty(files) => format!("dirty ({})", files.len()),
        FileStatus::Unreadable if row.prunable.is_some() => "missing".to_owned(),
        FileStatus::Unreadable => "unknown".to_owned(),
    };
    let ahead_behind = row.ahead_behind.map_or_else(
        || "-".to_owned(),
        |ab| format!("+{}/-{}", ab.ahead, ab.behind),
    );
    let state = match &row.pr {
        PrLookup::Found(pr) => {
            let star = if pr.matches_head(row.head.as_deref().unwrap_or("")) {
                ""
            } else {
                "*"
            };
            format!("{}{star}", pr.state.as_str())
        }
        PrLookup::None => "none".to_owned(),
        PrLookup::Unknown => "unknown".to_owned(),
    };
    let neon = match &row.neon {
        NeonLink::NotConfigured | NeonLink::NoBranch => "-".to_owned(),
        NeonLink::Unknown { .. } => "?".to_owned(),
        NeonLink::Missing { .. } => "none".to_owned(),
        NeonLink::Exists { branch } => branch.state.clone(),
    };
    let last_commit = row.last_commit.as_ref().map_or_else(String::new, |c| {
        format!("{} {}", format_date(c.unix_time), c.subject)
    });
    vec![
        row.branch
            .clone()
            .unwrap_or_else(|| "(detached)".to_owned()),
        files,
        ahead_behind,
        pr_number(&row.pr),
        state,
        risk_cell(row),
        neon,
        last_commit,
        row.path.to_string_lossy().into_owned(),
    ]
}

/// The `worktree cleanup --list` table.
#[must_use]
pub fn worktree_table(rows: &[WorktreeRow]) -> String {
    let cells: Vec<_> = rows.iter().map(worktree_cells).collect();
    render_table(&WORKTREE_HEADERS, &cells)
}

pub const NEON_HEADERS: [&str; 7] = [
    "BRANCH",
    "STATE",
    "UPDATED",
    "GIT BRANCH",
    "WORKTREE",
    "PR",
    "ORPHAN",
];

/// The cells of one Neon row, in [`NEON_HEADERS`] order.
#[must_use]
pub fn neon_cells(row: &NeonBranchRow) -> Vec<String> {
    let updated = row
        .branch
        .updated_at
        .as_deref()
        .map_or_else(String::new, |u| u.chars().take(10).collect());
    let pr = match &row.pr {
        PrLookup::Found(pr) => format!("#{} {}", pr.number, pr.state.as_str()),
        other => pr_number(other),
    };
    vec![
        row.branch.name.clone(),
        row.branch.state.clone(),
        updated,
        row.git_branch.clone().unwrap_or_else(|| "-".to_owned()),
        row.worktree
            .as_ref()
            .map_or_else(|| "-".to_owned(), |p| p.to_string_lossy().into_owned()),
        pr,
        if row.orphan { "yes" } else { "no" }.to_owned(),
    ]
}

/// The `db cleanup --list` table.
#[must_use]
pub fn neon_table(rows: &[NeonBranchRow]) -> String {
    let cells: Vec<_> = rows.iter().map(neon_cells).collect();
    render_table(&NEON_HEADERS, &cells)
}

/// Writes each warning on its own line, sanitized.
///
/// # Errors
///
/// When writing fails.
pub fn write_warnings(err: &mut dyn std::io::Write, warnings: &[String]) -> std::io::Result<()> {
    let mut text = String::new();
    for w in warnings {
        let _ = writeln!(text, "{}", sanitize(w));
    }
    err.write_all(text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aligns_columns_by_display_width() {
        let out = render_table(
            &["A", "B", "C"],
            &[
                vec!["日本".into(), "x".into(), "end".into()],
                vec!["abcde".into(), "yy".into(), String::new()],
            ],
        );
        assert_eq!(out, "A      B   C\n日本   x   end\nabcde  yy\n");
    }

    #[test]
    fn replaces_control_characters() {
        let out = render_table(&["X", "Y"], &[vec!["a\tb\nc\u{7f}".into(), "é".into()]]);
        assert_eq!(out, "X       Y\na?b?c?  é\n");
        assert_eq!(sanitize("ok\u{1b}[31m"), "ok?[31m");
    }

    #[test]
    fn formats_dates() {
        assert_eq!(format_date(0), "1970-01-01");
        assert_eq!(format_date(951_782_400), "2000-02-29");
        assert_eq!(format_date(1_797_292_800), "2026-12-15");
        assert_eq!(format_date(-1), "1969-12-31");
    }
}
