use std::{cmp::Ordering, time::Duration};

use gpui_kit::component::{ActiveTheme, Disableable, button::Button, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use semver::Version;
use serde::Deserialize;
use tokio::runtime::Handle;

use crate::{Desktop, Language, status_text};

const REPOSITORY: &str = "https://github.com/maciekb/pasmo";
const ISSUES: &str = "https://github.com/maciekb/pasmo/issues";
const API: &str = "https://api.github.com/repos/maciekb/pasmo/releases";

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct NewRelease {
    version: Version,
    url: String,
}

fn choose_release(
    current: &Version,
    releases: impl IntoIterator<Item = Release>,
) -> Option<NewRelease> {
    releases
        .into_iter()
        .filter(|r| !r.draft)
        .filter_map(|release| {
            let version = Version::parse(
                release
                    .tag_name
                    .strip_prefix('v')
                    .unwrap_or(&release.tag_name),
            )
            .ok()?;
            if (current.pre.is_empty() && (release.prerelease || !version.pre.is_empty()))
                || version.cmp_precedence(current) != Ordering::Greater
            {
                return None;
            }
            let mut url = reqwest::Url::parse(REPOSITORY).ok()?;
            url.path_segments_mut()
                .ok()?
                .extend(["releases", "tag", &release.tag_name]);
            Some(NewRelease {
                version,
                url: url.into(),
            })
        })
        .max_by(|a, b| a.version.cmp_precedence(&b.version))
}

async fn fetch_updates() -> Result<Option<NewRelease>, ()> {
    let current = Version::parse(env!("CARGO_PKG_VERSION")).map_err(|_| ())?;
    let client = reqwest::Client::builder()
        .user_agent(concat!("pasmo/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|_| ())?;
    let mut best: Option<NewRelease> = None;
    let mut published = 0usize;
    let mut valid = 0usize;
    for page in 1..=100 {
        let response = client
            .get(API)
            .query(&[("per_page", 100), ("page", page)])
            .send()
            .await
            .map_err(|_| ())?
            .error_for_status()
            .map_err(|_| ())?;
        let releases: Vec<Release> = response.json().await.map_err(|_| ())?;
        let count = releases.len();
        published += releases.iter().filter(|release| !release.draft).count();
        valid += releases
            .iter()
            .filter(|release| {
                !release.draft
                    && Version::parse(
                        release
                            .tag_name
                            .strip_prefix('v')
                            .unwrap_or(&release.tag_name),
                    )
                    .is_ok()
            })
            .count();
        if let Some(candidate) = choose_release(&current, releases)
            && best.as_ref().is_none_or(|old| {
                candidate.version.cmp_precedence(&old.version) == Ordering::Greater
            })
        {
            best = Some(candidate);
        }
        if count < 100 {
            return if published > 0 && valid == 0 {
                Err(())
            } else {
                Ok(best)
            };
        }
    }
    Err(())
}

fn diagnostics() -> String {
    format!(
        "pasmo {}\nCommit: {}\nPlatform: {}\nArchitecture: {}",
        env!("CARGO_PKG_VERSION"),
        env!("PASMO_BUILD_COMMIT"),
        std::env::consts::OS,
        std::env::consts::ARCH
    )
}

fn resource(name: &str) -> Option<String> {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let executable = std::env::current_exe().ok()?;
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let dir = executable.parent()?;
    #[cfg(target_os = "macos")]
    let path = dir.join("../Resources").join(name);
    #[cfg(target_os = "windows")]
    let path = dir.join(name);
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let path = std::path::Path::new("/usr/lib/pasmo").join(name);
    if !path.is_file() {
        return None;
    }
    reqwest::Url::from_file_path(path).ok().map(Into::into)
}

enum UpdateState {
    Idle,
    Checking,
    Current,
    Available(NewRelease),
    Error,
}

pub(super) struct About {
    desktop: Entity<Desktop>,
    runtime: Handle,
    update: UpdateState,
    copied: bool,
    license: Option<String>,
    notice: Option<String>,
}

impl About {
    fn new(desktop: Entity<Desktop>, runtime: Handle, cx: &mut Context<Self>) -> Self {
        cx.observe(&desktop, |_, _, cx| cx.notify()).detach();
        Self {
            desktop,
            runtime,
            update: UpdateState::Idle,
            copied: false,
            license: resource("LICENSE.txt"),
            notice: resource("ThirdPartyNotices.txt"),
        }
    }

    fn check(&mut self, cx: &mut Context<Self>) {
        if matches!(self.update, UpdateState::Checking) {
            return;
        }
        self.update = UpdateState::Checking;
        cx.notify();
        let job = self.runtime.spawn(fetch_updates());
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                this.update = match result {
                    Ok(Ok(Some(release))) => UpdateState::Available(release),
                    Ok(Ok(None)) => UpdateState::Current,
                    _ => UpdateState::Error,
                };
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for About {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let l = self.desktop.read(cx).language;
        let title = l.tr("About pasmo", "O programie pasmo");
        window.set_window_title(title);
        let update_status = match &self.update {
            UpdateState::Idle => l
                .tr(
                    "Updates are checked only when requested.",
                    "Aktualizacje są sprawdzane tylko na żądanie.",
                )
                .to_owned(),
            UpdateState::Checking => l
                .tr("Checking for updates…", "Sprawdzanie aktualizacji…")
                .to_owned(),
            UpdateState::Current => l
                .tr("pasmo is up to date.", "pasmo jest aktualne.")
                .to_owned(),
            UpdateState::Available(release) => format!(
                "{} {}",
                l.tr("New version available:", "Dostępna nowa wersja:"),
                release.version
            ),
            UpdateState::Error => l
                .tr(
                    "Could not check for updates. Check your connection and try again.",
                    "Nie udało się sprawdzić aktualizacji. Sprawdź połączenie i spróbuj ponownie.",
                )
                .to_owned(),
        };
        let release_url = match &self.update {
            UpdateState::Available(r) => Some(r.url.clone()),
            _ => None,
        };
        let notice = self.notice.clone();
        let license = self.license.clone();
        v_flex().id("about-content").size_full().overflow_y_scroll().p_5().gap_3().bg(cx.theme().background).text_color(cx.theme().foreground)
            .child(status_text("about-title", title).text_xl().font_weight(FontWeight::SEMIBOLD))
            .child(status_text("about-version", format!("{}: {}", l.tr("Version", "Wersja"), env!("CARGO_PKG_VERSION"))))
            .child(status_text("about-commit", format!("{}: {}", l.tr("Git commit", "Commit Git"), env!("PASMO_BUILD_COMMIT"))))
            .child(status_text("about-platform", format!("{}: {} / {}", l.tr("Platform", "Platforma"), std::env::consts::OS, std::env::consts::ARCH)))
            .child(h_flex().gap_2().flex_wrap()
                .child(Button::new("repository").label(l.tr("Repository", "Repozytorium")).on_click(|_, _, cx| cx.open_url(REPOSITORY)))
                .child(Button::new("issues").label(l.tr("Report an issue", "Zgłoś problem")).on_click(|_, _, cx| cx.open_url(ISSUES)))
                .child(Button::new("license").label(l.tr("License (MIT)", "Licencja (MIT)")).on_click(move |_, _, cx| cx.open_url(license.as_deref().unwrap_or("https://github.com/maciekb/pasmo/blob/main/LICENSE"))))
                .child(Button::new("notices").label(l.tr("Third-party notices", "Informacje o składnikach zewnętrznych")).disabled(notice.is_none()).on_click(move |_, _, cx| { if let Some(url) = &notice { cx.open_url(url); } })))
            .when(self.notice.is_none(), |view| view.child(status_text("notices-unavailable", l.tr("Third-party notices are available in the packaged app.", "Informacje o składnikach zewnętrznych są dostępne w pakiecie aplikacji.")).text_sm()))
            .child(h_flex().gap_2().items_center()
                .child(Button::new("copy-diagnostics").label(l.tr("Copy diagnostics", "Kopiuj informacje diagnostyczne")).on_click(cx.listener(|this, _, _, cx| { cx.write_to_clipboard(ClipboardItem::new_string(diagnostics())); this.copied = true; cx.notify(); })))
                .when(self.copied, |row| row.child(status_text("copied", l.tr("Copied", "Skopiowano")))))
            .child(status_text("diagnostics-privacy", l.tr("Diagnostics contain only the app version, commit, platform and architecture.", "Informacje diagnostyczne zawierają tylko wersję aplikacji, commit, platformę i architekturę.")).text_sm())
            .child(status_text("update-status", update_status))
            .child(h_flex().gap_2()
                .child(Button::new("check-updates").label(l.tr("Check for Updates…", "Sprawdź aktualizacje…")).disabled(matches!(self.update, UpdateState::Checking)).on_click(cx.listener(|this, _, _, cx| this.check(cx))) )
                .when_some(release_url, |row, url| row.child(Button::new("open-release").label(l.tr("Open release", "Otwórz wydanie")).on_click(move |_, _, cx| cx.open_url(&url)))))
    }
}

pub(super) fn open(
    desktop: Entity<Desktop>,
    runtime: Handle,
    language: Language,
    check: bool,
    cx: &mut App,
) {
    let title = language.tr("About pasmo", "O programie pasmo");
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(720.), px(520.)),
            cx,
        ))),
        window_min_size: Some(size(px(650.), px(480.))),
        titlebar: Some(TitlebarOptions {
            title: Some(title.into()),
            ..Default::default()
        }),
        app_id: Some("com.maciekb.pasmo".into()),
        ..Default::default()
    };
    gpui_kit::open_window(options, cx, move |window, cx| {
        crate::sync_theme(window, cx);
        cx.new(|cx| {
            let mut about = About::new(desktop, runtime, cx);
            if check {
                about.check(cx);
            }
            about
        })
    })
    .detach_and_log_err(cx);
}

#[cfg(test)]
mod tests {
    use super::{Release, Version, choose_release, diagnostics};
    fn release(tag: &str, draft: bool) -> Release {
        Release {
            tag_name: tag.into(),
            draft,
            prerelease: false,
        }
    }
    #[test]
    fn selects_highest_eligible_semver_not_api_order() {
        let flagged = Release {
            prerelease: true,
            ..release("v3.0.0", false)
        };
        assert!(choose_release(&Version::parse("1.0.0").unwrap(), [flagged]).is_none());
        let releases = vec![
            release("v1.1.0-beta.2", false),
            release("v1.0.1", false),
            release("v2.0.0", true),
            release("not-a-version", false),
            release("v1.1.0-beta.10", false),
        ];
        let stable = choose_release(&Version::parse("1.0.0").unwrap(), releases).unwrap();
        assert_eq!(stable.version.to_string(), "1.0.1");
        let prerelease = choose_release(
            &Version::parse("1.1.0-beta.2").unwrap(),
            vec![
                release("v1.1.0-beta.10", false),
                release("v1.1.0-beta.3", false),
            ],
        )
        .unwrap();
        assert_eq!(prerelease.version.to_string(), "1.1.0-beta.10");
        assert_eq!(
            prerelease.url,
            "https://github.com/maciekb/pasmo/releases/tag/v1.1.0-beta.10"
        );
    }
    #[test]
    fn ignores_older_equal_build_metadata_and_drafts() {
        let current = Version::parse("1.2.3+local").unwrap();
        assert!(
            choose_release(
                &current,
                vec![
                    release("v1.2.3+other", false),
                    release("v1.2.2", false),
                    release("v2.0.0", true)
                ]
            )
            .is_none()
        );
    }
    #[test]
    fn diagnostics_only_contains_fixed_build_fields() {
        let text = diagnostics();
        assert_eq!(text.lines().count(), 4);
        assert!(text.contains(env!("CARGO_PKG_VERSION")));
        assert!(text.contains(env!("PASMO_BUILD_COMMIT")));
    }
}
