//! The JSON form of service volumes, shared by `cp.db` (`services.volumes`) and
//! `agent.db` (the desired spec).

use serde::{Deserialize, Serialize};
use zefir_domain::Volume;
use zefir_domain::ports::RepositoryError;

use super::rows::corrupt;

/// One volume: `source` is a volume name or, when it starts with `/`, a host
/// path.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct VolumeDto {
    source: String,
    target: String,
    #[serde(default)]
    read_only: bool,
}

impl From<&Volume> for VolumeDto {
    fn from(v: &Volume) -> Self {
        Self {
            source: v.source.to_string(),
            target: v.target.to_string(),
            read_only: v.read_only,
        }
    }
}

impl VolumeDto {
    /// Parses the stored volume; `what` names the column or document in errors.
    pub(super) fn into_volume(self, what: &str) -> Result<Volume, RepositoryError> {
        Ok(Volume {
            source: self.source.parse().map_err(|e| corrupt(what, e))?,
            target: self.target.parse().map_err(|e| corrupt(what, e))?,
            read_only: self.read_only,
        })
    }
}

/// Encodes volumes as a JSON array.
pub(super) fn encode(volumes: &[Volume]) -> Result<String, RepositoryError> {
    let dtos: Vec<VolumeDto> = volumes.iter().map(VolumeDto::from).collect();
    serde_json::to_string(&dtos).map_err(|e| corrupt("volumes", e))
}

/// Decodes a JSON array of volumes.
pub(super) fn decode(raw: &str) -> Result<Vec<Volume>, RepositoryError> {
    let dtos: Vec<VolumeDto> = serde_json::from_str(raw).map_err(|e| corrupt("volumes", e))?;
    dtos.into_iter().map(|d| d.into_volume("volumes")).collect()
}
