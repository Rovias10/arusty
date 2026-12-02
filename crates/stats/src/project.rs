//! Nombre de proyecto a partir de un `cwd`. Un worktree cuenta como su repo principal.

use std::fs;
use std::path::Path;

/// Sube desde `cwd` hasta encontrar `.git`.
/// - `.git` es un directorio: el proyecto es ese directorio.
/// - `.git` es un fichero (worktree): sigue `gitdir:` y `commondir` hasta el repo principal.
/// - No hay `.git`: el último componente de `cwd`.
///
/// Funciona aunque `cwd` ya no exista: un worktree borrado dentro de
/// `repo/.claude/worktrees/x` encuentra el `.git` de `repo` al subir.
pub fn resolve_project(cwd: &str) -> String {
    let path = Path::new(cwd);
    for dir in path.ancestors() {
        let git = dir.join(".git");
        if git.is_dir() {
            return name(dir);
        }
        if git.is_file() {
            return main_repo(&git, dir).unwrap_or_else(|| name(dir));
        }
    }
    name(path)
}

fn main_repo(git_file: &Path, dir: &Path) -> Option<String> {
    let gitdir = dir.join(fs::read_to_string(git_file).ok()?.strip_prefix("gitdir:")?.trim());
    let common = gitdir.join(fs::read_to_string(gitdir.join("commondir")).ok()?.trim());
    let common = common.canonicalize().ok()?;
    // `repo/.git` → `repo`. Un repo bare `repo.git` → `repo`.
    if common.file_name()? == ".git" {
        Some(name(common.parent()?))
    } else {
        Some(name(&common).trim_end_matches(".git").to_string())
    }
}

fn name(p: &Path) -> String {
    p.file_name()
        .map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}
