//! Only server exports enter this module. There is no reverse sync.
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Seek, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use tempfile::{TempDir, tempfile_in};
use tokio::io::AsyncWriteExt;
use zip::ZipArchive;

use crate::{
    api::Api,
    config,
    events::{RunContext, RunEvent},
};

const MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_ENTRIES: usize = 100_000;

#[derive(Default, Serialize, Deserialize)]
struct Manifest {
    files: BTreeSet<PathBuf>,
    #[serde(default)]
    directories: BTreeSet<PathBuf>,
    // A --no-commit sync can remove files still in the Git index.
    #[serde(default)]
    deleted: BTreeSet<PathBuf>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Report {
    pub dir: PathBuf,
    pub files: usize,
    pub added: usize,
    pub modified: usize,
    pub deleted: usize,
    pub commit: Option<String>,
}

pub async fn sync(
    api: &Api,
    dir: PathBuf,
    message: Option<String>,
    config_path: &Path,
    ctx: &RunContext,
) -> Result<Report> {
    let result = download_and_apply(api, dir, message, config_path.to_owned(), ctx).await;
    match &result {
        Ok(report) => ctx.emit(RunEvent::MirrorDone(report.clone())),
        Err(err) => ctx.emit(RunEvent::MirrorFailed(format!("{err:#}"))),
    }
    result
}

fn prepare(dir: PathBuf, config_path: PathBuf) -> Result<(PathBuf, File)> {
    ensure!(
        !dir.as_os_str().is_empty() && !dir.is_symlink(),
        "invalid mirror root"
    );
    fs::create_dir_all(&dir)?;
    let root = dir.canonicalize()?;
    ensure!(
        root.parent().is_some() && Some(&root) != dirs::home_dir().as_ref(),
        "choose a dedicated mirror directory"
    );
    let config = std::path::absolute(config_path)?;
    if let Some(parent) = config.parent() {
        let parent = parent.canonicalize().unwrap_or_else(|_| parent.to_owned());
        ensure!(
            !parent.starts_with(&root) || parent.starts_with(root.join(".cw")),
            "keep the account config outside the mirror or in its protected .cw directory"
        );
    }

    let file = tempfile_in(&root)?;
    Ok((root, file))
}

async fn download_and_apply(
    api: &Api,
    dir: PathBuf,
    message: Option<String>,
    config_path: PathBuf,
    ctx: &RunContext,
) -> Result<Report> {
    ctx.check()?;
    let (root, file) = tokio::task::spawn_blocking(move || prepare(dir, config_path)).await??;
    ctx.emit(RunEvent::MirrorProgress {
        phase: "downloading",
        bytes: 0,
    });
    let (zip, bytes) = ctx
        .cancellable(async {
            let mut response = api.download().await?;
            let mut file = tokio::fs::File::from_std(file);
            let mut bytes = 0u64;
            let mut reported = 0;
            while let Some(chunk) = response.chunk().await? {
                bytes += chunk.len() as u64;
                ensure!(bytes <= MAX_BYTES, "ZIP exceeds 2 GiB download limit");
                file.write_all(&chunk).await?;
                if bytes - reported >= 8 * 1024 * 1024 {
                    ctx.emit(RunEvent::MirrorProgress {
                        phase: "downloading",
                        bytes,
                    });
                    reported = bytes;
                }
            }
            file.flush().await?;
            Ok((file.into_std().await, bytes))
        })
        .await?;
    ctx.emit(RunEvent::MirrorProgress {
        phase: "extracting",
        bytes,
    });
    let context = ctx.clone();
    tokio::task::spawn_blocking(move || apply(&root, zip, message, &context)).await?
}

pub async fn clean(root: PathBuf) -> Result<bool> {
    tokio::task::spawn_blocking(move || {
        ensure!(
            root.is_dir() && !root.is_symlink(),
            "mirror directory missing or unsafe"
        );
        let repo = root.join(".git");
        ensure!(
            repo.is_dir() && !repo.is_symlink(),
            "no standalone Git repository"
        );
        Ok(git(
            &root,
            &[
                "--no-optional-locks",
                "status",
                "--porcelain",
                "-z",
                "--untracked-files=normal",
            ],
        )?
        .is_empty())
    })
    .await?
}

pub(crate) fn protected(path: &Path) -> bool {
    path.iter().any(|part| {
        let name = part.to_string_lossy();
        let name = name.trim_end_matches(['.', ' ']);
        name.eq_ignore_ascii_case(".git") || name.eq_ignore_ascii_case(".cw")
    })
}

pub(crate) fn validate(path: &Path) -> Result<()> {
    ensure!(
        !path.as_os_str().is_empty()
            && path.components().all(|c| matches!(c, Component::Normal(_)))
            && !path.to_string_lossy().contains(['\\', ':', '\0']),
        "unsafe mirror path: {}",
        path.display()
    );
    Ok(())
}

fn extract_file(
    mut input: impl io::Read,
    out: &mut File,
    expected: u64,
    ctx: &RunContext,
) -> Result<()> {
    let mut copied = 0;
    let mut buffer = [0; 64 * 1024];
    loop {
        ctx.check()?;
        let n = input.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        copied += n as u64;
        ensure!(copied <= expected, "invalid ZIP entry size");
        out.write_all(&buffer[..n])?;
    }
    ensure!(copied == expected, "invalid ZIP entry size");
    Ok(())
}

fn unpack(mut zip: File, stage: &Path, ctx: &RunContext) -> Result<Manifest> {
    zip.rewind()?;
    let mut archive = ZipArchive::new(zip).context("invalid workspace ZIP")?;
    ensure!(
        archive.len() <= MAX_ENTRIES,
        "too many entries in workspace ZIP"
    );
    let mut snapshot = Manifest::default();
    let mut remaining = MAX_BYTES;
    for index in 0..archive.len() {
        ctx.check()?;
        let mut entry = archive.by_index(index)?;
        let name = entry.name();
        ensure!(!entry.is_symlink(), "ZIP symlink rejected: {name}");
        ensure!(
            // enclosed_name normalizes away a leading slash in zip 8.
            !name.starts_with('/')
                && !name.contains(['\\', ':', '\0'])
                && !name.split('/').any(|c| c == ".."),
            "unsafe ZIP path: {name}"
        );
        let enclosed = entry.enclosed_name().context("unsafe ZIP path")?;
        let path: PathBuf = enclosed
            .components()
            .filter(|c| !matches!(c, Component::CurDir))
            .collect();
        if path.as_os_str().is_empty() && entry.is_dir() {
            continue;
        }
        validate(&path)?;
        if protected(&path) {
            continue;
        }
        let dest = stage.join(&path);
        if entry.is_dir() {
            fs::create_dir_all(dest)?;
            snapshot.directories.insert(path);
            continue;
        }
        ensure!(
            entry.size() <= remaining,
            "workspace exceeds 2 GiB extraction limit"
        );
        fs::create_dir_all(dest.parent().context("missing ZIP parent")?)?;
        let mut out = File::create_new(dest)?;
        let size = entry.size();
        extract_file(&mut entry, &mut out, size, ctx)?;
        remaining -= size;
        #[cfg(unix)]
        if entry.unix_mode().unwrap_or(0) & 0o111 != 0 {
            use std::os::unix::fs::PermissionsExt;
            out.set_permissions(fs::Permissions::from_mode(0o755))?;
        }
        snapshot.files.insert(path);
    }
    Ok(snapshot)
}

// Check every ancestor before touching a path. A managed file can become a directory.
fn inspect(root: &Path, relative: &Path, old: &BTreeSet<PathBuf>) -> Result<()> {
    validate(relative)?;
    ensure!(!protected(relative), "protected mirror path");
    let mut current = PathBuf::new();
    for part in relative {
        current.push(part);
        match fs::symlink_metadata(root.join(&current)) {
            Ok(meta) if meta.is_dir() => (),
            Ok(meta) if meta.is_file() && (current == relative || old.contains(&current)) => break,
            Ok(_) => bail!("unsafe or conflicting local path: {}", current.display()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn unchanged(src: &Path, dest: &Path) -> Result<bool> {
    let mut a = File::open(src)?;
    let mut b = File::open(dest)?;
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if (a.metadata()?.permissions().mode() ^ b.metadata()?.permissions().mode()) & 0o111 != 0 {
            return Ok(false);
        }
    }
    use std::io::Read;
    let mut left = [0; 16384];
    let mut right = [0; 16384];
    loop {
        let n = a.read(&mut left)?;
        if n == 0 {
            return Ok(true);
        }
        b.read_exact(&mut right[..n])?;
        if left[..n] != right[..n] {
            return Ok(false);
        }
    }
}

fn apply(root: &Path, zip: File, message: Option<String>, ctx: &RunContext) -> Result<Report> {
    let stage = TempDir::new_in(root)?;
    let bytes = zip.metadata()?.len();
    let mut next = unpack(zip, stage.path(), ctx)?;
    ctx.check()?;
    let metadata = root.join(".cw");
    let manifest = metadata.join("mirror-files.json");
    let lock = metadata.join("mirror.lock");
    let git_dir = root.join(".git");
    for path in [&metadata, &manifest, &lock, &git_dir] {
        ensure!(!path.is_symlink(), "refusing symlink {}", path.display());
    }
    if !metadata.try_exists()? {
        fs::create_dir(&metadata)?;
        File::create_new(metadata.join(".gitignore"))?.write_all(b"*\n")?;
    }
    let guard = File::options().create(true).append(true).open(lock)?;
    guard
        .try_lock()
        .context("another mirror sync is in progress")?;
    let old: Manifest = match fs::read(&manifest) {
        Ok(data) => serde_json::from_slice(&data).context("invalid mirror manifest")?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Manifest::default(),
        Err(e) => return Err(e.into()),
    };
    for path in old
        .files
        .iter()
        .chain(&next.files)
        .chain(&old.deleted)
        .chain(&old.directories)
        .chain(&next.directories)
    {
        ctx.check()?;
        inspect(root, path, &old.files)?;
    }
    if message.is_some() {
        if !git_dir.try_exists()? {
            git(root, &["init", "-q"])?;
        }
        ensure!(git_dir.is_dir(), "mirror needs a standalone Git repository");
        ensure!(
            git(root, &["diff", "--cached", "--name-only", "-z"])?.is_empty(),
            "mirror has staged changes, resolve them before syncing"
        );
    }

    // Once mutations begin, finish installing and recording the snapshot together.
    ctx.check()?;
    ctx.emit(RunEvent::MirrorProgress {
        phase: "applying",
        bytes,
    });
    let mut report = Report {
        dir: root.to_owned(),
        files: next.files.len(),
        ..Report::default()
    };
    next.deleted = old.deleted;
    for relative in old.files.difference(&next.files) {
        let dest = root.join(relative);
        if dest.is_file() {
            fs::remove_file(&dest)?;
            report.deleted += 1;
            let mut parent = dest.parent();
            while let Some(path) = parent {
                if path == root || fs::remove_dir(path).is_err() {
                    break;
                }
                parent = path.parent();
            }
        }
        next.deleted.insert(relative.clone());
    }
    for relative in old.directories.iter().rev() {
        if !next.directories.contains(relative) {
            // An untracked local file can keep an obsolete directory alive.
            let _ = fs::remove_dir(root.join(relative));
        }
    }
    for relative in &next.directories {
        fs::create_dir_all(root.join(relative))?;
    }
    for relative in &next.files {
        next.deleted.remove(relative);
        let dest = root.join(relative);
        let src = stage.path().join(relative);
        if dest.is_file() {
            if unchanged(&src, &dest)? {
                continue;
            }
            report.modified += 1;
        } else {
            if dest.is_dir() {
                fs::remove_dir(&dest).context("local directory is not empty")?;
            }
            report.added += 1;
        }
        fs::create_dir_all(dest.parent().context("missing mirror parent")?)?;
        // Rename also avoids writing through hard links to files outside the mirror.
        fs::rename(src, dest)?;
    }
    config::write(&manifest, &next)?;
    if let Some(message) = message {
        report.commit = commit(root, &next, &message)?;
        next.deleted.clear();
        config::write(&manifest, &next)?;
    }
    Ok(report)
}

pub(crate) fn command(root: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(root)
        .env("LC_ALL", "C")
        .args([
            "--git-dir=.git",
            "--work-tree=.",
            "--literal-pathspecs",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "user.name=Courseworks Mirror",
            "-c",
            "user.email=cw@courseworks.example.edu",
        ])
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_OBJECT_DIRECTORY");
    command
}

pub(crate) fn git(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = command(root)
        .args(args)
        .output()
        .context("cannot invoke Git")?;
    ensure!(
        output.status.success(),
        "git {} failed: {}",
        args[0],
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(output.stdout)
}

fn commit(root: &Path, manifest: &Manifest, message: &str) -> Result<Option<String>> {
    let mut paths = tempfile_in(root)?;
    let mut stage = |path: &Path| -> Result<()> {
        paths.write_all(path.to_str().context("non-UTF-8 path")?.as_bytes())?;
        paths.write_all(&[0])?;
        Ok(())
    };
    for path in &manifest.files {
        stage(path)?;
    }
    for path in git(root, &["ls-files", "--deleted", "-z"])?.split(|b| *b == 0) {
        if let Ok(name) = std::str::from_utf8(path)
            && manifest.deleted.contains(Path::new(name))
            && !root.join(name).is_dir()
        {
            stage(Path::new(name))?;
        }
    }
    if paths.stream_position()? == 0 {
        return Ok(None);
    }
    paths.rewind()?;
    let output = command(root)
        .args(["add", "-f", "--pathspec-from-file=-", "--pathspec-file-nul"])
        .stdin(Stdio::from(paths))
        .output()?;
    ensure!(
        output.status.success(),
        "git add failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    if git(root, &["diff", "--cached", "--name-only", "-z"])?.is_empty() {
        return Ok(None);
    }
    git(root, &["commit", "-q", "-m", message])?;
    Ok(Some(
        String::from_utf8(git(root, &["rev-parse", "HEAD"])?)?
            .trim()
            .to_owned(),
    ))
}
