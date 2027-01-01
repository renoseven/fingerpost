// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Puts the version string into `FINGERPOST_VERSION`: `<package version> (<commit>)` when
//! a commit is found, or `<package version>` alone otherwise. The commit comes from Git when
//! this package sits in its own repository, else from the `.cargo_vcs_info.json` that Cargo
//! packs into a published crate.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() -> io::Result<()> {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let vcs_info = manifest_dir.join(".cargo_vcs_info.json");
    let repository = GitRepository::discover(manifest_dir);

    let mut watched = vec![manifest_dir.join("build.rs"), vcs_info.clone()];
    if let Some(repository) = &repository {
        watched.extend(repository.head_watch_candidates());
    }
    // Cargo reruns the script on every build for a path that does not exist.
    watched.retain(|path| path.exists());
    let commit = repository
        .as_ref()
        .and_then(GitRepository::read_short_head_id)
        .or_else(|| read_packaged_id_prefix(&vcs_info));

    let mut out = io::stdout().lock();
    for path in &watched {
        writeln!(out, "cargo::rerun-if-changed={}", path.display())?;
    }
    let version = env!("CARGO_PKG_VERSION");
    match commit {
        Some(commit) => writeln!(
            out,
            "cargo::rustc-env=FINGERPOST_VERSION={version} ({commit})"
        )?,
        None => writeln!(out, "cargo::rustc-env=FINGERPOST_VERSION={version}")?,
    }
    Ok(())
}

/// The Git repository this package is built in.
struct GitRepository {
    package: PathBuf,
    git_dir: PathBuf,
    common_dir: PathBuf,
}

impl GitRepository {
    /// `None` outside Git, and inside a repository this package is not the source of, such as
    /// one it is vendored into.
    fn discover(dir: &Path) -> Option<Self> {
        let text = git(
            dir,
            &[
                "rev-parse",
                "--show-prefix",
                "--absolute-git-dir",
                "--path-format=absolute",
                "--git-common-dir",
            ],
        )?;
        // Not trimmed first: an empty prefix is an empty first line, and trimming would shift
        // the Git directory into its place. The package root is the repository root, so its
        // own repository gives an empty prefix.
        let mut lines = text.lines();
        if !lines.next()?.is_empty() {
            return None;
        }
        Some(Self {
            package: dir.to_path_buf(),
            git_dir: lines.next()?.into(),
            common_dir: lines.next()?.into(),
        })
    }

    /// What moves `HEAD`: `HEAD` itself, `packed-refs`, the loose branch file when it exists,
    /// and the nearest existing ancestor directory of that branch inside `common_dir`. A packed
    /// nested branch has no directory of its own until the next commit writes one, so watching
    /// only the missing parent would drop the path and miss that commit.
    fn head_watch_candidates(&self) -> Vec<PathBuf> {
        let head = self.git_dir.join("HEAD");
        let mut paths = vec![self.common_dir.join("packed-refs")];
        if let Ok(text) = fs::read_to_string(&head)
            && let Some(branch) = text.trim_end().strip_prefix("ref: ")
        {
            let loose = self.common_dir.join(branch);
            if loose.exists() {
                paths.push(loose.clone());
            }
            let mut dir = loose;
            while let Some(parent) = dir.parent() {
                if parent == self.common_dir || parent.starts_with(&self.common_dir) {
                    if parent.exists() {
                        paths.push(parent.to_path_buf());
                        break;
                    }
                    if parent == self.common_dir {
                        break;
                    }
                    dir = parent.to_path_buf();
                } else {
                    break;
                }
            }
        }
        paths.push(head);
        paths
    }

    /// Short object id of `HEAD`, or `None` while the branch has no commit yet.
    fn read_short_head_id(&self) -> Option<String> {
        let text = git(&self.package, &["rev-parse", "--short", "HEAD"])?;
        let id = text.trim();
        (!id.is_empty()).then(|| id.to_owned())
    }
}

/// First seven hex digits of `git.sha1` in `.cargo_vcs_info.json`. Cargo writes the file as
/// flat JSON with one `sha1` key, so finding the key is enough.
fn read_packaged_id_prefix(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let (_, rest) = text.split_once("\"sha1\"")?;
    let rest = rest.trim_start().strip_prefix(':')?.trim_start();
    let (sha, _) = rest.strip_prefix('"')?.split_once('"')?;
    let short = sha.get(..7)?;
    short
        .bytes()
        .all(|byte| byte.is_ascii_hexdigit())
        .then(|| short.to_owned())
}

/// Standard output of `git args` run in `dir`, or `None` when Git is missing, fails, or prints
/// something that is not UTF-8. `GIT_DIR` and `GIT_WORK_TREE` are cleared: a hook or
/// `git rebase --exec` that runs Cargo can export them relative to another directory, and Git
/// would then miss the repository.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

#[cfg(test)]
mod tests {
    use super::GitRepository;
    use std::fs;
    use std::path::PathBuf;

    #[test]
    fn packed_nested_branch_watches_the_nearest_existing_ref_directory() {
        let root =
            std::env::temp_dir().join(format!("fingerpost-build-watch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let common = root.join("common");
        let git_dir = root.join("git");
        fs::create_dir_all(common.join("refs/heads")).unwrap();
        fs::create_dir_all(&git_dir).unwrap();
        fs::write(git_dir.join("HEAD"), "ref: refs/heads/feat/foo\n").unwrap();
        fs::write(common.join("packed-refs"), "# pack-refs with: peeled\n").unwrap();
        let repository = GitRepository {
            package: root.clone(),
            git_dir: git_dir.clone(),
            common_dir: common.clone(),
        };
        let watched = repository.head_watch_candidates();
        assert!(watched.contains(&common.join("packed-refs")));
        assert!(watched.contains(&common.join("refs/heads")));
        assert!(!watched.contains(&common.join("refs/heads/feat")));
        assert!(watched.contains(&git_dir.join("HEAD")));
        let _: PathBuf = watched[0].clone();
        let _ = fs::remove_dir_all(&root);
    }
}
