//! Tests for the SQLite update repository.
#![cfg(feature = "sqlite")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use zefir_adapters::sqlite::{self, Schema, SqliteUpdateRepository};
use zefir_domain::Timestamp;
use zefir_domain::ports::UpdateRepository;
use zefir_domain::update::{
    MaintenanceWindow, PendingRequest, ReleaseInfo, UpdateMode, UpdateSettings, UpdateState,
    Version,
};

async fn repo() -> SqliteUpdateRepository {
    SqliteUpdateRepository::new(sqlite::open_in_memory(Schema::Control).await.unwrap())
}

#[tokio::test]
async fn defaults_until_saved() {
    let repo = repo().await;
    assert_eq!(repo.settings().await.unwrap(), UpdateSettings::default());
    assert_eq!(repo.state().await.unwrap(), UpdateState::default());
}

#[tokio::test]
async fn settings_round_trip_and_are_replaced() {
    let repo = repo().await;
    let settings = UpdateSettings {
        mode: UpdateMode::Automatic,
        window: MaintenanceWindow::parse("22:30-01:15").unwrap(),
    };
    repo.save_settings(&settings).await.unwrap();
    assert_eq!(repo.settings().await.unwrap(), settings);
    let off = UpdateSettings {
        mode: UpdateMode::Off,
        ..settings
    };
    repo.save_settings(&off).await.unwrap();
    assert_eq!(repo.settings().await.unwrap(), off);
}

#[tokio::test]
async fn state_round_trips_every_field() {
    let repo = repo().await;
    let state = UpdateState {
        checked_at: Some(Timestamp::from_millis(1_000)),
        check_error: Some("GitHub answered 503".into()),
        latest: Some(ReleaseInfo {
            version: Version::parse("0.3.0").unwrap(),
            name: "Zefir 0.3.0".into(),
            notes: "## Changes\n- self-update".into(),
            url: "https://github.com/LuiferEduardoo/zefir/releases/tag/v0.3.0".into(),
            published_at: "2026-12-23T10:00:00Z".into(),
            installable: true,
        }),
        request: Some(PendingRequest {
            version: Version::parse("0.3.0").unwrap(),
            requested_at: Timestamp::from_millis(2_000),
        }),
        seen_run: Some("1700000000000-1".into()),
        skipped: Some(Version::parse("0.2.9").unwrap()),
    };
    repo.save_state(&state).await.unwrap();
    assert_eq!(repo.state().await.unwrap(), state);
    repo.save_state(&UpdateState::default()).await.unwrap();
    assert_eq!(repo.state().await.unwrap(), UpdateState::default());
}
