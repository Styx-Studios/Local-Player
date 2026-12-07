//! Build/CI tasks of Local Player RS (suite xtask, minimal version).
//!
//! - `cargo xtask ci` - the local gate, same as the CI: fmt, clippy -D warnings, build, assets, layers, tests,
//!   cargo-deny and the local-libs mirrors (deny/mirror are skipped with a note when the tool is missing).
//! - `cargo xtask assets` - every image/icon/font file is attributed in `assets/ATTRIBUTION.md`; no Adobe assets.
//! - `cargo xtask layers` - the dependency layering of the workspace crates (`xtask/src/layers.rs`).
//! - `cargo xtask wix` - the MSI installer sources still build (local-libs wix-check; Windows only).
//! - `cargo xtask fmt` - `fmt --check` for the workspace's own packages only (never the trees in `libs/`).
//! - `cargo xtask version set X.Y.Z` (or `version X.Y.Z`, the old form) - atomic bump: the app's
//!   Cargo.toml plus a Cargo.lock refresh.
//! - `cargo xtask check` - checks the Cargo.toml version.
//!
//! Dependencies: `serde_json` only (reads `cargo metadata`).

mod assets;
mod layers;
mod wix_check;

use std::fs;
use std::path::PathBuf;
use std::process::Command;

/// The bash that runs this repository's scripts. On Windows, the one Git for Windows installs: a bare
/// `bash` resolves to `System32\bash.exe` first, the WSL launcher, and once WSL has a distribution the
/// script runs inside Linux (no git there, other paths) instead of failing to start. Looked for beside
/// the `git.exe` on the `PATH` (`<Git>\cmd\git.exe`, wherever Git is installed), then in the two
/// default install folders.
fn bash() -> std::path::PathBuf {
    if cfg!(windows) {
        let under = |var: &str, rest: &str| std::env::var_os(var).map(|dir| std::path::PathBuf::from(dir).join(rest));
        let beside_git = std::env::var_os("PATH")
            .and_then(|path| std::env::split_paths(&path).find(|dir| dir.join("git.exe").is_file()))
            .and_then(|cmd| Some(cmd.parent()?.join("bin").join("bash.exe")));
        let found = [beside_git, under("ProgramFiles", "Git/bin/bash.exe"), under("LocalAppData", "Programs/Git/bin/bash.exe")]
            .into_iter()
            .flatten()
            .find(|p| p.is_file());
        if let Some(path) = found {
            return path;
        }
    }
    "bash".into()
}

fn main() {
    let task = std::env::args().nth(1);
    match task.as_deref() {
        Some("version") => {
            let mut args = std::env::args().skip(2);
            let first = args.next().unwrap_or_else(|| die("uso: cargo xtask version set X.Y.Z"));
            // `version set X.Y.Z` é o canônico da suíte; `version X.Y.Z` (antigo) continua aceito.
            let v = if first == "set" { args.next().unwrap_or_else(|| die("uso: cargo xtask version set X.Y.Z")) } else { first };
            version(&v);
        }
        Some("check") => check(),
        Some("fmt") => fmt().unwrap_or_else(|e| die(&e)),
        Some("assets") => assets::run(&root()).unwrap_or_else(|e| die(&e)),
        Some("layers") => layers_cmd().unwrap_or_else(|e| die(&e)),
        Some("ci") => wix_check::around(ci).unwrap_or_else(|e| die(&e)),
        Some("wix") => wix_check::run().unwrap_or_else(|e| die(&e)),
        _ => die("uso: cargo xtask <ci|fmt|assets|layers|wix|version set X.Y.Z|check>"),
    }
}

/// (arquivo, prefixo da linha de versão)
fn version_slots() -> Vec<(String, String)> {
    vec![("Cargo.toml".into(), "version = ".into())]
}

fn read_version(path: &str, prefix: &str) -> String {
    let text = fs::read_to_string(path).unwrap_or_else(|e| die(&format!("ler {path}: {e}")));
    let line = text.lines().find(|l| l.trim_start().starts_with(prefix)).unwrap_or_else(|| die(&format!("{path}: linha `{prefix}` não encontrada")));
    line.trim().strip_prefix(prefix).unwrap().trim().trim_matches('"').to_string()
}

fn set_version(path: &str, prefix: &str, v: &str) {
    let text = fs::read_to_string(path).unwrap_or_else(|e| die(&format!("ler {path}: {e}")));
    let mut out = String::with_capacity(text.len());
    let mut done = false;
    for line in text.lines() {
        if !done && line.trim_start().starts_with(prefix) {
            let indent = line.len() - line.trim_start().len();
            let quote = "\"";
            out.push_str(&line[..indent]);
            out.push_str(prefix);
            out.push_str(quote);
            out.push_str(v);
            out.push_str(quote);
            done = true;
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    fs::write(path, out).unwrap_or_else(|e| die(&format!("escrever {path}: {e}")));
}

fn version(v: &str) {
    if v.split('.').count() != 3 || !v.chars().all(|c| c.is_ascii_digit() || c == '.') {
        die(&format!("versão inválida: {v} (esperado X.Y.Z)"));
    }
    for (path, prefix) in version_slots() {
        set_version(&path, &prefix, v);
        println!("  {path} -> {v}");
    }
    // Refresh do lock (só o pacote local muda).
    let st = Command::new("cargo").args(["update", "--workspace"]).status().unwrap_or_else(|e| die(&format!("cargo update: {e}")));
    if !st.success() {
        die("cargo update falhou");
    }
    println!("  Cargo.lock atualizado");
    check();
}

fn check() {
    let mut vers = Vec::new();
    for (path, prefix) in version_slots() {
        vers.push((path.clone(), read_version(&path, &prefix)));
    }
    let first = vers[0].1.clone();
    let mut ok = true;
    for (path, v) in &vers {
        if v != &first {
            eprintln!("DESSINCRONIZADO: {path} = {v} (esperado {first})");
            ok = false;
        }
    }
    if ok {
        println!("versões sincronizadas: {first}");
    } else {
        std::process::exit(1);
    }
}

fn die(msg: &str) -> ! {
    eprintln!("xtask: {msg}");
    std::process::exit(1);
}

/// Workspace root (parent of the xtask crate).
fn root() -> PathBuf {
    // `cargo run` sets it at run time; prefer that over the compile-time value, which goes stale
    // when the checkout moves and the cached xtask binary isn't rebuilt.
    let dir = std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from).filter(|d| d.join("Cargo.toml").is_file());
    let dir = dir.unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    dir.parent().expect("xtask has a parent dir").to_path_buf()
}

fn cargo() -> Command {
    let mut c = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    c.current_dir(root());
    c
}

fn run(mut cmd: Command, what: &str) -> Result<(), String> {
    eprintln!("$ {what}");
    let status = cmd.status().map_err(|e| format!("{what}: failed to spawn: {e}"))?;
    if status.success() { Ok(()) } else { Err(format!("{what}: exited with {status}")) }
}

fn metadata() -> Result<serde_json::Value, String> {
    let out = cargo().args(["metadata", "--format-version", "1", "--no-deps"]).output().map_err(|e| format!("cargo metadata: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "cargo metadata failed:
{}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    serde_json::from_slice(&out.stdout).map_err(|e| format!("cargo metadata: bad JSON: {e}"))
}

/// `cargo xtask layers`: prints the workspace crates with their layer and fails on a violation.
fn layers_cmd() -> Result<(), String> {
    let crates = layers::from_metadata(&metadata()?)?;
    println!(
        "Dependency layering
"
    );
    println!("{:<28} {:<14} workspace deps", "crate", "layer");
    for c in &crates {
        let ws: Vec<String> = c
            .deps
            .iter()
            .filter(|d| d.workspace)
            .map(|d| {
                let k = match d.kind {
                    layers::DepKind::Normal => "",
                    layers::DepKind::Dev => " (dev)",
                    layers::DepKind::Build => " (build)",
                };
                format!("{}{k}", layers::short_name(&d.name))
            })
            .collect();
        println!("{:<28} {:<14} {}", c.name, layers::describe(layers::classify(&c.name)), ws.join(", "));
    }
    let violations = layers::check(&crates);
    println!();
    if violations.is_empty() {
        println!("OK: {} crates, no layering violations.", crates.len());
        Ok(())
    } else {
        println!("{} violation(s):", violations.len());
        for v in &violations {
            println!("  - {v}");
        }
        Err(format!("{} layering violation(s)", violations.len()))
    }
}

/// The workspace's own package names, for the `fmt` gate: the vendored trees under `libs/` keep their
/// origin formatting style, so they are never formatted here.
fn workspace_packages() -> Result<Vec<String>, String> {
    let value = metadata()?;
    let packages = value["packages"].as_array().ok_or("cargo metadata: no packages list")?;
    let mut names = Vec::with_capacity(packages.len());
    for p in packages {
        names.push(p["name"].as_str().ok_or("cargo metadata: a package has no name")?.to_owned());
    }
    if names.is_empty() {
        return Err("cargo metadata: the workspace lists no packages".into());
    }
    Ok(names)
}

/// `cargo xtask fmt`: checks only the workspace's own packages. `cargo fmt --all` would also reformat
/// the path dependencies under `libs/`, which keep their origin style; the CI runs this same command.
fn fmt() -> Result<(), String> {
    let members = workspace_packages()?;
    let mut c = cargo();
    c.arg("fmt");
    for name in &members {
        c.args(["-p", name]);
    }
    c.args(["--", "--check"]);
    run(c, "cargo fmt -p <workspace members> -- --check")
}

/// `cargo xtask ci`: o gate local — o mesmo que `.github/workflows/ci.yml`, na ordem dele, parando na
/// primeira falha (um build local por vez: `MEMORY.md` §4 do dev-notes).
fn ci() -> Result<(), String> {
    fmt()?;
    let mut c = cargo();
    c.args(["clippy", "--locked", "--workspace", "--all-targets", "--keep-going", "--", "-D", "warnings"]);
    run(c, "cargo clippy --locked --workspace --all-targets -- -D warnings")?;
    let mut c = cargo();
    c.args(["build", "--locked"]);
    run(c, "cargo build --locked")?;
    assets::run(&root())?;
    layers_cmd()?;
    let mut c = cargo();
    c.args(["test", "--locked"]);
    run(c, "cargo test --locked")?;
    let mut c = cargo();
    c.args(["deny", "--version"]);
    if c.output().is_ok_and(|o| o.status.success()) {
        let mut c = cargo();
        c.args(["deny", "--log-level", "error", "check"]);
        run(c, "cargo deny check")?;
    } else {
        eprintln!("aviso: cargo-deny não instalado (cargo install cargo-deny --locked): pulado, o CI roda");
    }
    let mut c = Command::new(bash());
    c.current_dir(root()).arg("scripts/check-mirror.sh");
    match c.status() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("scripts/check-mirror.sh: saiu com {status}")),
        Err(e) => {
            eprintln!("aviso: bash indisponível ({e}): espelhos pulados, o CI roda");
            Ok(())
        }
    }
}
