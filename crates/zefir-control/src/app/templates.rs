//! The service catalog: listing templates and instantiating them (see
//! [`crate::templates`] and `docs/catalog.md`).

use super::{AppError, ControlPlane};
use crate::templates::{Catalog, Template, embedded_catalog};

impl ControlPlane {
    /// The embedded catalog.
    fn service_catalog() -> Result<&'static Catalog, AppError> {
        embedded_catalog().map_err(AppError::Internal)
    }

    /// Every catalog template, sorted by name.
    ///
    /// # Errors
    ///
    /// `Internal` if the embedded catalog is invalid (the server does not
    /// start then).
    pub fn templates(&self) -> Result<&'static [Template], AppError> {
        Ok(Self::service_catalog()?.templates())
    }

    /// One catalog template.
    ///
    /// # Errors
    ///
    /// `NotFound` for an unknown id.
    pub fn template(&self, id: &str) -> Result<&'static Template, AppError> {
        Self::service_catalog()?
            .get(id)
            .ok_or_else(|| AppError::NotFound(format!("template `{id}`")))
    }
}
