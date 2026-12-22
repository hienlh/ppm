//! Which checkout a `folder` is in, and whether TypeScript may be run there: it must belong to a project registered in PPM, as
//! links really lead, or be a git worktree of a repository that does.
use crate::{git_repos, platform};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug, PartialEq)]
pub(super) struct Checkout {
    pub root: PathBuf,
    /// The root, then where its `node_modules` links lead when that is elsewhere.
    pub reads: Vec<PathBuf>,
}

fn real(path: &Path) -> Option<PathBuf> {
    fs::canonicalize(path).ok().map(|p| platform::strip_windows_verbatim_path(&p))
}

fn repository_around(path: &Path) -> Option<&Path> {
    path.ancestors().find(|dir| git_repos::is_git_repo(dir))
}

/// The repository `root` is a worktree of. Its `.git` file names the repository's record of it, and that record must name `root`
/// back: anyone can write the first, only `git worktree add` in that repository writes the second.
fn main_repository(root: &Path) -> Option<PathBuf> {
    let said = fs::read_to_string(root.join(".git")).ok()?;
    let record = real(&root.join(said.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim()))?;
    let back = fs::read_to_string(record.join("gitdir")).ok()?;
    if real(record.join(back.trim()).parent()?)? != root {
        return None;
    }
    let worktrees = record.parent().filter(|p| p.file_name().is_some_and(|n| n == "worktrees"))?;
    let git_dir = worktrees.parent()?;
    Some(if git_dir.file_name().is_some_and(|n| n == ".git") { git_dir.parent()?.into() } else { git_dir.into() })
}

/// Blocking. `projects` are the registered folders as PPM has them.
pub(super) fn checkout_of(folder: &str, projects: &[PathBuf]) -> Result<Checkout, String> {
    let asked = Path::new(folder.trim());
    if !asked.is_absolute() {
        return Err("`folder` must be the absolute path of a repository or git worktree.".into());
    }
    let Some(dir) = real(asked).filter(|d| d.is_dir()) else {
        return Err(format!("There is no folder {}.", asked.display()));
    };
    let projects: Vec<PathBuf> = projects.iter().filter_map(|p| real(p)).collect();
    let registered = |path: &Path| projects.iter().any(|p| platform::path_starts_with_root(path, p));
    let allowed = |root: &Path| registered(root) || main_repository(root).is_some_and(|main| registered(&main));

    let Some(root) = repository_around(&dir) else {
        let inside = git_repos::list(&dir);
        let names: Vec<&str> = inside["repos"].as_array().into_iter().flatten().filter_map(|r| r["path"].as_str()).collect();
        // What is in a folder is said only of a folder this tool may look in.
        return Err(if names.is_empty() || !registered(&dir) {
            format!("{} is not in a git repository.", dir.display())
        } else {
            format!("{} holds several repositories; pass one of them as `folder`: {}.", dir.display(), names.join(", "))
        });
    };
    if !allowed(root) {
        return Err(format!(
            "Refused: the repository at {} is not inside a project registered in PPM, nor a git worktree of one that is, so its TypeScript is not run. The user can add it as a project; use rg meanwhile.",
            root.display()
        ));
    }
    let mut reads = vec![root.to_owned()];
    for name in ["node_modules", "node_modules/typescript"] {
        let Some(target) = real(&root.join(name)) else { continue };
        if reads.iter().any(|r| platform::path_starts_with_root(&target, r)) {
            continue;
        }
        if !registered(&target) && !repository_around(&target).is_some_and(allowed) {
            return Err(format!("Refused: {name} in {} leads to {}, outside the projects registered in PPM, so the TypeScript there is not run.", root.display(), target.display()));
        }
        reads.push(target);
    }
    Ok(Checkout { root: root.to_owned(), reads })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git").args(["-c", "user.name=t", "-c", "user.email=t@example.com"]).args(args).current_dir(dir).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    fn repo(path: &Path) -> PathBuf {
        fs::create_dir_all(path).unwrap();
        git(path, &["init", "-q"]);
        git(path, &["commit", "-q", "--allow-empty", "-m", "first"]);
        real(path).unwrap()
    }

    fn find(folder: &Path, projects: &[&Path]) -> Result<Checkout, String> {
        checkout_of(folder.to_str().unwrap(), &projects.iter().map(|p| p.to_path_buf()).collect::<Vec<_>>())
    }

    #[test]
    fn a_folder_of_a_registered_repository_is_its_root() {
        let tmp = tempfile::tempdir().unwrap();
        let app = repo(&tmp.path().join("app"));
        fs::create_dir_all(app.join("src/deep")).unwrap();
        for folder in [app.clone(), app.join("src/deep")] {
            assert_eq!(find(&folder, &[&app]).unwrap(), Checkout { root: app.clone(), reads: vec![app.clone()] });
        }
        assert!(find(Path::new("src"), &[&app]).unwrap_err().contains("absolute"));
        assert!(find(&app.join("gone"), &[&app]).unwrap_err().contains("no folder"));
    }

    #[test]
    fn a_folder_outside_every_project_is_refused_however_it_is_spelled() {
        let tmp = tempfile::tempdir().unwrap();
        let (app, other) = (repo(&tmp.path().join("app")), repo(&tmp.path().join("app-other")));
        assert!(find(&other, &[&app]).unwrap_err().starts_with("Refused"));
        assert!(find(&app.join("../app-other"), &[&app]).unwrap_err().starts_with("Refused"));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&other, app.join("link")).unwrap();
            assert!(find(&app.join("link"), &[&app]).unwrap_err().starts_with("Refused"));
        }
        assert!(find(&app, &[]).unwrap_err().starts_with("Refused"));
    }

    #[test]
    fn a_project_that_is_one_folder_of_a_repository_does_not_open_the_rest_of_it() {
        let tmp = tempfile::tempdir().unwrap();
        let mono = repo(&tmp.path().join("mono"));
        let package = mono.join("packages/a");
        fs::create_dir_all(&package).unwrap();
        let refused = find(&package, &[&package]).unwrap_err();
        assert!(refused.starts_with("Refused") && refused.contains(mono.to_str().unwrap()), "{refused}");
    }

    #[test]
    fn a_worktree_counts_when_its_repository_knows_it() {
        let tmp = tempfile::tempdir().unwrap();
        let app = repo(&tmp.path().join("app"));
        let tree = tmp.path().join("elsewhere/tree");
        git(&app, &["worktree", "add", "-q", "-b", "side", tree.to_str().unwrap()]);
        let tree = real(&tree).unwrap();
        assert_eq!(find(&tree, &[&app]).unwrap().root, tree);

        // The same `.git` file in a folder the repository never made a worktree of.
        let forged = tmp.path().join("forged");
        fs::create_dir_all(&forged).unwrap();
        fs::copy(tree.join(".git"), forged.join(".git")).unwrap();
        assert!(git_repos::is_git_repo(&forged), "the forged file must pass for a repository, or this proves nothing");
        assert!(find(&forged, &[&app]).unwrap_err().starts_with("Refused"));
    }

    #[test]
    fn a_folder_of_several_repositories_names_them() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (repo(&tmp.path().join("work/a")), repo(&tmp.path().join("work/b")));
        let work = a.parent().unwrap();
        let said = find(work, &[work]).unwrap_err();
        assert!(said.contains(a.to_str().unwrap()) && said.contains(b.to_str().unwrap()), "{said}");
        let outside = find(work, &[]).unwrap_err();
        assert!(!outside.contains(b.to_str().unwrap()), "{outside}");
    }

    #[cfg(unix)]
    #[test]
    fn linked_node_modules_are_read_only_where_a_project_is() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let (app, sibling, stranger) = (repo(&tmp.path().join("app")), repo(&tmp.path().join("sibling")), repo(&tmp.path().join("stranger")));
        for dir in [&sibling, &stranger] {
            fs::create_dir_all(dir.join("node_modules/typescript")).unwrap();
        }
        symlink(sibling.join("node_modules"), app.join("node_modules")).unwrap();
        assert_eq!(find(&app, &[&app, &sibling]).unwrap().reads, [app.clone(), sibling.join("node_modules")]);
        assert!(find(&app, &[&app]).unwrap_err().starts_with("Refused: node_modules "));

        fs::remove_file(app.join("node_modules")).unwrap();
        fs::create_dir(app.join("node_modules")).unwrap();
        symlink(stranger.join("node_modules/typescript"), app.join("node_modules/typescript")).unwrap();
        assert!(find(&app, &[&app, &sibling]).unwrap_err().starts_with("Refused: node_modules/typescript "));
    }
}
