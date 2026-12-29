//! Backup jobs: the commands that start them and the reports of their state.
//!
//! A destination's secret key travels only inside a command, like the
//! credential of a registry.

use zefir_domain::SecretValue;
use zefir_domain::backup::{
    BackupJob, DatabaseAccess, DatabaseEngine, DeleteBackup, JobKind, JobPhase, JobStatus,
    RestoreBackup, RunBackup, S3Access, S3Addressing, S3Location, SafetyBackup, SafetyTarget,
    StorageTarget, StoredObject, validate_s3_secret,
};
use zefir_proto::v1 as pb;

use super::{FromProto, IntoProto, WireError, at, enum_mapping, parse, required};

enum_mapping! {
    /// The engine of a database.
    decode_engine, encode_engine, pb::DatabaseEngine => DatabaseEngine {
        Postgres <=> DatabaseEngine::Postgres,
        Mysql <=> DatabaseEngine::Mysql,
        Mariadb <=> DatabaseEngine::Mariadb,
        Mongodb <=> DatabaseEngine::Mongodb,
    }
}

enum_mapping! {
    /// How a bucket is addressed.
    decode_addressing, encode_addressing, pb::S3Addressing => S3Addressing {
        Path <=> S3Addressing::Path,
        VirtualHost <=> S3Addressing::VirtualHost,
    }
}

enum_mapping! {
    /// What a job does.
    decode_kind, encode_kind, pb::BackupJobKind => JobKind {
        Backup <=> JobKind::Backup,
        Restore <=> JobKind::Restore,
    }
}

enum_mapping! {
    /// Where a job is.
    decode_status, encode_status, pb::BackupJobStatus => JobStatus {
        Queued <=> JobStatus::Queued,
        Running <=> JobStatus::Running,
        Succeeded <=> JobStatus::Succeeded,
        Failed <=> JobStatus::Failed,
    }
}

enum_mapping! {
    /// What a running job is doing.
    decode_phase, encode_phase, pb::BackupJobPhase => JobPhase {
        Dumping <=> JobPhase::Dumping,
        Verifying <=> JobPhase::Verifying,
        SafetyBackup <=> JobPhase::SafetyBackup,
        Restoring <=> JobPhase::Restoring,
        Swapping <=> JobPhase::Swapping,
    }
}

impl FromProto<pb::DatabaseAccess> for DatabaseAccess {
    fn from_proto(proto: pb::DatabaseAccess) -> Result<Self, WireError> {
        Ok(Self {
            engine: decode_engine("database_access.engine", proto.engine)?,
            database: proto
                .database
                .map(|name| parse("database_access.database", &name))
                .transpose()?,
            username: parse("database_access.username", &proto.username)?,
            password_key: parse("database_access.password_key", &proto.password_key)?,
        })
    }
}

impl IntoProto<pb::DatabaseAccess> for DatabaseAccess {
    fn into_proto(self) -> pb::DatabaseAccess {
        pb::DatabaseAccess {
            engine: encode_engine(self.engine),
            database: self.database.map(|name| name.to_string()),
            username: self.username.to_string(),
            password_key: self.password_key.to_string(),
        }
    }
}

impl FromProto<pb::S3Access> for S3Access {
    fn from_proto(proto: pb::S3Access) -> Result<Self, WireError> {
        let invalid = |field| move |source| WireError::Invalid { field, source };
        let secret_key = SecretValue::new(proto.secret_key);
        validate_s3_secret(&secret_key).map_err(invalid("s3_access.secret_key"))?;
        let location = S3Location {
            endpoint: proto.endpoint,
            region: proto.region,
            bucket: proto.bucket,
            prefix: proto.prefix,
            access_key_id: proto.access_key_id,
            addressing: decode_addressing("s3_access.addressing", proto.addressing)?,
        };
        Ok(Self {
            id: parse("s3_access.destination_id", &proto.destination_id)?,
            location: location.normalized().map_err(invalid("s3_access"))?,
            secret_key,
        })
    }
}

impl IntoProto<pb::S3Access> for S3Access {
    fn into_proto(self) -> pb::S3Access {
        pb::S3Access {
            destination_id: self.id.to_string(),
            endpoint: self.location.endpoint,
            region: self.location.region,
            bucket: self.location.bucket,
            prefix: self.location.prefix,
            access_key_id: self.location.access_key_id,
            addressing: encode_addressing(self.location.addressing),
            secret_key: self.secret_key.expose().to_vec(),
        }
    }
}

impl FromProto<pb::StorageTarget> for StorageTarget {
    fn from_proto(proto: pb::StorageTarget) -> Result<Self, WireError> {
        use pb::storage_target::Kind;
        Ok(match required("storage_target.kind", proto.kind)? {
            Kind::Local(pb::Empty {}) => Self::Local,
            Kind::S3(access) => Self::S3(S3Access::from_proto(access)?),
        })
    }
}

impl IntoProto<pb::StorageTarget> for StorageTarget {
    fn into_proto(self) -> pb::StorageTarget {
        use pb::storage_target::Kind;
        pb::StorageTarget {
            kind: Some(match self {
                Self::Local => Kind::Local(pb::Empty {}),
                Self::S3(access) => Kind::S3(access.into_proto()),
            }),
        }
    }
}

impl FromProto<pb::StoredObject> for StoredObject {
    fn from_proto(proto: pb::StoredObject) -> Result<Self, WireError> {
        let object = Self {
            key: parse("stored_object.key", &proto.key)?,
            size: proto.size,
            sha256: proto.sha256,
        };
        object.validate().map_err(|source| WireError::Invalid {
            field: "stored_object",
            source,
        })?;
        Ok(object)
    }
}

impl IntoProto<pb::StoredObject> for StoredObject {
    fn into_proto(self) -> pb::StoredObject {
        pb::StoredObject {
            key: self.key.to_string(),
            size: self.size,
            sha256: self.sha256,
        }
    }
}

/// Decodes everything of a `RunBackup` but its definition.
pub(super) fn decode_run(proto: pb::RunBackup) -> Result<RunBackup, WireError> {
    Ok(RunBackup {
        id: parse("run_backup.id", &proto.id)?,
        access: FromProto::from_proto(required("run_backup.access", proto.access)?)?,
        key: parse("run_backup.key", &proto.key)?,
        target: FromProto::from_proto(required("run_backup.target", proto.target)?)?,
        previous_size: proto.previous_size,
    })
}

/// Encodes a `RunBackup` with the definition of its service.
pub(super) fn encode_run(run: RunBackup, definition: pb::ServiceDefinition) -> pb::RunBackup {
    pb::RunBackup {
        id: run.id.to_string(),
        definition: Some(definition),
        access: Some(run.access.into_proto()),
        key: run.key.to_string(),
        target: Some(run.target.into_proto()),
        previous_size: run.previous_size,
    }
}

/// Decodes everything of a `RestoreBackup` but its definition.
pub(super) fn decode_restore(proto: pb::RestoreBackup) -> Result<RestoreBackup, WireError> {
    Ok(RestoreBackup {
        id: parse("restore_backup.id", &proto.id)?,
        access: FromProto::from_proto(required("restore_backup.access", proto.access)?)?,
        object: FromProto::from_proto(required("restore_backup.object", proto.object)?)?,
        source: FromProto::from_proto(required("restore_backup.source", proto.source)?)?,
        safety: proto
            .safety
            .map(|safety| {
                Ok(SafetyTarget {
                    id: parse("safety_target.id", &safety.id)?,
                    key: parse("safety_target.key", &safety.key)?,
                })
            })
            .transpose()?,
    })
}

/// Encodes a `RestoreBackup` with the definition of its service.
pub(super) fn encode_restore(
    restore: RestoreBackup,
    definition: pb::ServiceDefinition,
) -> pb::RestoreBackup {
    pb::RestoreBackup {
        id: restore.id.to_string(),
        definition: Some(definition),
        access: Some(restore.access.into_proto()),
        object: Some(restore.object.into_proto()),
        source: Some(restore.source.into_proto()),
        safety: restore.safety.map(|safety| pb::SafetyTarget {
            id: safety.id.to_string(),
            key: safety.key.to_string(),
        }),
    }
}

impl FromProto<pb::DeleteBackup> for DeleteBackup {
    fn from_proto(proto: pb::DeleteBackup) -> Result<Self, WireError> {
        Ok(Self {
            key: parse("delete_backup.key", &proto.key)?,
            target: FromProto::from_proto(required("delete_backup.target", proto.target)?)?,
        })
    }
}

impl IntoProto<pb::DeleteBackup> for DeleteBackup {
    fn into_proto(self) -> pb::DeleteBackup {
        pb::DeleteBackup {
            key: self.key.to_string(),
            target: Some(self.target.into_proto()),
        }
    }
}

impl FromProto<pb::BackupJob> for BackupJob {
    fn from_proto(proto: pb::BackupJob) -> Result<Self, WireError> {
        Ok(Self {
            id: parse("backup_job.id", &proto.id)?,
            service_id: parse("backup_job.service_id", &proto.service_id)?,
            kind: decode_kind("backup_job.kind", proto.kind)?,
            status: decode_status("backup_job.status", proto.status)?,
            phase: proto
                .phase
                .map(|phase| decode_phase("backup_job.phase", phase))
                .transpose()?,
            object: proto.object.map(StoredObject::from_proto).transpose()?,
            safety: proto
                .safety
                .map(|safety| {
                    Ok(SafetyBackup {
                        id: parse("safety_backup.id", &safety.id)?,
                        object: FromProto::from_proto(required(
                            "safety_backup.object",
                            safety.object,
                        )?)?,
                    })
                })
                .transpose()?,
            error: proto.error,
            created_at: at(proto.created_at),
            started_at: proto.started_at.map(at),
            finished_at: proto.finished_at.map(at),
        })
    }
}

impl IntoProto<pb::BackupJob> for BackupJob {
    fn into_proto(self) -> pb::BackupJob {
        pb::BackupJob {
            id: self.id.to_string(),
            service_id: self.service_id.to_string(),
            kind: encode_kind(self.kind),
            status: encode_status(self.status),
            phase: self.phase.map(encode_phase),
            object: self.object.map(IntoProto::into_proto),
            safety: self.safety.map(|safety| pb::SafetyBackup {
                id: safety.id.to_string(),
                object: Some(safety.object.into_proto()),
            }),
            error: self.error,
            created_at: self.created_at.as_millis(),
            started_at: self.started_at.map(IntoProto::into_proto),
            finished_at: self.finished_at.map(IntoProto::into_proto),
        }
    }
}
