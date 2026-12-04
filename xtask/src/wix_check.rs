//! `cargo xtask wix`: the Windows installer sources (`packaging/windows/*.wxs`) still build with WiX.
//! `wix-check.py` (local-libs/scripts) compiles each one with stand-in binaries, in seconds and without a
//! release build, so an MSI error shows up before the tag. Runs at the start of `cargo xtask ci` on
//! Windows; skipped with a note when the script, WiX or Python is missing (the release workflow still
//! builds the real MSI), and the note is repeated when `ci` ends. `WIX_CHECK_REQUIRED=1` turns the skip
//! into an error. The same file in every craft app (the template's copy is the source; check-workflows.py
//! compares them).

use std::path::{Path, PathBuf};
use std::process::Command;

/// Where the script lives, relative to the folder that holds the suite (`C:\Dev`): found by walking up
/// from the repository, so a worktree under `worktree-claude\` finds it too. `WIX_CHECK_PY` overrides.
const SCRIPT: &str = "Styx-Studios-Crates/local-libs/scripts/wix-check.py";

/// `cargo xtask wix`.
pub fn run() -> Result<(), String> {
    check().map(|_| ())
}

/// `cargo xtask ci`: the installer check first, then the gate, then the skip note again (it has
/// scrolled away by then).
pub fn around<F: FnOnce() -> Result<(), String>>(gate: F) -> Result<(), String> {
    let skipped = check()?;
    let result = gate();
    if let Some(note) = skipped {
        eprintln!("note: {note}");
    }
    result
}

/// `Ok(Some(note))` when the check was skipped; with `WIX_CHECK_REQUIRED=1` a skip is an error.
fn check() -> Result<Option<String>, String> {
    if !cfg!(windows) {
        return Ok(None);
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().ok_or("xtask: the crate has no parent folder")?.to_path_buf();
    let Some(script) = find_script(&root) else {
        return skip(format!("{SCRIPT} not found above {} (WIX_CHECK_PY sets it)", root.display()));
    };
    if !works("wix", &["--version"]) {
        return skip("WiX not installed (dotnet tool install --global wix --version 5.0.2)".into());
    }
    // `python` can be the Microsoft Store stub, which exits with an error: then try the launcher.
    let Some(python) = ["python", "py"].into_iter().find(|p| works(p, &["--version"])) else {
        return skip("Python not found".into());
    };
    let dir = root.join("packaging").join("windows");
    let mut sources: Vec<String> = std::fs::read_dir(&dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".wxs"))
        .collect();
    sources.sort();
    for name in sources {
        let text = std::fs::read_to_string(dir.join(&name)).map_err(|e| format!("{name}: {e}"))?;
        // A fragment (the PDF's installer-ui.wxs) is built together with its package by the script.
        if !text.contains("<Package") {
            continue;
        }
        // Per-user and per-machine MSIs come from one source through $(var.Scope).
        let scopes: &[Option<&str>] = if text.contains("$(var.Scope)") { &[Some("perUser"), Some("perMachine")] } else { &[None] };
        for scope in scopes {
            let mut c = Command::new(python);
            c.arg("-I").arg(&script).arg(&root).arg("--worktree").arg(format!("packaging/windows/{name}")).arg("packaging/windows/package.ps1");
            if let Some(s) = scope {
                c.env("WIX_SCOPE", s);
            }
            let status = c.status().map_err(|e| format!("{python} {}: {e}", script.display()))?;
            if !status.success() {
                return Err(format!("wix-check: {name}{} does not build", scope.map(|s| format!(" ({s})")).unwrap_or_default()));
            }
        }
    }
    Ok(None)
}

fn skip(why: String) -> Result<Option<String>, String> {
    let note = format!("installer check skipped: {why}");
    if std::env::var_os("WIX_CHECK_REQUIRED").is_some_and(|v| v == "1") {
        return Err(format!("{note} (WIX_CHECK_REQUIRED=1)"));
    }
    eprintln!("note: {note}");
    Ok(Some(note))
}

fn find_script(root: &Path) -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("WIX_CHECK_PY") {
        return Some(PathBuf::from(p)).filter(|p| p.is_file());
    }
    root.ancestors().map(|a| a.join(SCRIPT)).find(|p| p.is_file())
}

fn works(program: &str, args: &[&str]) -> bool {
    Command::new(program).args(args).output().is_ok_and(|o| o.status.success())
}
