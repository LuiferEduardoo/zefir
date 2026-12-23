//! Container image references.

use std::fmt;
use std::str::FromStr;

use crate::ValidationError;

/// A container image reference: `[registry/]repository[:tag][@digest]`.
///
/// Validation is deliberately shallow (the container runtime is the final judge), but
/// it rejects obviously malformed input such as whitespace, empty components or a
/// malformed digest.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ImageRef(String);

impl ImageRef {
    /// Validates and wraps an image reference.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] if `value` is not a plausible image reference.
    pub fn new(value: impl Into<String>) -> Result<Self, ValidationError> {
        let value = value.into();
        let err = |reason: &str| Err(ValidationError::new("image reference", &value, reason));

        if value.is_empty() || value.len() > 512 {
            return err("must be 1 to 512 characters");
        }
        if value.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return err("must not contain whitespace");
        }
        let (name, digest) = match value.split_once('@') {
            Some((name, digest)) => (name, Some(digest)),
            None => (value.as_str(), None),
        };
        if let Some(digest) = digest {
            let valid = digest.split_once(':').is_some_and(|(algo, hex)| {
                !algo.is_empty()
                    && !hex.is_empty()
                    && algo.bytes().all(|b| b.is_ascii_alphanumeric())
                    && hex.bytes().all(|b| b.is_ascii_hexdigit())
            });
            if !valid {
                return err("digest must look like `sha256:<hex>`");
            }
        }
        if name.is_empty() || name.starts_with(['-', ':', '/']) || name.ends_with([':', '/']) {
            return err("repository name is malformed");
        }
        if name.split('/').any(str::is_empty) {
            return err("repository path has an empty component");
        }
        Ok(Self(value))
    }

    /// Returns the reference as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The repository part: the reference without its tag and digest (for example
    /// `ghcr.io/acme/api` for `ghcr.io/acme/api:1.2@sha256:…`).
    #[must_use]
    pub fn repository(&self) -> &str {
        let name = self
            .0
            .split_once('@')
            .map_or(self.0.as_str(), |(name, _)| name);
        // A `:` after the last `/` starts the tag; one before it is a registry port.
        let last_slash = name.rfind('/').map_or(0, |i| i + 1);
        match name[last_slash..].find(':') {
            Some(colon) => &name[..last_slash + colon],
            None => name,
        }
    }

    /// The registry the image is pulled from (`docker.io` for references
    /// without a registry host); see [`crate::RegistryHost::of_image`].
    #[must_use]
    pub fn registry_host(&self) -> Option<crate::RegistryHost> {
        crate::RegistryHost::of_image(self)
    }

    /// Returns `true` if the reference pins a content digest (`@sha256:...`).
    #[must_use]
    pub fn has_digest(&self) -> bool {
        self.0.contains('@')
    }

    /// A local image id (`sha256:<64 hex>`), as Docker reports it for a
    /// built image. Container creation accepts it in place of a reference.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] unless `id` is `sha256:` and 64 hex
    /// characters.
    pub fn image_id(id: &str) -> Result<Self, ValidationError> {
        let valid = id
            .strip_prefix("sha256:")
            .is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()));
        if !valid {
            return Err(ValidationError::new(
                "image id",
                id,
                "must be `sha256:` and 64 hex characters",
            ));
        }
        Self::new(id.to_ascii_lowercase())
    }

    /// Returns `true` for an image that only exists on the node that built
    /// it and must never be pulled: a reference under
    /// [`crate::BUILD_IMAGE_NAMESPACE`] (`zefir-build/…`) or a bare image id
    /// (`sha256:<64 hex>`).
    #[must_use]
    pub fn is_local_build(&self) -> bool {
        let namespace = format!("{}/", crate::BUILD_IMAGE_NAMESPACE);
        self.0.starts_with(&namespace) || Self::image_id(&self.0).is_ok()
    }
}

impl fmt::Display for ImageRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for ImageRef {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_common_references() {
        for ok in [
            "nginx",
            "traefik/whoami:v1.10",
            "ghcr.io/acme/api:1.2.3",
            "localhost:5000/app",
            "postgres@sha256:0123abcd",
            "registry.example.com:443/team/app:latest@sha256:deadbeef",
        ] {
            assert!(ImageRef::new(ok).is_ok(), "{ok} should be valid");
        }
        assert!(ImageRef::new("a@sha256:00").unwrap().has_digest());
    }

    #[test]
    fn repository_strips_tag_and_digest() {
        for (reference, repository) in [
            ("nginx", "nginx"),
            ("traefik/whoami:v1.10", "traefik/whoami"),
            ("localhost:5000/app", "localhost:5000/app"),
            ("localhost:5000/app:2", "localhost:5000/app"),
            ("ghcr.io/acme/api:1.2@sha256:abcd", "ghcr.io/acme/api"),
            ("postgres@sha256:0123abcd", "postgres"),
        ] {
            assert_eq!(ImageRef::new(reference).unwrap().repository(), repository);
        }
    }

    #[test]
    fn local_builds_are_recognized() {
        let id = format!("sha256:{}", "AB".repeat(32));
        let image = ImageRef::image_id(&id).unwrap();
        assert_eq!(image.as_str(), id.to_ascii_lowercase());
        assert!(image.is_local_build());
        assert!(
            ImageRef::new("zefir-build/shop/web:abc")
                .unwrap()
                .is_local_build()
        );
        for remote in [
            "nginx",
            "zefir-builds/x",
            "ghcr.io/zefir-build/x",
            "sha256:abc",
        ] {
            assert!(!ImageRef::new(remote).unwrap().is_local_build(), "{remote}");
        }
        for bad in ["sha256:abc", "sha512:00", &"a".repeat(71)] {
            assert!(ImageRef::image_id(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn rejects_malformed_references() {
        for bad in [
            "",
            "my image",
            "-nginx",
            ":latest",
            "nginx:",
            "team//app",
            "app@",
            "app@sha256",
            "app@sha256:xyz",
        ] {
            assert!(ImageRef::new(bad).is_err(), "{bad:?} should be invalid");
        }
    }
}
