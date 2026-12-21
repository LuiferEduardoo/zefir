//! SQLite repository for the Priority Shedding state and policy override (agent
//! database, single row of `shed_state`).

use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use sqlx::sqlite::{SqlitePool, SqliteRow};
use zefir_domain::monitor::ServiceRef;
use zefir_domain::ports::{RepositoryError, ShedStateRepository};
use zefir_domain::shedding::{
    RecoveryRule, ShedAction, ShedEntry, ShedPolicy, ShedSnapshot, ShedTrigger,
};
use zefir_domain::{ServiceId, Timestamp};

use super::rows::{corrupt, get, map_err, millis, parse, timestamp};

/// [`ShedStateRepository`] backed by the agent database.
#[derive(Debug, Clone)]
pub struct SqliteShedStateRepository {
    pool: SqlitePool,
}

impl SqliteShedStateRepository {
    /// Wraps a pool opened with [`super::Schema::Agent`].
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

fn service_json(service: &ServiceRef) -> Value {
    json!({
        "service_id": service.id.to_string(),
        "project": service.project.as_str(),
        "name": service.name.as_str(),
    })
}

fn field<'v>(value: &'v Value, key: &str) -> Result<&'v Value, RepositoryError> {
    value
        .get(key)
        .ok_or_else(|| corrupt("shed_state", format!("missing `{key}`")))
}

fn text<'v>(value: &'v Value, key: &str) -> Result<&'v str, RepositoryError> {
    field(value, key)?
        .as_str()
        .ok_or_else(|| corrupt("shed_state", format!("`{key}` is not a string")))
}

fn integer(value: &Value, key: &str) -> Result<i64, RepositoryError> {
    field(value, key)?
        .as_i64()
        .ok_or_else(|| corrupt("shed_state", format!("`{key}` is not an integer")))
}

fn number(value: &Value, key: &str) -> Result<f64, RepositoryError> {
    field(value, key)?
        .as_f64()
        .ok_or_else(|| corrupt("shed_state", format!("`{key}` is not a number")))
}

fn parsed<T>(value: &Value, key: &str) -> Result<T, RepositoryError>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    text(value, key)?
        .parse()
        .map_err(|e| corrupt("shed_state", format!("`{key}`: {e}")))
}

fn service_from(value: &Value) -> Result<ServiceRef, RepositoryError> {
    Ok(ServiceRef {
        id: parsed(value, "service_id")?,
        project: parsed(value, "project")?,
        name: parsed(value, "name")?,
    })
}

fn array<'v>(value: &'v Value, what: &str) -> Result<&'v Vec<Value>, RepositoryError> {
    value
        .as_array()
        .ok_or_else(|| corrupt(what, "expected a JSON array"))
}

fn json_column(row: &SqliteRow, column: &str) -> Result<Value, RepositoryError> {
    let raw: String = get(row, column)?;
    serde_json::from_str(&raw).map_err(|e| corrupt(column, e))
}

fn duration_ms(value: &Value, key: &str) -> Result<Duration, RepositoryError> {
    u64::try_from(integer(value, key)?)
        .map(Duration::from_millis)
        .map_err(|e| corrupt("shed policy", e))
}

fn trigger_json(t: &ShedTrigger) -> Result<Value, RepositoryError> {
    Ok(json!({
        "memory_percent": t.memory_percent,
        "cpu_percent": t.cpu_percent,
        "sustain_ms": millis(t.sustain)?,
    }))
}

fn trigger_from(value: &Value) -> Result<ShedTrigger, RepositoryError> {
    Ok(ShedTrigger {
        memory_percent: number(value, "memory_percent")?,
        cpu_percent: number(value, "cpu_percent")?,
        sustain: duration_ms(value, "sustain_ms")?,
    })
}

fn policy_json(policy: &ShedPolicy) -> Result<Value, RepositoryError> {
    Ok(json!({
        "enabled": policy.enabled,
        "expendable": trigger_json(&policy.expendable)?,
        "normal": trigger_json(&policy.normal)?,
        "recovery": {
            "memory_percent": policy.recovery.memory_percent,
            "cpu_percent": policy.recovery.cpu_percent,
            "sustain_ms": millis(policy.recovery.sustain)?,
        },
        "cooldown_ms": millis(policy.cooldown)?,
        "stagger_ms": millis(policy.stagger)?,
    }))
}

fn policy_from(value: &Value) -> Result<ShedPolicy, RepositoryError> {
    let recovery = field(value, "recovery")?;
    let policy = ShedPolicy {
        enabled: field(value, "enabled")?
            .as_bool()
            .ok_or_else(|| corrupt("shed policy", "`enabled` is not a boolean"))?,
        expendable: trigger_from(field(value, "expendable")?)?,
        normal: trigger_from(field(value, "normal")?)?,
        recovery: RecoveryRule {
            memory_percent: number(recovery, "memory_percent")?,
            cpu_percent: number(recovery, "cpu_percent")?,
            sustain: duration_ms(recovery, "sustain_ms")?,
        },
        cooldown: duration_ms(value, "cooldown_ms")?,
        stagger: duration_ms(value, "stagger_ms")?,
    };
    policy.validate().map_err(|e| corrupt("shed policy", e))?;
    Ok(policy)
}

fn state_from_row(row: &SqliteRow) -> Result<ShedSnapshot, RepositoryError> {
    let shed = array(&json_column(row, "shed_services")?, "shed_services")?
        .iter()
        .map(|e| {
            Ok(ShedEntry {
                service: service_from(e)?,
                tier: parsed(e, "tier")?,
                since: Timestamp::from_millis(integer(e, "since")?),
            })
        })
        .collect::<Result<Vec<_>, RepositoryError>>()?;
    let restored = array(&json_column(row, "restored")?, "restored")?
        .iter()
        .map(service_from)
        .collect::<Result<Vec<_>, _>>()?;
    let pinned = array(&json_column(row, "pinned")?, "pinned")?
        .iter()
        .map(|v| {
            v.as_str()
                .ok_or_else(|| corrupt("pinned", "expected service ids"))?
                .parse::<ServiceId>()
                .map_err(|e| corrupt("pinned", e))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let last_action = get::<Option<String>>(row, "last_action")?
        .map(|raw| {
            let value: Value = serde_json::from_str(&raw).map_err(|e| corrupt("last_action", e))?;
            Ok::<_, RepositoryError>(ShedAction {
                kind: parsed(&value, "kind")?,
                at: Timestamp::from_millis(integer(&value, "at")?),
                services: array(field(&value, "services")?, "last_action")?
                    .iter()
                    .map(service_from)
                    .collect::<Result<Vec<_>, _>>()?,
            })
        })
        .transpose()?;
    Ok(ShedSnapshot {
        phase: parse(row, "phase")?,
        since: timestamp(row, "phase_since")?,
        last_transition: get::<Option<i64>>(row, "last_transition_at")?.map(Timestamp::from_millis),
        last_action,
        shed,
        restored,
        pinned,
        paused: get(row, "paused")?,
    })
}

#[async_trait]
impl ShedStateRepository for SqliteShedStateRepository {
    async fn load_state(&self) -> Result<Option<ShedSnapshot>, RepositoryError> {
        sqlx::query(
            "SELECT phase, phase_since, last_transition_at, last_action, shed_services, \
             restored, pinned, paused FROM shed_state WHERE id = 1",
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(map_err)?
        .as_ref()
        .map(state_from_row)
        .transpose()
    }

    async fn save_state(&self, state: &ShedSnapshot) -> Result<(), RepositoryError> {
        let shed: Vec<Value> = state
            .shed
            .iter()
            .map(|e| {
                let mut v = service_json(&e.service);
                v["tier"] = json!(e.tier.as_str());
                v["since"] = json!(e.since.as_millis());
                v
            })
            .collect();
        let restored: Vec<Value> = state.restored.iter().map(service_json).collect();
        let pinned: Vec<String> = state.pinned.iter().map(ToString::to_string).collect();
        let last_action = state.last_action.as_ref().map(|a| {
            json!({
                "kind": a.kind.as_str(),
                "at": a.at.as_millis(),
                "services": a.services.iter().map(service_json).collect::<Vec<_>>(),
            })
            .to_string()
        });
        sqlx::query(
            "INSERT INTO shed_state (id, phase, phase_since, last_transition_at, last_action, \
             last_action_at, shed_services, restored, pinned, paused) \
             VALUES (1, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (id) DO UPDATE SET \
             phase = excluded.phase, phase_since = excluded.phase_since, \
             last_transition_at = excluded.last_transition_at, \
             last_action = excluded.last_action, last_action_at = excluded.last_action_at, \
             shed_services = excluded.shed_services, restored = excluded.restored, \
             pinned = excluded.pinned, paused = excluded.paused",
        )
        .bind(state.phase.as_str())
        .bind(state.since.as_millis())
        .bind(state.last_transition.map(Timestamp::as_millis))
        .bind(last_action)
        .bind(state.last_action.as_ref().map(|a| a.at.as_millis()))
        .bind(Value::from(shed).to_string())
        .bind(Value::from(restored).to_string())
        .bind(json!(pinned).to_string())
        .bind(state.paused)
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(())
    }

    async fn load_policy(&self) -> Result<Option<ShedPolicy>, RepositoryError> {
        let row = sqlx::query("SELECT rules FROM shed_state WHERE id = 1")
            .fetch_optional(&self.pool)
            .await
            .map_err(map_err)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let rules = json_column(&row, "rules")?;
        if rules.as_object().is_some_and(serde_json::Map::is_empty) {
            return Ok(None);
        }
        policy_from(&rules).map(Some)
    }

    async fn save_policy(&self, policy: Option<ShedPolicy>) -> Result<(), RepositoryError> {
        let rules = match policy {
            Some(policy) => policy_json(&policy)?.to_string(),
            None => "{}".to_owned(),
        };
        sqlx::query(
            "INSERT INTO shed_state (id, rules) VALUES (1, ?) \
             ON CONFLICT (id) DO UPDATE SET rules = excluded.rules",
        )
        .bind(rules)
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(())
    }
}
