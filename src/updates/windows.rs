//! Asks GitHub for the latest release. It only tells: the download is left to
//! the user, in their browser.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use windows::core::{h, Result, HSTRING};
use windows::Foundation::Uri;
use windows::Web::Http::Filters::{
    HttpBaseProtocolFilter, HttpCacheReadBehavior, HttpCacheWriteBehavior, HttpCookieUsageBehavior,
};
use windows::Web::Http::HttpClient;

use super::Status;
use crate::settings::Settings;

/// Leaves out pre-releases.
const LATEST: &str = "https://api.github.com/repos/razzamatazm/nightport/releases/latest";
/// The page the user is sent to. Fixed, so that no answer can send them elsewhere.
const PAGE: &str = "https://github.com/razzamatazm/nightport/releases/latest";
const DAY: u64 = 24 * 60 * 60;

pub struct Updater {
    status: Arc<Mutex<Status>>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl Updater {
    /// `wake` is called when the status changes.
    pub fn start(settings: &Settings, wake: impl Fn() + Send + Sync + 'static) -> Option<Self> {
        // What an earlier run found still holds until it is installed.
        let status = match &settings.update_found {
            Some(found) if newer(found, env!("CARGO_PKG_VERSION")) => Status::Available(found.clone()),
            _ => Status::Unknown,
        };
        Some(Self { status: Arc::new(Mutex::new(status)), wake: Arc::new(wake) })
    }

    /// Called every frame: runs the daily check when it is due, and keeps
    /// what was found for the next run. `_busy` matters only where the app
    /// installs updates itself.
    pub fn sync(&mut self, settings: &mut Settings, _busy: bool) {
        match &*self.status.lock() {
            Status::Available(found) if settings.update_found.as_ref() != Some(found) => {
                settings.update_found = Some(found.clone());
            }
            Status::Current => settings.update_found = None,
            _ => {}
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| t.as_secs());
        if settings.update_auto && due(settings.update_checked, now) {
            // Written down before the answer: a check that fails waits for the next day too.
            settings.update_checked = now;
            self.ask(false);
        }
    }

    /// Check now, because the user asked.
    pub fn check(&self) {
        self.ask(true);
    }

    pub fn status(&self) -> Status {
        self.status.lock().clone()
    }

    /// Open the download page.
    pub fn get(&self) {
        let _ = std::process::Command::new("explorer").arg(PAGE).spawn();
    }

    fn ask(&self, by_user: bool) {
        let before = {
            let mut status = self.status.lock();
            if *status == Status::Checking {
                return;
            }
            // A daily check leaves the panel as it is until it has an answer.
            if by_user {
                std::mem::replace(&mut *status, Status::Checking)
            } else {
                status.clone()
            }
        };
        let (status, wake) = (self.status.clone(), self.wake.clone());
        let spawned = std::thread::Builder::new().name("update-check".into()).spawn(move || {
            let answer = latest(LATEST);
            if let Err(e) = &answer {
                log::info!("update check: {e}");
            }
            *status.lock() = match answer {
                Ok(version) if newer(&version, env!("CARGO_PKG_VERSION")) => Status::Available(version),
                Ok(_) => Status::Current,
                Err(_) if by_user => Status::Failed,
                Err(_) => before,
            };
            wake();
        });
        if let Err(e) = spawned {
            log::warn!("update check: {e}");
            *self.status.lock() = Status::Failed;
        }
    }
}

/// True once a day has passed since `checked`, or the clock was set back past it.
fn due(checked: u64, now: u64) -> bool {
    now < checked || now - checked >= DAY
}

/// The version of the latest release, as "1.2.3".
fn latest(url: &str) -> std::result::Result<String, String> {
    let body = fetch(url).map_err(|e| e.to_string())?;
    let release: serde_json::Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let tag = release["tag_name"].as_str().unwrap_or_default();
    let version = tag.strip_prefix('v').unwrap_or(tag);
    // Anything else would end up on screen as it came.
    numbers(version).map(|_| version.to_string()).ok_or_else(|| format!("unexpected release tag {tag:?}"))
}

/// Fetched with the system's own HTTP client, which knows the user's proxy
/// and certificates. Nothing is cached and no cookies are kept or sent.
fn fetch(url: &str) -> Result<String> {
    let filter = HttpBaseProtocolFilter::new()?;
    filter.SetAllowUI(false)?;
    filter.SetCookieUsageBehavior(HttpCookieUsageBehavior::NoCookies)?;
    let cache = filter.CacheControl()?;
    cache.SetReadBehavior(HttpCacheReadBehavior::NoCache)?;
    cache.SetWriteBehavior(HttpCacheWriteBehavior::NoCache)?;
    let client = HttpClient::Create(&filter)?;
    // GitHub refuses a request without one.
    client.DefaultRequestHeaders()?.UserAgent()?.TryParseAdd(h!("Nightport"))?;
    let response = client.GetAsync(&Uri::CreateUri(&HSTRING::from(url))?)?.join()?;
    response.EnsureSuccessStatusCode()?;
    Ok(response.Content()?.ReadAsStringAsync()?.join()?.to_string())
}

fn numbers(version: &str) -> Option<[u32; 3]> {
    let parts: Option<Vec<u32>> = version.split('.').map(|part| part.parse().ok()).collect();
    parts?.try_into().ok()
}

fn newer(version: &str, than: &str) -> bool {
    matches!((numbers(version), numbers(than)), (Some(a), Some(b)) if a > b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_as_numbers() {
        assert!(newer("1.0.1", "1.0.0"));
        assert!(newer("1.10.0", "1.9.9"));
        assert!(newer("2.0.0", "1.99.99"));
        assert!(!newer("1.0.0", "1.0.0"));
        assert!(!newer("0.9.0", "1.0.0"));
        // What is not a plain version never counts as newer.
        for odd in ["", "2", "2.0", "2.0.0-beta", "2.0.0.0", "latest"] {
            assert!(!newer(odd, "1.0.0"), "{odd}");
        }
    }

    #[test]
    fn a_check_is_due_once_a_day() {
        assert!(due(0, 1_800_000_000));
        assert!(!due(1_800_000_000, 1_800_000_000 + DAY - 1));
        assert!(due(1_800_000_000, 1_800_000_000 + DAY));
        assert!(due(1_800_000_000, 1_700_000_000), "the clock was set back");
    }

    #[test]
    fn no_check_is_made_until_the_user_turns_it_on() {
        let mut settings = Settings::default();
        let mut updater = Updater::start(&settings, || {}).unwrap();
        updater.sync(&mut settings, false);
        assert_eq!((settings.update_checked, updater.status()), (0, Status::Unknown));
    }

    #[test]
    fn a_found_version_is_remembered_until_it_is_installed() {
        let with = |found: &str| Settings { update_found: Some(found.into()), ..Settings::default() };
        let status = |s: &Settings| Updater::start(s, || {}).unwrap().status();
        assert_eq!(status(&with("999.0.0")), Status::Available("999.0.0".into()));
        assert_eq!(status(&with(env!("CARGO_PKG_VERSION"))), Status::Unknown);
    }

    /// Goes out to GitHub, for a project sure to have a release.
    #[test]
    #[ignore = "needs the network"]
    fn the_latest_release_is_read_from_github() {
        let version = latest("https://api.github.com/repos/sparkle-project/Sparkle/releases/latest").unwrap();
        assert!(newer(&version, "2.10.0"), "{version}");
        assert!(latest("https://api.github.com/repos/sparkle-project/none/releases/latest").is_err());
    }
}
