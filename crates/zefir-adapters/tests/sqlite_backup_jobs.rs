//! Tests for the SQLite record of an agent's backup jobs.
#![cfg(feature = "sqlite")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use zefir_adapters::sqlite::{self, Schema, SqliteBackupJobRepository};
use zefir_domain::backup::{
    BackupJob, BackupKey, DatabaseAccess, DatabaseEngine, DatabaseIdent, DestinationRef, JobKind,
    JobPhase, SafetyBackup, StoredObject,
};
use zefir_domain::ports::{BackupJobRecord, BackupJobRepository as _, RepositoryError};
use zefir_domain::{BackupDestinationId, BackupId, EnvKey, ServiceId, Timestamp};

fn at(millis: i64) -> Timestamp {
    Timestamp::from_millis(millis)
}

fn object(name: &str) -> StoredObject {
    StoredObject {
        key: BackupKey::new(name).unwrap(),
        size: 42,
        sha256: "ab".repeat(32),
    }
}

fn record(kind: JobKind, destination: DestinationRef, created: i64) -> BackupJobRecord {
    BackupJobRecord {
        job: BackupJob::queued(
            BackupId::generate(),
            ServiceId::generate(),
            kind,
            at(created),
        ),
        access: DatabaseAccess {
            engine: DatabaseEngine::Postgres,
            database: Some(DatabaseIdent::new("app").unwrap()),
            username: DatabaseIdent::new("app").unwrap(),
            password_key: EnvKey::new("POSTGRES_PASSWORD").unwrap(),
        },
        destination,
        upload: None,
        needs_cleanup: false,
    }
}

async fn repo() -> SqliteBackupJobRepository {
    SqliteBackupJobRepository::new(sqlite::open_in_memory(Schema::Agent).await.unwrap())
}

#[tokio::test]
async fn jobs_round_trip_and_are_recorded_once() {
    let repo = repo().await;
    let mut stored = record(JobKind::Restore, DestinationRef::Local, 1);
    assert!(repo.insert(&stored).await.unwrap());
    assert_eq!(repo.get(stored.job.id).await.unwrap().unwrap(), stored);

    stored.job.enter(JobPhase::SafetyBackup, at(2));
    stored.job.safety = Some(SafetyBackup {
        id: BackupId::generate(),
        object: object("a/safety.gz"),
    });
    stored.job.object = Some(object("a/b.gz"));
    stored.needs_cleanup = true;
    stored.upload = Some((BackupKey::new("a/safety.gz").unwrap(), "up-1".into()));
    repo.update(&stored).await.unwrap();
    assert_eq!(repo.get(stored.job.id).await.unwrap().unwrap(), stored);

    // The same command again changes nothing.
    let mut again = stored.clone();
    again.job = BackupJob::queued(
        stored.job.id,
        stored.job.service_id,
        JobKind::Restore,
        at(9),
    );
    assert!(!repo.insert(&again).await.unwrap());
    assert_eq!(repo.get(stored.job.id).await.unwrap().unwrap(), stored);

    let unknown = record(JobKind::Backup, DestinationRef::Local, 1);
    assert!(matches!(
        repo.update(&unknown).await,
        Err(RepositoryError::NotFound { .. })
    ));
    assert_eq!(repo.get(unknown.job.id).await.unwrap(), None);
}

#[tokio::test]
async fn leftovers_are_found_until_they_are_gone() {
    let repo = repo().await;
    let (s3, other) = (
        DestinationRef::S3(BackupDestinationId::generate()),
        DestinationRef::S3(BackupDestinationId::generate()),
    );
    let mut upload = record(JobKind::Backup, s3, 1);
    upload.upload = Some((BackupKey::new("a/b.gz").unwrap(), "up-1".into()));
    let mut database = record(JobKind::Restore, DestinationRef::Local, 2);
    database.needs_cleanup = true;
    for job in [&upload, &database] {
        repo.insert(job).await.unwrap();
        repo.update(job).await.unwrap();
    }
    // Running jobs own what they made.
    assert_eq!(repo.unfinished().await.unwrap().len(), 2);
    assert_eq!(repo.stale_uploads(s3).await.unwrap(), []);
    assert_eq!(repo.needing_cleanup().await.unwrap(), []);

    for job in [&mut upload, &mut database] {
        job.job.fail("interrupted", at(3));
        repo.update(job).await.unwrap();
    }
    assert_eq!(repo.unfinished().await.unwrap(), []);
    let stale = repo.stale_uploads(s3).await.unwrap();
    assert_eq!(stale.len(), 1);
    assert_eq!(
        (stale[0].job, stale[0].upload_id.as_str()),
        (upload.job.id, "up-1")
    );
    assert_eq!(repo.stale_uploads(other).await.unwrap(), []);
    assert_eq!(repo.needing_cleanup().await.unwrap(), [database.clone()]);

    // Old jobs are forgotten only once nothing is left of them.
    assert_eq!(repo.prune(at(100)).await.unwrap(), 0);
    repo.forget_upload(upload.job.id).await.unwrap();
    assert_eq!(repo.stale_uploads(s3).await.unwrap(), []);
    assert_eq!(repo.prune(at(3)).await.unwrap(), 0);
    assert_eq!(repo.prune(at(4)).await.unwrap(), 1);
    assert!(repo.get(database.job.id).await.unwrap().is_some());
}
