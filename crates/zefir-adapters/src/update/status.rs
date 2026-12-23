//! The updater's status file: one [`UpdateRun`] as JSON.

use serde::{Deserialize, Serialize};
use thiserror::Error;
use zefir_domain::Timestamp;
use zefir_domain::update::{UpdatePhase, UpdateRun, Version};

/// The status file could not be decoded.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("invalid update status: {0}")]
pub struct StatusError(String);

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RunJson {
    id: String,
    from: String,
    to: Option<String>,
    phase: String,
    error: Option<String>,
    started_at: i64,
    updated_at: i64,
}

/// The JSON of `run` (one line, newline-terminated).
#[must_use]
pub fn encode_run(run: &UpdateRun) -> String {
    let json = RunJson {
        id: run.id.clone(),
        from: run.from.to_string(),
        to: run.to.as_ref().map(ToString::to_string),
        phase: run.phase.as_str().to_owned(),
        error: run.error.clone(),
        started_at: run.started_at.as_millis(),
        updated_at: run.updated_at.as_millis(),
    };
    // A struct of strings and integers always serializes.
    serde_json::to_string(&json).unwrap_or_default() + "\n"
}

/// Decodes a status file.
///
/// # Errors
///
/// Malformed JSON or values.
pub fn decode_run(text: &str) -> Result<UpdateRun, StatusError> {
    let json: RunJson = serde_json::from_str(text).map_err(|e| StatusError(e.to_string()))?;
    let version = |v: &str| Version::parse(v).map_err(|e| StatusError(e.to_string()));
    Ok(UpdateRun {
        id: json.id,
        from: version(&json.from)?,
        to: json.to.as_deref().map(version).transpose()?,
        phase: json
            .phase
            .parse::<UpdatePhase>()
            .map_err(|e| StatusError(e.to_string()))?,
        error: json.error,
        started_at: Timestamp::from_millis(json.started_at),
        updated_at: Timestamp::from_millis(json.updated_at),
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn runs_round_trip() {
        let mut run = UpdateRun::start(
            "1700000000000-42".into(),
            Version::new(0, 2, 0),
            Some(Version::new(0, 3, 0)),
            Timestamp::from_millis(5),
        );
        run.fail("checksum mismatch", Timestamp::from_millis(9));
        let text = encode_run(&run);
        assert!(text.ends_with('\n'));
        assert_eq!(decode_run(&text).unwrap(), run);
        let invalid = UpdateRun::start("x".into(), Version::new(0, 2, 0), None, Timestamp::EPOCH);
        assert_eq!(decode_run(&encode_run(&invalid)).unwrap(), invalid);
    }

    #[test]
    fn refuses_garbage() {
        assert!(decode_run("").is_err());
        assert!(decode_run("{}").is_err());
        assert!(
            decode_run(
                r#"{"id":"x","from":"0.2.0","to":null,"phase":"done","error":null,"started_at":0,"updated_at":0}"#
            )
            .is_err()
        );
    }
}
