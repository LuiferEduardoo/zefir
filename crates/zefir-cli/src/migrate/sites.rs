//! The nginx side of a migration (pure): which file holds which site, what
//! each site becomes as services move to Zefir, and the files' new text.
//!
//! A site of a migrated service, or one that only redirects HTTP to HTTPS
//! (Caddy does it, and keeping it would loop behind Caddy), is commented
//! out; every other site is rebound to where Caddy forwards (decision 6 of
//! plan 0002). The files are always rendered from their **original** text, so
//! restoring a service only means rendering again without it.
//!
//! A site an earlier migration already rebound (its `listen` carries the
//! `# zefir-migrate: was …` comment, see
//! [`zefir_domain::migration::NginxListen::handed_over`]) still serves its
//! domains through Caddy: it counts like a site on ports 80/443, keeps its
//! address when rebound again, and is commented out when its service moves.

use std::collections::BTreeMap;

use zefir_adapters::discovery::nginx::rewrite::{BlockEdit, Rewriter, SiteAction};
use zefir_domain::Hostname;
use zefir_domain::migration::{MigrationSelection, NginxListen, SiteKind};

/// One `server` block.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Site {
    file: String,
    line: usize,
    listens: usize,
    /// Serves its domains on ports 80/443: listens on them (or nowhere:
    /// nginx's implicit port 80), or an earlier migration moved it behind
    /// Caddy.
    web: bool,
    kind: SiteKind,
    candidates: Vec<usize>,
    hosts: Vec<Hostname>,
}

/// The sites of a selection's nginx configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NginxPlan {
    sites: Vec<Site>,
    files: Vec<String>,
}

fn is_web(listens: &[NginxListen]) -> bool {
    listens.is_empty()
        || listens.iter().any(|l| {
            matches!(l.port, Some(80 | 443))
                && !l.address.as_deref().is_some_and(|a| a.starts_with("unix:"))
        })
}

impl NginxPlan {
    /// The sites of `selection`'s plan.
    ///
    /// # Errors
    ///
    /// Returns a message when a site has no `file:line` origin (the
    /// configuration was not read from `nginx -T`).
    pub fn new(selection: &MigrationSelection) -> Result<Self, String> {
        let mut sites = Vec::new();
        let mut files: Vec<String> = Vec::new();
        for plan in &selection.plan().sites {
            let site = &plan.site;
            let (file, line) = site
                .origin
                .as_deref()
                .and_then(|o| o.rsplit_once(':'))
                .and_then(|(file, line)| Some((file.to_owned(), line.parse().ok()?)))
                .ok_or_else(|| format!("nginx site `{}` has no known file", site.label()))?;
            if !files.contains(&file) {
                files.push(file.clone());
            }
            sites.push(Site {
                file,
                line,
                listens: site.listens.len(),
                web: is_web(&site.listens) || site.handed_over_listen().is_some(),
                kind: plan.kind,
                candidates: plan.candidates.clone(),
                hosts: site
                    .server_names
                    .iter()
                    .filter_map(|n| Hostname::new(n.as_str()).ok())
                    .filter(|h| !h.is_wildcard())
                    .collect(),
            });
        }
        Ok(Self { sites, files })
    }

    /// The files holding a site, in configuration order: the ones the
    /// migration backs up and may rewrite.
    #[must_use]
    pub fn files(&self) -> &[String] {
        &self.files
    }

    fn action(site: &Site, done: &[usize]) -> SiteAction {
        if site.kind == SiteKind::HttpsRedirect || site.candidates.iter().any(|c| done.contains(c))
        {
            SiteAction::Disable
        } else {
            SiteAction::Rebind
        }
    }

    /// The new text of every file once the candidates `done` are served by
    /// Zefir, from the `originals`.
    ///
    /// # Errors
    ///
    /// Returns the rewrite's complaint (`file:line: …`), or a missing
    /// original.
    pub fn render(
        &self,
        listen: &str,
        originals: &BTreeMap<String, String>,
        done: &[usize],
    ) -> Result<BTreeMap<String, String>, String> {
        let mut rewriter = Rewriter::new(listen);
        let mut out = BTreeMap::new();
        for file in &self.files {
            let original = originals
                .get(file)
                .ok_or_else(|| format!("no original of {file}"))?;
            let edits: Vec<BlockEdit> = self
                .sites
                .iter()
                .filter(|s| &s.file == file && s.web)
                .map(|s| BlockEdit {
                    line: s.line,
                    action: Self::action(s, done),
                    listens: s.listens,
                })
                .collect();
            let text = rewriter
                .rewrite(file, original, &edits)
                .map_err(|e| e.to_string())?;
            out.insert(file.clone(), text);
        }
        Ok(out)
    }

    /// The domains nginx still serves on ports 80/443 once `done` moved
    /// (through Caddy, sites an earlier migration rebound included): the
    /// hosts of Caddy's fallback route.
    #[must_use]
    pub fn kept_hosts(&self, done: &[usize]) -> Vec<Hostname> {
        let mut hosts: Vec<Hostname> = self
            .sites
            .iter()
            .filter(|s| s.web && Self::action(s, done) == SiteAction::Rebind)
            .flat_map(|s| s.hosts.iter().cloned())
            .collect();
        hosts.sort();
        hosts.dedup();
        hosts
    }

    /// The labels (`file:line`) of the sites serving ports 80/443 that no
    /// candidate in `selected` takes over (redirects to HTTPS excepted).
    #[must_use]
    pub fn kept_sites(&self, selected: &[usize]) -> Vec<String> {
        self.sites
            .iter()
            .filter(|s| s.web && Self::action(s, selected) == SiteAction::Rebind)
            .map(|s| format!("{}:{}", s.file, s.line))
            .collect()
    }

    /// Returns `true` when a site of candidate `index` serves ports 80/443.
    #[must_use]
    pub fn has_sites(&self, index: usize) -> bool {
        self.sites
            .iter()
            .any(|s| s.web && s.candidates.contains(&index))
    }
}
