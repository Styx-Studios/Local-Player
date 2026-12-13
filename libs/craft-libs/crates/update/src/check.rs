//! The update check of an app: which release to offer, asked of github.com's release pages.
//!
//! GitHub's REST API allows 60 anonymous requests an hour per address, which a household or an
//! office behind one address runs out of with a few apps open. The pages cost no API quota: the
//! `releases/latest` redirect names the newest stable tag (one `HEAD`), and only when that tag is
//! an update is the release's `SHA256SUMS.txt` read, which lists every file with its checksum. The
//! download links are built from the repository's own `releases/download/<tag>/` prefix.

use crate::app::App;
use crate::release::{self, Release};
use crate::version;

/// A GET of github.com: the redirect target of a URL, or a small text file. `Ok(None)` is a 404.
pub(crate) type Get<'a> = &'a dyn Fn(&str) -> Result<Option<String>, String>;

/// The release to offer a copy of `app` running `current_version`, if any. `redirect` reads where a
/// URL redirects to, `text` fetches a small file; both only ever see `https://github.com/` URLs.
pub(crate) fn latest_by_pages(app: &App, current_version: &str, redirect: Get<'_>, text: Get<'_>) -> Result<Option<Release>, String> {
    // The current repository first; each former one only when that says it has no releases (an
    // error ends the search: it says nothing about the repository).
    for repo in std::iter::once(app.repo).chain(app.former_repos.iter().copied()) {
        let Some(tag) = latest_tag(repo, redirect)? else { continue };
        let Some(found) = version::parse(&tag) else {
            return Err(format!("the latest release's tag {tag} isn't a version, so it can't be compared"));
        };
        let candidate = Release { version: Some(found), ..release::release_from_sums(repo, &tag, &[]) };
        if offered(candidate, current_version).is_none() {
            log::info!("{}: the latest release is {tag}; running {current_version}, nothing to offer", app.name);
            return Ok(None);
        }
        let sums_url = format!("{}{tag}/SHA256SUMS.txt", release::download_prefix(repo));
        let Some(sums) = text(&sums_url)? else {
            return Err(format!("{} {tag} publishes no SHA256SUMS.txt, so it can't be verified. Download it from {}", app.name, app.releases_url()));
        };
        let found = release::release_from_sums(repo, &tag, &release::parse_sha256sums(&sums));
        log::info!("{}: {tag} is an update for {current_version} ({} files in SHA256SUMS.txt)", app.name, found.assets.len() - 1);
        return Ok(Some(found));
    }
    Ok(None)
}

/// The tag `repo`'s `releases/latest` redirects to. `Ok(None)` when the repository exists and has
/// no published release (the redirect to its release list). A renamed repository's redirect to the
/// new name's `releases/latest` is followed once. Anything else is refused: the tag must come from
/// the repository's own `https://github.com/<repo>/releases/tag/<tag>`, and a 404 (no such
/// repository) is an error, not "no releases".
fn latest_tag(repo: &str, redirect: Get<'_>) -> Result<Option<String>, String> {
    let asked = format!("https://github.com/{repo}/releases/latest");
    let missing = || format!("github.com has no repository {repo}");
    let mut location = redirect(&asked)?.ok_or_else(missing)?;
    if let Some(next) = release::latest_hop(&location, repo, &asked) {
        location = redirect(&next)?.ok_or_else(missing)?;
    }
    if let Some(tag) = release::tag_from_redirect(&location, repo) {
        return Ok(Some(tag));
    }
    let no_releases = release::repo_aliases(repo).into_iter().any(|r| location == format!("https://github.com/{r}/releases"));
    if no_releases { Ok(None) } else { Err(format!("github.com sent the latest release of {repo} to an unexpected place")) }
}

/// `release` when it is an update for a copy running `current_version`: both versions read, the
/// release a stable one, and [`version::offers_update`] says so.
pub(crate) fn offered(release: Release, current_version: &str) -> Option<Release> {
    let running = version::parse(current_version)?;
    let latest = release.version.as_ref()?;
    (version::is_stable(latest) && version::offers_update(latest, &running)).then_some(release)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::suite::LOCALWRITER;

    const HASH: &str = "8c3f1b9e0a6d4c2f7e5b3a1d9c8e7f6a5b4c3d2e1f0a9b8c7d6e5f4a3b2c1d0e";
    const LATEST: &str = "https://github.com/Styx-Studios/Local-Writer/releases/latest";

    /// github.com as a test sees it: where `releases/latest` points, and the sums of each tag.
    struct Site {
        latest: Result<Option<String>, String>,
        sums: Option<String>,
        asked: RefCell<Vec<String>>,
    }

    impl Site {
        fn at(tag: &str) -> Self {
            let sums = format!("{HASH}  localwriter-{v}-windows-x64.msi\n{HASH}  localwriter-{v}-linux-x86_64.AppImage\n", v = &tag[1..]);
            Self {
                latest: Ok(Some(format!("https://github.com/Styx-Studios/Local-Writer/releases/tag/{tag}"))),
                sums: Some(sums),
                asked: RefCell::default(),
            }
        }

        fn check(&self, app: &App, running: &str) -> Result<Option<Release>, String> {
            let redirect = |url: &str| {
                self.asked.borrow_mut().push(format!("HEAD {url}"));
                if url == LATEST { self.latest.clone() } else { Ok(None) }
            };
            let text = |url: &str| {
                self.asked.borrow_mut().push(format!("GET {url}"));
                Ok(self.sums.clone())
            };
            latest_by_pages(app, running, &redirect, &text)
        }
    }

    #[test]
    fn an_update_comes_from_the_release_pages_with_its_checksums() {
        let site = Site::at("v1.2.0");
        let release = site.check(&LOCALWRITER, "1.1.0").unwrap().expect("an update");
        assert_eq!(release.tag, "v1.2.0");
        assert_eq!(release.version, version::parse("1.2.0"));
        let msi = release.assets.iter().find(|a| a.name == "localwriter-1.2.0-windows-x64.msi").expect("the MSI");
        assert_eq!(msi.url, "https://github.com/Styx-Studios/Local-Writer/releases/download/v1.2.0/localwriter-1.2.0-windows-x64.msi");
        assert_eq!(msi.sha256.as_deref(), Some(HASH));
        // One redirect and one small file, never the REST API and its hourly limit.
        assert_eq!(
            *site.asked.borrow(),
            [format!("HEAD {LATEST}"), "GET https://github.com/Styx-Studios/Local-Writer/releases/download/v1.2.0/SHA256SUMS.txt".into()]
        );
    }

    #[test]
    fn an_up_to_date_copy_costs_one_redirect() {
        let site = Site::at("v1.2.0");
        assert_eq!(site.check(&LOCALWRITER, "1.2.0").unwrap(), None);
        assert_eq!(site.check(&LOCALWRITER, "1.3.0").unwrap(), None, "a newer copy is not offered an older release");
        assert!(site.asked.borrow().iter().all(|a| a.starts_with("HEAD ")), "{:?}", site.asked.borrow());
    }

    #[test]
    fn a_build_from_main_is_not_offered_the_release_it_already_contains() {
        let site = Site::at("v0.17.0");
        assert_eq!(site.check(&LOCALWRITER, "0.17.0-integration.20261029.f5b3f123").unwrap(), None);
        assert_eq!(site.check(&LOCALWRITER, "0.16.5-dev").unwrap().map(|r| r.tag), Some("v0.17.0".into()));
        assert_eq!(site.check(&LOCALWRITER, "0.17.0-rc.2").unwrap().map(|r| r.tag), Some("v0.17.0".into()));
        assert_eq!(site.check(&LOCALWRITER, "not a version").unwrap(), None);
    }

    #[test]
    fn a_tag_that_is_not_a_version_is_refused() {
        let site = Site::at("v1.0.0");
        let mut site = site;
        site.latest = Ok(Some("https://github.com/Styx-Studios/Local-Writer/releases/tag/nightly".into()));
        let error = site.check(&LOCALWRITER, "1.0.0").unwrap_err();
        assert!(error.contains("isn't a version"), "{error}");
    }

    #[test]
    fn a_prerelease_tag_is_never_offered() {
        let site = Site::at("v2.0.0-rc.1");
        assert_eq!(site.check(&LOCALWRITER, "1.0.0").unwrap(), None);
    }

    #[test]
    fn a_release_without_checksums_is_not_offered_as_installable() {
        let mut site = Site::at("v1.2.0");
        site.sums = None;
        let error = site.check(&LOCALWRITER, "1.1.0").unwrap_err();
        assert!(error.contains("SHA256SUMS.txt"), "{error}");
    }

    #[test]
    fn a_redirect_anywhere_else_is_refused() {
        for elsewhere in [
            "https://evil.example/Styx-Studios/Local-Writer/releases/tag/v9.0.0",
            "http://github.com/Styx-Studios/Local-Writer/releases/tag/v9.0.0",
            "https://github.com/Someone/Else/releases/tag/v9.0.0",
            "https://github.com/Styx-Studios/Local-Writer/releases/tag/v9.0.0/../../x",
        ] {
            let mut site = Site::at("v1.2.0");
            site.latest = Ok(Some(elsewhere.into()));
            assert!(site.check(&LOCALWRITER, "1.0.0").is_err(), "{elsewhere}");
            assert!(site.asked.borrow().iter().all(|a| a.starts_with("HEAD ")), "nothing fetched after {elsewhere}");
        }
    }

    #[test]
    fn a_failed_redirect_is_an_error_and_no_releases_is_none() {
        let mut site = Site::at("v1.2.0");
        site.latest = Err("couldn't reach github.com (timed out)".into());
        assert_eq!(site.check(&LOCALWRITER, "1.0.0"), Err("couldn't reach github.com (timed out)".into()));
        // No published release: github.com answers the release list.
        site.latest = Ok(Some("https://github.com/Styx-Studios/Local-Writer/releases".into()));
        assert_eq!(site.check(&LOCALWRITER, "1.0.0"), Ok(None));
        // A 404 says the repository isn't there, not that it is up to date.
        site.latest = Ok(None);
        let error = site.check(&LOCALWRITER, "1.0.0").unwrap_err();
        assert!(error.contains("no repository"), "{error}");
    }

    /// A 404 for the current repository never sends the check to a former one.
    #[test]
    fn a_missing_repository_does_not_fall_back_to_a_former_one() {
        let app = crate::release::RENAMED_FOR_TESTS;
        let asked = RefCell::new(Vec::new());
        let redirect = |url: &str| {
            asked.borrow_mut().push(url.to_string());
            Ok(None)
        };
        assert!(latest_by_pages(&app, "0.9.0", &redirect, &|_| Ok(None)).is_err());
        assert_eq!(*asked.borrow(), [LATEST]);
    }

    /// A copy built before the rename asks the old name; GitHub answers 301 to the new name's
    /// `releases/latest`, which is asked once more. A second hop is refused.
    #[test]
    fn a_renamed_repository_is_followed_one_hop() {
        let old = App { repo: "Anon5T4R/local-office", former_repos: &[], ..LOCALWRITER };
        let asked = RefCell::new(Vec::new());
        let redirect = |url: &str| {
            asked.borrow_mut().push(url.to_string());
            Ok(Some(match url {
                "https://github.com/Anon5T4R/local-office/releases/latest" => LATEST.to_string(),
                _ => "https://github.com/Styx-Studios/Local-Writer/releases/tag/v1.0.0".to_string(),
            }))
        };
        let text = |_: &str| Ok(Some(format!("{HASH}  localwriter-1.0.0-windows-x64.msi\n")));
        let release = latest_by_pages(&old, "0.9.0", &redirect, &text).unwrap().expect("the release under the new name");
        assert_eq!(release.tag, "v1.0.0");
        assert_eq!(*asked.borrow(), ["https://github.com/Anon5T4R/local-office/releases/latest", LATEST]);

        let looping =
            |url: &str| Ok(Some(if url == LATEST { "https://github.com/Anon5T4R/local-office/releases/latest" } else { LATEST }.to_string()));
        assert!(latest_by_pages(&old, "0.9.0", &looping, &text).is_err(), "only one hop");
    }

    /// A renamed repository: its new home has no release yet, so the former one is asked.
    #[test]
    fn a_former_repository_is_asked_when_the_current_one_has_no_releases() {
        let app = crate::release::RENAMED_FOR_TESTS;
        let asked = RefCell::new(Vec::new());
        let redirect = |url: &str| {
            asked.borrow_mut().push(url.to_string());
            Ok(Some(
                match url {
                    "https://github.com/Anon5T4R/local-office/releases/latest" => "https://github.com/Anon5T4R/local-office/releases/tag/v1.0.0",
                    // The new home exists and has no release yet.
                    _ => "https://github.com/Styx-Studios/Local-Writer/releases",
                }
                .to_string(),
            ))
        };
        let text = |_: &str| Ok(Some(format!("{HASH}  localwriter-1.0.0-windows-x64.msi\n")));
        let release = latest_by_pages(&app, "0.9.0", &redirect, &text).unwrap().expect("the former repository's release");
        assert_eq!(release.assets[0].url, "https://github.com/Anon5T4R/local-office/releases/download/v1.0.0/localwriter-1.0.0-windows-x64.msi");
        assert_eq!(*asked.borrow(), [LATEST, "https://github.com/Anon5T4R/local-office/releases/latest"]);
    }
}
