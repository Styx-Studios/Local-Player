//! The same flags for an app that denies by default.

use super::{RootFlags, Roots};

/// The flag that lets automation read and write any path.
pub const ANY_PATH_FLAG: &str = "--automation-any-path";

/// What the command line lets automation reach, for an app that denies by default: the roots given,
/// every path with [`ANY_PATH_FLAG`], and with neither no path at all. An app that uses
/// [`RootFlags`] alone confines nothing when no root is given; this is the other choice, taken by
/// using this type in its place.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PathGrants {
    pub roots: RootFlags,
    /// [`ANY_PATH_FLAG`] was given.
    pub any_path: bool,
}

impl PathGrants {
    /// [`RootFlags::take`], which also takes [`ANY_PATH_FLAG`]. It has no value, and together with a
    /// root it is an error: one of the two was not meant.
    ///
    /// It does not know which of the app's own options take a value, and takes the flag also where
    /// such a value was expected (`--connect --automation-any-path`): call it on what is left once
    /// the app took those options out.
    pub fn take(args: &[String]) -> Result<(Self, Vec<String>), String> {
        let mut any_path = false;
        let mut others = Vec::with_capacity(args.len());
        let mut it = args.iter();
        while let Some(arg) = it.next() {
            match arg.as_str() {
                ANY_PATH_FLAG => any_path = true,
                "--" => {
                    others.push(arg.clone());
                    others.extend(it.by_ref().cloned());
                }
                // The next argument is its folder, whatever it looks like.
                "--automation-read-root" | "--automation-write-root" => {
                    others.push(arg.clone());
                    others.extend(it.next().cloned());
                }
                other if other.strip_prefix(ANY_PATH_FLAG).is_some_and(|rest| rest.starts_with('=')) => {
                    return Err(format!("{ANY_PATH_FLAG} takes no value"));
                }
                _ => others.push(arg.clone()),
            }
        }
        let (roots, rest) = RootFlags::take(&others)?;
        let grants = Self { roots, any_path };
        grants.refuse_both()?;
        Ok((grants, rest))
    }

    /// Nothing was asked for: every path is refused.
    pub fn is_empty(&self) -> bool {
        self.roots.is_empty() && !self.any_path
    }

    /// The check for these grants. `None`, which confines nothing, only with [`ANY_PATH_FLAG`];
    /// with no flag, roots that refuse every path. Their errors name the flag that is missing.
    pub fn roots(&self) -> Result<Option<Roots>, String> {
        self.refuse_both()?;
        if self.any_path {
            return Ok(None);
        }
        let roots = self.roots.roots()?.unwrap_or(Roots { read: vec![], write: vec![], names_flags: true });
        Ok(Some(Roots { names_flags: true, ..roots }))
    }

    fn refuse_both(&self) -> Result<(), String> {
        if self.any_path && !self.roots.is_empty() {
            return Err(format!("give either {ANY_PATH_FLAG} or the automation roots, not both"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::super::Access;
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn take(list: &[&str]) -> (PathGrants, Vec<String>) {
        PathGrants::take(&args(list)).unwrap()
    }

    /// A folder every machine has, and a file name in it.
    fn folder() -> (String, String) {
        let dir: PathBuf = std::env::temp_dir();
        (dir.to_string_lossy().into_owned(), dir.join("craft-mcp-grants.svg").to_string_lossy().into_owned())
    }

    #[test]
    fn without_a_flag_every_path_is_refused_and_the_error_names_the_flags() {
        let (_, file) = folder();
        let (grants, rest) = take(&["--headless"]);
        assert!(grants.is_empty());
        assert_eq!(rest, ["--headless"]);
        let roots = grants.roots().unwrap().expect("confined, to nothing");
        for (access, flag) in [(Access::Read, "--automation-read-root"), (Access::Write, "--automation-write-root")] {
            let e = roots.check(&file, access).unwrap_err();
            assert!(e.starts_with("automation filesystem access is not granted"), "{e}");
            assert!(e.contains(flag) && e.contains(ANY_PATH_FLAG) && e.contains(&file), "{e}");
        }
        assert_eq!(roots.describe(), "read none; write none");
    }

    #[test]
    fn a_root_of_one_kind_grants_that_kind_only_and_the_error_names_the_other_flag() {
        let (dir, file) = folder();
        let (grants, _) = take(&["--automation-read-root", &dir]);
        assert!(!grants.is_empty());
        let roots = grants.roots().unwrap().unwrap();
        assert_eq!(roots.check(&file, Access::Read), Ok(()));
        let e = roots.check(&file, Access::Write).unwrap_err();
        assert!(e.contains("--automation-write-root") && !e.contains("--automation-read-root"), "{e}");
    }

    #[test]
    fn only_the_explicit_flag_confines_nothing() {
        let (grants, rest) = take(&["--connect", "7979", "--automation-any-path", "--headless"]);
        assert!(grants.any_path && !grants.is_empty());
        assert_eq!(rest, ["--connect", "7979", "--headless"]);
        assert!(grants.roots().unwrap().is_none());
    }

    /// Never guessed which one was meant, whichever way the grants were made.
    #[test]
    fn every_path_together_with_a_root_is_an_error() {
        let (dir, _) = folder();
        let both = PathGrants { roots: RootFlags { read: vec![dir.clone()], write: vec![] }, any_path: true };
        for e in [PathGrants::take(&args(&["--automation-any-path", "--automation-write-root", &dir])).unwrap_err(), both.roots().unwrap_err()] {
            assert!(e.contains(ANY_PATH_FLAG) && e.contains("root"), "{e}");
        }
    }

    #[test]
    fn the_flag_takes_no_value_and_only_its_exact_name_counts() {
        for bad in ["--automation-any-path=", "--automation-any-path=false", "--automation-any-path=1"] {
            let e = PathGrants::take(&args(&[bad])).unwrap_err();
            assert!(e.contains("takes no value"), "{bad}: {e}");
        }
        let (grants, rest) = take(&["--automation-any-paths", "--automation-any"]);
        assert!(grants.is_empty());
        assert_eq!(rest, ["--automation-any-paths", "--automation-any"]);
    }

    /// As a root's folder, or after `--`, it is not the flag: nothing is granted.
    #[test]
    fn where_it_is_not_a_flag_it_grants_nothing() {
        let (grants, _) = take(&["--automation-read-root", "--automation-any-path"]);
        assert!(!grants.any_path);
        assert_eq!(grants.roots.read, ["--automation-any-path"]);
        let (grants, rest) = take(&["--", "--automation-any-path"]);
        assert!(grants.is_empty());
        assert_eq!(rest, ["--automation-any-path"]);
    }

    /// An app that has not asked for this keeps what it had: no root confines nothing, its errors
    /// are the same, and the new flag is one it does not know.
    #[test]
    fn an_app_on_the_root_flags_alone_sees_no_change() {
        let (dir, file) = folder();
        let (flags, rest) = RootFlags::take(&args(&["--automation-any-path"])).unwrap();
        assert!(flags.is_empty() && flags.roots().unwrap().is_none());
        assert_eq!(rest, ["--automation-any-path"]);
        let (flags, _) = RootFlags::take(&args(&["--automation-read-root", &dir])).unwrap();
        let e = flags.roots().unwrap().unwrap().check(&file, Access::Write).unwrap_err();
        assert_eq!(e, format!("automation filesystem access is not granted: write authority is absent: {file}"));
    }
}
