use std::{collections::HashSet, fs, io::Read, path::Path, process::Stdio};

use crate::mirror;
use anyhow::{Context, Result, ensure};
use ratatui::{style::Stylize, text::Line};

const MAX_VIEW: u64 = 1024 * 1024;

#[derive(Default)]
pub struct Diff {
    pub lines: Vec<Line<'static>>,
    pub changed: HashSet<String>,
}

pub struct Preview {
    pub source: &'static str,
    pub lines: Vec<String>,
}

impl Preview {
    pub fn new(source: &'static str, text: &str) -> Self {
        Self {
            source,
            lines: text.lines().map(|s| s.replace('\t', "    ")).collect(),
        }
    }
}

fn style(s: &str) -> Line<'static> {
    let line = Line::from(s.to_owned());
    if s.starts_with("diff --git")
        || s.starts_with("+++ ")
        || s.starts_with("--- ")
        || s.starts_with("commit ")
    {
        line.bold()
    } else if s.starts_with('+') {
        line.green()
    } else if s.starts_with('-') {
        line.red()
    } else if s.starts_with("@@") {
        line.cyan()
    } else {
        line
    }
}

pub fn read(root: &Path) -> Result<Diff> {
    ensure!(
        !root.is_symlink()
            && root
                .join(".git")
                .symlink_metadata()
                .is_ok_and(|m| m.is_dir()),
        "No mirror commit here yet. Press m to sync."
    );
    let head = mirror::command(root)
        .args(["rev-parse", "--verify", "--quiet", "HEAD"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("cannot check mirror HEAD")?;
    if !head.success() {
        return Ok(Diff {
            lines: vec![
                Line::from("No mirror commits yet. Press m to sync once the workspace has files.")
                    .dark_gray(),
            ],
            changed: HashSet::new(),
        });
    }
    let files = mirror::git(
        root,
        &[
            "diff-tree",
            "--root",
            "--no-commit-id",
            "-r",
            "--name-only",
            "-z",
            "HEAD",
        ],
    )?;
    let changed = files
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();

    let mut child = mirror::command(root)
        .args([
            "show",
            "--stat",
            "--patch",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "HEAD",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut bytes = Vec::new();
    let read = child
        .stdout
        .take()
        .unwrap()
        .take(MAX_VIEW + 1)
        .read_to_end(&mut bytes);
    let cropped = bytes.len() as u64 > MAX_VIEW;
    if cropped || read.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    read?;
    ensure!(
        cropped || status.success(),
        "git show failed for mirror HEAD"
    );
    let mut lines: Vec<_> = String::from_utf8_lossy(&bytes).lines().map(style).collect();
    if cropped {
        lines.push(Line::from("… diff truncated at 1 MiB").yellow());
    }
    Ok(Diff { lines, changed })
}

/// Never use a server-supplied path to follow links or open mirror metadata.
pub fn preview(root: &Path, path: &Path) -> Result<String> {
    mirror::validate(path)?;
    ensure!(
        !root.is_symlink() && !mirror::protected(path),
        "unsafe mirror path"
    );
    let mut full = root.to_owned();
    for part in path {
        full.push(part);
        ensure!(!full.is_symlink(), "unsafe link");
    }
    let meta = fs::metadata(&full)?;
    ensure!(
        meta.is_file() && meta.len() <= MAX_VIEW,
        "not a small text file"
    );
    let mut text = String::new();
    fs::File::open(full)?
        .take(MAX_VIEW)
        .read_to_string(&mut text)
        .context("cannot preview file")?;
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unborn_head_shows_an_empty_mirror() {
        let dir = tempfile::tempdir_in("target").unwrap();
        mirror::git(dir.path(), &["init", "--quiet"]).unwrap();
        let diff = read(dir.path()).unwrap();
        assert!(diff.changed.is_empty());
        assert_eq!(diff.lines.len(), 1);
        assert_eq!(
            diff.lines[0].to_string(),
            "No mirror commits yet. Press m to sync once the workspace has files."
        );
        assert_eq!(
            diff.lines[0].style.fg,
            Some(ratatui::style::Color::DarkGray)
        );
    }

    #[test]
    fn diff_reports_the_last_commit_and_ignores_uncommitted_changes() {
        let dir = tempfile::tempdir_in("target").unwrap();
        let root = dir.path();
        mirror::git(root, &["init", "--quiet"]).unwrap();
        fs::write(root.join("first"), "initial\n").unwrap();
        mirror::git(root, &["add", "first"]).unwrap();
        mirror::git(root, &["commit", "-m", "first"]).unwrap();
        assert!(read(root).unwrap().changed.contains("first"));
        fs::write(root.join("next file"), "second\n").unwrap();
        mirror::git(root, &["add", "next file"]).unwrap();
        mirror::git(root, &["commit", "-m", "second"]).unwrap();
        fs::write(root.join("first"), "unsaved\n").unwrap();
        let diff = read(root).unwrap();
        assert_eq!(diff.changed, HashSet::from(["next file".to_owned()]));
        assert!(diff.lines.iter().any(|line| line.to_string() == "+second"));
        assert!(
            !diff
                .lines
                .iter()
                .any(|line| line.to_string().contains("unsaved"))
        );
    }
    #[test]
    fn preview_rejects_escape_and_metadata() {
        let dir = tempfile::tempdir_in("target").unwrap();
        let root = dir.path();
        fs::write(root.join("file"), "text").unwrap();
        assert_eq!(preview(root, Path::new("file")).unwrap(), "text");
        for path in ["../file", "/file", ".cw/manifest", ".git/config"] {
            assert!(preview(root, Path::new(path)).is_err());
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("file", root.join("link")).unwrap();
            assert!(preview(root, Path::new("link")).is_err());
        }
    }
    #[test]
    fn diff_colors_distinguish_header_and_change() {
        assert_eq!(style("+added").style.fg, Some(ratatui::style::Color::Green));
        assert_eq!(style("-gone").style.fg, Some(ratatui::style::Color::Red));
        assert_eq!(style("@@ hunk").style.fg, Some(ratatui::style::Color::Cyan));
        assert!(
            style("+++ b/file")
                .style
                .add_modifier
                .contains(ratatui::style::Modifier::BOLD)
        );
    }
}
