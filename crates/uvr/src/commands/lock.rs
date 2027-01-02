use std::collections::{HashMap, VecDeque};

use anyhow::{Context, Result};

use uvr_core::lockfile::{Lockfile, PackageSource};
use uvr_core::manifest::{DependencySpec, ResolutionStrategy};
use uvr_core::project::Project;
use uvr_core::r_version::detector::{find_r_binary, query_r_base_packages, query_r_version};
use uvr_core::registry::bioconductor::BiocRegistry;
use uvr_core::registry::cran::{snapshot_date, CranRegistry};
use uvr_core::registry::forgejo::{
    fetch_commit_sha as fetch_forgejo_commit_sha, parse_forgejo_spec,
    resolve_forgejo_package_with_remote_entries_and_install_dependencies_at_commit_bound,
};
use uvr_core::registry::git_generic;
use uvr_core::registry::github::{
    fetch_commit_sha, parse_github_spec, resolve_github_package_with_remote_entries_at_commit_bound,
};
use uvr_core::registry::gitlab::{
    fetch_commit_sha as fetch_gitlab_commit_sha, parse_gitlab_spec,
    resolve_gitlab_package_with_remote_entries_and_install_dependencies_at_commit_bound,
};
use uvr_core::registry::url::resolve_url_package;
use uvr_core::registry::{PackageInfo, RegistryChain};
use uvr_core::resolver::{PackageRegistry, Resolver};

use crate::ui;

use super::util::{build_client, make_spinner};

pub async fn run(
    upgrade: bool,
    strategy: Option<ResolutionStrategy>,
    exclude_newer: Option<String>,
) -> Result<()> {
    let project = Project::find_cwd().context("Not inside a uvr project")?;
    let start = ui::now();
    let lockfile = lock_and_write(&project, upgrade, strategy, exclude_newer.as_deref()).await?;
    let as_of = match &lockfile.r.resolved_as_of {
        Some(date) => format!(", CRAN as of {date}"),
        None => String::new(),
    };
    ui::summary(
        format!("Lockfile updated — {} package(s)", lockfile.packages.len()),
        format!(
            "resolved in {}{as_of}",
            ui::palette::format_duration(start.elapsed())
        ),
    );
    Ok(())
}

/// Re-resolve all dependencies and write `uvr.lock`.
/// Called by `uvr lock`, `uvr add`, and `uvr remove`.
pub async fn resolve_and_lock(project: &Project, upgrade: bool) -> Result<Lockfile> {
    resolve_and_lock_with(project, upgrade, None).await
}

/// `resolve_and_lock` with a `--resolution` override; `None` uses the
/// manifest's `[resolution] strategy`.
pub async fn resolve_and_lock_with(
    project: &Project,
    upgrade: bool,
    strategy: Option<ResolutionStrategy>,
) -> Result<Lockfile> {
    lock_and_write(project, upgrade, strategy, None).await
}

/// `resolve_and_lock_with` plus an `--exclude-newer` override; `None` uses
/// the manifest's `[resolution] exclude-newer`.
async fn lock_and_write(
    project: &Project,
    upgrade: bool,
    strategy: Option<ResolutionStrategy>,
    exclude_newer: Option<&str>,
) -> Result<Lockfile> {
    let existing = load_existing_lockfile(project);
    // A `--resolution` or `--exclude-newer` override asks for a different
    // resolution of the same inputs, so it never reuses the lock.
    if !upgrade && strategy.is_none() && exclude_newer.is_none() {
        if let Some(mut locked) = existing.clone() {
            // Reuse the whole resolution only when its inputs still match.
            // Individual pins lose dependency constraints in legacy locks and
            // can belong to a different R/Bioconductor release.
            // A path package's DESCRIPTION can change without uvr.toml
            // changing, so a lock holding one is always re-read.
            let has_local = locked
                .packages
                .iter()
                .any(|p| matches!(p.source, uvr_core::lockfile::PackageSource::Local { .. }));
            if !has_local && super::sync::validate_frozen_lock(project, &locked).is_ok() {
                locked.manifest_fingerprint = Some(project.manifest.lock_fingerprint()?);
                project
                    .save_lockfile(&locked)
                    .context("Failed to write uvr.lock")?;
                return Ok(locked);
            }
        }
    }
    let client = build_client()?;
    let lockfile = resolve_lockfile(
        project,
        &client,
        upgrade,
        existing.as_ref(),
        HashMap::new(),
        strategy,
        exclude_newer,
    )
    .await?;
    check_changed_url_tarballs(existing.as_ref(), &lockfile, upgrade)?;
    project
        .save_lockfile(&lockfile)
        .context("Failed to write uvr.lock")?;
    Ok(lockfile)
}

/// Resolve with upgrade=true WITHOUT writing the lockfile.
///
/// `pins` are packages held at fixed versions, injected as pre-resolved
/// entries (they take precedence over git-resolved packages of the same
/// name). Selective `uvr update <pkg>` passes the old locked versions of
/// every non-targeted package here, so the update is validated against the
/// held-back set instead of silently producing an inconsistent lockfile
/// (#127). Pass an empty map for an unconstrained resolve (`--dry-run`).
pub async fn resolve_only_upgraded(
    project: &Project,
    pins: HashMap<String, PackageInfo>,
    strategy: Option<ResolutionStrategy>,
) -> Result<Lockfile> {
    let client = build_client()?;
    // --upgrade: don't reuse locked bioc_version, re-detect fresh. A dated
    // lock keeps its date: the held-back packages come from that snapshot,
    // and the upgraded ones must too.
    let date = project
        .load_lockfile()
        .ok()
        .flatten()
        .and_then(|lf| lf.r.resolved_as_of);
    resolve_lockfile(
        project,
        &client,
        true,
        None,
        pins,
        strategy,
        date.as_deref(),
    )
    .await
}

/// Core resolution logic shared by `resolve_and_lock` and `resolve_only`.
/// `existing` is the current lockfile on disk, used to preserve the locked
/// Bioconductor version across re-resolves (unless `upgrade` is true).
/// `strategy` and `exclude_newer` override the manifest's `[resolution]`
/// settings.
async fn resolve_lockfile(
    project: &Project,
    client: &reqwest::Client,
    upgrade: bool,
    existing: Option<&Lockfile>,
    pins: HashMap<String, PackageInfo>,
    strategy: Option<ResolutionStrategy>,
    exclude_newer: Option<&str>,
) -> Result<Lockfile> {
    let strategy = strategy.unwrap_or_else(|| project.manifest.resolution_strategy());
    // A date from `--exclude-newer` lives only in the lock. It stays there
    // until uvr.toml names a date or `--upgrade` asks for today's CRAN, so a
    // later `uvr add` or `uvr lock -P` does not quietly move every package
    // to its current release.
    let as_of = exclude_newer
        .or(project.manifest.exclude_newer())
        .or(existing
            .filter(|_| !upgrade)
            .and_then(|lf| lf.r.resolved_as_of.as_deref()))
        .map(snapshot_date)
        .transpose()?;
    if let Some(date) = &as_of {
        if let Some(live) = live_sources_note(&project.manifest) {
            tracing::warn!(
                "exclude-newer {date} applies to CRAN only; {live} have no dated \
                 snapshot and resolve from their current state"
            );
        }
    }
    // Query the actual running R version to pin in the lockfile.
    let r_constraint = project.manifest.project.r_version.as_deref();
    let r_binary_opt = find_r_binary(r_constraint).ok();
    let actual_r_version = r_binary_opt.as_deref().and_then(query_r_version);
    // The active R's base packages extend the resolver's hardcoded list, so a
    // base package that a newer R adds is not looked up in a registry (#169).
    let r_base_packages = r_binary_opt
        .as_deref()
        .and_then(query_r_base_packages)
        .unwrap_or_default();

    let spinner = make_spinner("Resolving dependencies...");

    // Determine which Bioconductor release to fetch (if any).
    let has_bioc = project.manifest.dependencies.values().any(|s| s.is_bioc())
        || project
            .manifest
            .dev_dependencies
            .values()
            .any(|s| s.is_bioc());

    // A lock that already holds Bioconductor packages reached them through a
    // CRAN dependency; load the index up front so pinned packages keep their
    // release.
    let lock_has_bioc = existing.is_some_and(|lf| {
        lf.packages
            .iter()
            .any(|p| p.source == uvr_core::lockfile::PackageSource::Bioconductor)
    });

    let bioc_release: Option<String> = if has_bioc || lock_has_bioc {
        Some(
            choose_bioc_release(
                project,
                client,
                upgrade,
                existing,
                actual_r_version.as_deref(),
            )
            .await,
        )
    } else {
        None
    };

    // Fetch all indices in parallel: CRAN + Bioc + custom repos + git deps.
    let cran_fut = async {
        match &as_of {
            Some(date) => CranRegistry::fetch_snapshot(client, date, upgrade).await,
            None => CranRegistry::fetch(client, upgrade).await,
        }
    };
    let bioc_fut = async {
        match &bioc_release {
            Some(rel) => BiocRegistry::fetch_release(client, rel)
                .await
                .map(Some)
                .context("Failed to fetch Bioconductor index"),
            None => Ok(None),
        }
    };
    let custom_fut = async {
        // Lock time only sees `uvr.toml`-declared sources. UVR_REPOS is a
        // sync-time concern (alternate binary mirrors), not a lock-time one
        // — keeping it out of lock means the lockfile stays reproducible
        // across environments with different env vars (matches #31's
        // reasoning).
        let mut regs = Vec::new();
        for source in &project.manifest.sources {
            if uvr_core::auth::has_userinfo(&source.url) {
                let key = uvr_core::auth::env_key(&source.name);
                tracing::warn!(
                    "Repository '{}' has credentials in its uvr.toml URL, so they are also \
                     written into uvr.lock. Set UVR_REPO_TOKEN_{key}, or UVR_REPO_USER_{key} \
                     and UVR_REPO_PASSWORD_{key}, instead.",
                    source.name
                );
            }
            let reg = CranRegistry::fetch_custom(client, &source.name, &source.url, upgrade, None)
                .await
                .with_context(|| {
                    format!("Failed to fetch index for repository '{}'", source.name)
                })?;
            regs.push(reg);
        }
        Ok::<_, anyhow::Error>(regs)
    };
    let git_fut = async {
        let url_seeds = resolve_url_deps(client, &project.manifest).await?;
        resolve_git_deps(client, &project.manifest, &project.root, url_seeds).await
    };

    let (cran_result, bioc_result, git_result, custom_result) =
        tokio::join!(cran_fut, bioc_fut, git_fut, custom_fut,);

    let mut cran = cran_result.context("Failed to fetch CRAN index")?;
    let mut bioc_opt = bioc_result?;
    let mut pre_resolved = git_result?;
    let custom_registries: Vec<CranRegistry> = custom_result?;

    // Pins override even git-resolved entries: a non-targeted git package
    // must stay at its locked commit, not drift to a fresh HEAD (#127).
    // Path packages are the exception: their locked entry is a snapshot of a
    // directory that may have changed, so the fresh read seeded above wins.
    pre_resolved.extend(
        pins.into_iter()
            .filter(|(_, p)| !matches!(p.source, uvr_core::lockfile::PackageSource::Local { .. })),
    );

    // Build the registry chain: custom sources → Bioconductor → CRAN.
    // Custom repos come first so user-configured sources take priority.
    // Bioc is placed BEFORE CRAN because CRAN's PACKAGES.gz occasionally
    // contains ghost entries for Bioc-origin packages (e.g. S4Vectors for
    // future R versions) that have no real tarball; Bioc is authoritative
    // for its own packages.
    // The resolver records the Bioconductor release in the lockfile so it's
    // fully self-describing (#153).
    // Lowest resolution needs older CRAN releases, which the index lacks.
    // Each pass reports the packages it looked at without them; load those
    // and resolve again until a pass needs nothing new (#193). Highest
    // resolution finishes in one pass unless a bound excludes the current
    // release, as an override to an older version does (#195).
    let mut tried_bioc = false;
    let mut lockfile = loop {
        let result = {
            let chain = if !custom_registries.is_empty() || bioc_opt.is_some() {
                let mut chain: Vec<&dyn PackageRegistry> = Vec::new();
                for reg in &custom_registries {
                    chain.push(reg);
                }
                if let Some(ref bioc) = bioc_opt {
                    chain.push(bioc);
                }
                chain.push(&cran);
                Some(RegistryChain::new(chain))
            } else {
                None
            };
            let registry: &dyn PackageRegistry = chain
                .as_ref()
                .map(|chain| chain as &dyn PackageRegistry)
                .unwrap_or(&cran);
            Resolver::new(registry)
                .with_base_packages(r_base_packages.clone())
                .with_strategy(strategy)
                .resolve(
                    &project.manifest,
                    actual_r_version.as_deref(),
                    bioc_opt.as_ref().map(|b| b.release()),
                    pre_resolved.clone(),
                )
        };
        // A CRAN package can import a Bioconductor one (ClassComparison
        // imports Biobase), which no `bioc = true` entry announces. When a
        // package is missing and no Bioconductor index is loaded, load it and
        // resolve again if it has the package. A direct dependency from
        // Bioconductor still needs `bioc = true` (#118), and the index is
        // fetched at most once.
        let transitive_missing = match &result {
            Err(uvr_core::error::UvrError::PackageNotFound(missing))
                if bioc_opt.is_none()
                    && !tried_bioc
                    && !project.manifest.dependencies.contains_key(missing.as_str())
                    && !project
                        .manifest
                        .dev_dependencies
                        .contains_key(missing.as_str()) =>
            {
                Some(missing)
            }
            _ => None,
        };
        if let Some(missing) = transitive_missing {
            tried_bioc = true;
            let release = choose_bioc_release(
                project,
                client,
                upgrade,
                existing,
                actual_r_version.as_deref(),
            )
            .await;
            match BiocRegistry::fetch_release(client, &release).await {
                Ok(bioc) if bioc.contains(missing) => {
                    tracing::info!(
                        "{missing} is not on CRAN; resolving it from Bioconductor {release}"
                    );
                    if let Some(date) = &as_of {
                        tracing::warn!(
                            "exclude-newer {date} applies to CRAN only; Bioconductor \
                             packages have no dated snapshot and resolve from their \
                             current state"
                        );
                    }
                    bioc_opt = Some(bioc);
                    continue;
                }
                Ok(_) => {}
                Err(e) => tracing::warn!(
                    "Could not fetch the Bioconductor index to look for {missing}: {e}"
                ),
            }
        }
        let wanted = cran.take_wanted_history();
        if wanted.is_empty() {
            break result.context("Dependency resolution failed")?;
        }
        if let Err(e) = cran.load_history(client, wanted).await {
            // Under `highest` the history is only wanted because a bound
            // excluded the current release; without it, the resolver's own
            // error ("no version satisfies ...") is the one to show. The
            // lowest modes need it to mean anything, so they fail.
            if strategy != ResolutionStrategy::Highest {
                return Err(e).context("Failed to load older CRAN releases");
            }
            tracing::warn!("Could not load older CRAN releases: {e}");
            break result.context("Dependency resolution failed")?;
        }
    };
    lockfile.r.resolved_as_of = as_of;

    spinner.finish_and_clear();
    Ok(lockfile)
}

/// Pick the Bioconductor release to resolve against: the project's pin, else
/// the release the active R maps to, reusing the lockfile's release while it
/// still matches.
async fn choose_bioc_release(
    project: &Project,
    client: &reqwest::Client,
    upgrade: bool,
    existing: Option<&Lockfile>,
    actual_r_version: Option<&str>,
) -> String {
    if let Some(ref bioc_ver) = project.manifest.project.bioc_version {
        // Explicit project pin always wins — the user chose this release.
        bioc_ver.clone()
    } else if upgrade {
        // --upgrade re-derives fresh from the active R, ignoring the lock.
        let r_ver = actual_r_version.unwrap_or("4.4");
        let derived = uvr_core::registry::bioconductor::release_for_r(client, r_ver).await;
        if actual_r_version.is_none() {
            tracing::warn!(
                "R could not be detected; Bioconductor {derived} was derived from a \
                 default of R 4.4 and may not match your project's R. Set \
                 `bioc_version` in uvr.toml to pin the release explicitly."
            );
        }
        derived
    } else if actual_r_version.is_none() {
        // R couldn't be detected, so we can't validate the locked release
        // against it — reuse the lock as-is (don't churn or warn spuriously);
        // fall back to the derived default only if there's no lock.
        match existing.and_then(|lf| lf.r.bioc_version.as_deref()) {
            Some(locked) => locked.to_string(),
            None => {
                let derived = uvr_core::registry::bioconductor::release_for_r(client, "4.4").await;
                tracing::warn!(
                    "R could not be detected and no lockfile records a Bioconductor \
                     release; Bioconductor {derived} was derived from a default of R 4.4 \
                     and may not match your project's R. Set `bioc_version` in uvr.toml \
                     to pin the release explicitly."
                );
                derived
            }
        }
    } else {
        let r_ver = actual_r_version.unwrap_or("4.4");
        let derived = uvr_core::registry::bioconductor::release_for_r(client, r_ver).await;
        // Reuse the lockfile's recorded Bioc release only if it still agrees
        // with the release the active R maps to. A lock can carry a release
        // paired with a different R — R was upgraded since locking, or the
        // lock was written by an older uvr with a stale R→Bioc table (e.g.
        // R 4.6 + Bioc 3.21, #119). Honoring that pulls package sources for
        // the wrong R that fail to compile, so on mismatch we re-derive and
        // warn rather than silently reusing it.
        match existing.and_then(|lf| lf.r.bioc_version.as_deref()) {
            Some(locked) if locked == derived => locked.to_string(),
            Some(locked) => {
                tracing::warn!(
                    "Lockfile pins Bioconductor {locked}, but R {r_ver} uses Bioconductor \
                     {derived}; re-resolving against {derived} (the lockfile is updated on \
                     this run). Pin `bioc_version` in uvr.toml to force a specific release."
                );
                derived.to_string()
            }
            None => derived,
        }
    }
}

/// Name the manifest's sources that `exclude-newer` cannot cap, because they
/// have no dated snapshot (#194). `None` when every source is CRAN.
fn live_sources_note(manifest: &uvr_core::manifest::Manifest) -> Option<String> {
    let deps = || {
        manifest
            .dependencies
            .values()
            .chain(manifest.dev_dependencies.values())
    };
    let mut live = Vec::new();
    if deps().any(|s| s.is_bioc()) {
        live.push("Bioconductor packages".to_string());
    }
    for source in &manifest.sources {
        live.push(format!("packages from repository '{}'", source.name));
    }
    if deps().any(|s| matches!(s, DependencySpec::Detailed(d) if d.git.is_some())) {
        live.push("git dependencies".to_string());
    }
    (!live.is_empty()).then(|| live.join(", "))
}

/// Load the existing lockfile, warning (not erroring) on parse failures.
/// A missing lockfile returns `None`; a corrupt lockfile logs a warning and
/// returns `None` so resolution can proceed without stale bioc pins.
fn load_existing_lockfile(project: &Project) -> Option<Lockfile> {
    match project.load_lockfile() {
        Ok(opt) => opt,
        Err(e) => {
            tracing::warn!("Failed to read existing lockfile, proceeding without it: {e}");
            None
        }
    }
}

/// Pins for a targeted upgrade (`uvr update <pkg>`, `uvr lock
/// --upgrade-package`): every locked package except `targets`, held at its
/// locked version (#127). Each target must be a direct or dev dependency; a
/// git target is simply left unpinned, so its ref re-resolves.
pub fn targeted_upgrade_pins(
    manifest: &uvr_core::manifest::Manifest,
    old: Option<&Lockfile>,
    targets: &[String],
) -> Result<HashMap<String, PackageInfo>> {
    for pkg in targets {
        if !manifest.dependencies.contains_key(pkg) && !manifest.dev_dependencies.contains_key(pkg)
        {
            anyhow::bail!(
                "Package '{}' is not in the manifest. Use `uvr add {0}` to add it.",
                pkg
            );
        }
    }
    let mut pins = HashMap::new();
    for pkg in old.map(|lf| lf.packages.as_slice()).unwrap_or_default() {
        if !targets.contains(&pkg.name) {
            pins.insert(
                pkg.name.clone(),
                uvr_core::resolver::locked_to_package_info(pkg)?,
            );
        }
    }
    Ok(pins)
}

/// `uvr lock --upgrade-package`: the lock-only half of `uvr update <pkg>`.
pub async fn run_upgrade_package(
    packages: Vec<String>,
    strategy: Option<ResolutionStrategy>,
) -> Result<()> {
    let project = Project::find_cwd().context("Not inside a uvr project")?;
    let start = ui::now();
    ui::info(format!(
        "Upgrading {} in uvr.lock",
        packages
            .iter()
            .map(|p| ui::palette::pkg(p).to_string())
            .collect::<Vec<_>>()
            .join(", ")
    ));
    let changed = upgrade_packages_in_lock(&project, &packages, |pins| {
        resolve_only_upgraded(&project, pins, strategy)
    })
    .await?;
    if changed {
        ui::summary(
            "Lockfile updated — nothing installed; run `uvr sync` to apply",
            format!(
                "resolved in {}",
                ui::palette::format_duration(start.elapsed())
            ),
        );
    }
    Ok(())
}

/// Re-resolve `packages` with everything else pinned and write `uvr.lock`
/// only if the result differs; returns whether it wrote. Never installs.
/// `resolve` turns pins into a lockfile (the network resolve in production,
/// a fixture index in tests).
async fn upgrade_packages_in_lock<F, Fut>(
    project: &Project,
    packages: &[String],
    resolve: F,
) -> Result<bool>
where
    F: FnOnce(HashMap<String, PackageInfo>) -> Fut,
    Fut: std::future::Future<Output = Result<Lockfile>>,
{
    let old = project.load_lockfile().context("Failed to read uvr.lock")?;
    let pins = targeted_upgrade_pins(&project.manifest, old.as_ref(), packages)?;
    // Without a lock there is nothing to hold back; a full resolve would
    // quietly move every package.
    let Some(old) = old else {
        anyhow::bail!("No uvr.lock to upgrade in. Run `uvr lock` first.");
    };
    let new = resolve(pins).await.with_context(|| {
        format!(
            "Targeted upgrade failed with the other packages held at their locked versions; \
             uvr.lock is unchanged. If the error above is a version conflict, the upgraded \
             package needs a newer version of a held-back dependency — upgrade that package \
             too (`uvr lock --upgrade-package {} --upgrade-package <conflicting-pkg>`) or \
             upgrade everything with `uvr lock --upgrade`.",
            packages.join(" --upgrade-package ")
        )
    })?;

    if new == old {
        ui::success("Nothing to upgrade — uvr.lock unchanged");
        return Ok(false);
    }
    for pkg in &new.packages {
        match old.get_package(&pkg.name) {
            Some(prev) if prev.version != pkg.version => {
                ui::row_upgrade(&pkg.name, &prev.version, &pkg.version)
            }
            None => ui::row_added(&pkg.name, &pkg.version),
            _ => {}
        }
    }
    for pkg in &old.packages {
        if new.get_package(&pkg.name).is_none() {
            ui::row_removed(&pkg.name, &pkg.version);
        }
    }
    project
        .save_lockfile(&new)
        .context("Failed to write uvr.lock")?;
    Ok(true)
}

/// Which registry to query for a `git = "..."` manifest value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum GitKind {
    GitHub,
    Forgejo,
    Gitlab,
    /// `git::<clone URL>`, any host (#190). `repository` is the URL.
    Git,
}

fn classify_git(git: &str) -> GitKind {
    if git.starts_with("git::") {
        GitKind::Git
    } else if git.starts_with("forgejo::") {
        GitKind::Forgejo
    } else if git.starts_with("gitlab::") {
        GitKind::Gitlab
    } else {
        GitKind::GitHub
    }
}

impl From<uvr_core::manifest::RemoteProvider> for GitKind {
    fn from(provider: uvr_core::manifest::RemoteProvider) -> Self {
        match provider {
            uvr_core::manifest::RemoteProvider::GitHub => GitKind::GitHub,
            uvr_core::manifest::RemoteProvider::Forgejo => GitKind::Forgejo,
            uvr_core::manifest::RemoteProvider::Gitlab => GitKind::Gitlab,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum NameBinding {
    None,
    Exact(String),
    ParentDependencies(std::collections::BTreeSet<String>),
}

impl NameBinding {
    fn is_bound(&self) -> bool {
        !matches!(self, NameBinding::None)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestOrigin {
    Manifest,
    Transitive,
}

#[derive(Debug, Clone)]
struct GitRequest {
    provider: GitKind,
    repository: String,
    requested_ref: String,
    subdirectory: Option<String>,
    binding: NameBinding,
    required: bool,
    origin: RequestOrigin,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct RequestIdentity {
    provider: GitKind,
    repository: String,
    requested_ref: String,
    subdirectory: Option<String>,
    bound: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CommitIdentity {
    provider: GitKind,
    repository: String,
    requested_ref: String,
}

impl GitRequest {
    fn identity(&self) -> RequestIdentity {
        RequestIdentity {
            provider: self.provider,
            repository: match self.provider {
                GitKind::GitHub => self.repository.to_ascii_lowercase(),
                GitKind::Forgejo | GitKind::Gitlab | GitKind::Git => self.repository.clone(),
            },
            requested_ref: self.requested_ref.clone(),
            subdirectory: self.subdirectory.clone(),
            bound: self.binding.is_bound(),
        }
    }

    /// Build a request from a manifest `git = "..."` dependency.
    ///
    /// Fails closed when the provider/source/revision cannot be parsed: a
    /// manifest entry that declares `git` must never be dropped, because
    /// dropping it would silently resolve the name from a registry instead.
    fn direct(
        name: &str,
        git: &str,
        exact: bool,
        rev: Option<&str>,
        subdirectory: Option<&str>,
    ) -> Result<Self> {
        let provider = classify_git(git);
        let (repository, requested_ref) =
            parse_request_spec(provider, git, rev).map_err(|reason| {
                anyhow::anyhow!(
                    "manifest git dependency '{name}' declares an unparseable git source \
                     '{git}'{rev}{reason}; refusing registry fallback",
                    git = uvr_core::auth::redact_url(git),
                    rev = match rev {
                        Some(rev) => format!(" with rev '{rev}'"),
                        None => String::new(),
                    },
                    reason = if reason.is_empty() {
                        reason
                    } else {
                        format!(": {reason}")
                    },
                )
            })?;
        // `rsplit` always yields at least one segment; the whole repository
        // string is the right fallback for a source without a `/`.
        let canonical_name = match provider {
            GitKind::Git => git_generic::repo_name(&repository),
            _ => repository.rsplit('/').next().unwrap_or(repository.as_str()),
        };
        let binding = if exact || subdirectory.is_some() || name != canonical_name {
            NameBinding::Exact(name.to_string())
        } else {
            NameBinding::None
        };
        Ok(GitRequest {
            provider,
            repository,
            requested_ref,
            subdirectory: subdirectory.map(str::to_string),
            binding,
            required: true,
            origin: RequestOrigin::Manifest,
        })
    }

    fn transitive(
        source: uvr_core::manifest::RemoteSource,
        parent_dependencies: &std::collections::BTreeSet<String>,
    ) -> Result<Self> {
        let provider = GitKind::from(source.provider);
        if source.subdirectory.is_some() && provider != GitKind::GitHub {
            anyhow::bail!(
                "Remotes entry '{}' selects a package directory on a non-GitHub target",
                source.git_spec()
            );
        }
        let binding = if source.explicit_name {
            NameBinding::Exact(source.name)
        } else if provider == GitKind::GitHub && source.subdirectory.is_some() {
            NameBinding::ParentDependencies(parent_dependencies.clone())
        } else {
            NameBinding::None
        };
        let required = binding.is_bound();
        Ok(GitRequest {
            provider,
            repository: source.repository,
            requested_ref: source.requested_ref.unwrap_or_else(|| "HEAD".to_string()),
            subdirectory: source.subdirectory,
            binding,
            required,
            origin: RequestOrigin::Transitive,
        })
    }
}

impl std::fmt::Display for GitRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.provider {
            GitKind::GitHub => write!(f, "{}@{}", self.repository, self.requested_ref)?,
            GitKind::Forgejo => write!(f, "forgejo::{}@{}", self.repository, self.requested_ref)?,
            GitKind::Gitlab => write!(f, "gitlab::{}@{}", self.repository, self.requested_ref)?,
            GitKind::Git => write!(f, "git::{}@{}", self.repository, self.requested_ref)?,
        }
        if let Some(subdirectory) = &self.subdirectory {
            write!(f, "#subdirectory={subdirectory}")?;
        }
        Ok(())
    }
}

/// `(repository, ref)` of a manifest `git` value and its `rev`, or why it
/// does not parse (an empty reason if the parser gives none).
fn parse_request_spec(
    provider: GitKind,
    git: &str,
    rev: Option<&str>,
) -> std::result::Result<(String, String), String> {
    let spec = match rev {
        Some(rev) => format!("{git}@{rev}"),
        None => git.to_string(),
    };
    let spec = spec.as_str();
    let parsed = match provider {
        GitKind::GitHub => parse_github_spec(spec)
            .map(|(owner, repo, git_ref)| (format!("{owner}/{repo}"), git_ref)),
        GitKind::Forgejo => {
            let body = spec.strip_prefix("forgejo::").unwrap_or(spec);
            parse_forgejo_spec(body)
                .map(|(host, owner, repo, git_ref)| (format!("{host}/{owner}/{repo}"), git_ref))
        }
        GitKind::Gitlab => {
            let body = spec.strip_prefix("gitlab::").unwrap_or(spec);
            parse_gitlab_spec(body)
                .map(|(host, project, git_ref)| (format!("{host}/{project}"), git_ref))
        }
        // The URL can hold `@` and `:`, so `rev` is not joined to it.
        GitKind::Git => {
            return git_generic::manifest_spec(git, rev).map(|spec| {
                let git_ref = spec.git_ref.unwrap_or_else(|| "HEAD".to_string());
                (spec.url, git_ref)
            })
        }
    };
    parsed.ok_or_else(String::new)
}

/// Seed the remote walk from manifest `git = "..."` dependencies. Propagates
/// the first malformed spec instead of silently skipping it.
fn collect_git_requests(manifest: &uvr_core::manifest::Manifest) -> Result<VecDeque<GitRequest>> {
    manifest
        .dependencies
        .iter()
        .chain(manifest.dev_dependencies.iter())
        .filter_map(|(name, spec)| {
            let DependencySpec::Detailed(dep) = spec else {
                return None;
            };
            let git = dep.git.as_deref()?;
            Some(GitRequest::direct(
                name,
                git,
                dep.exact,
                dep.rev.as_deref(),
                dep.subdirectory.as_deref(),
            ))
        })
        .collect()
}

/// Queue the `Remotes:` entries declared by the package `parent`. Messages
/// name `parent`, so a bad entry can be traced back to its DESCRIPTION.
fn enqueue_remote_entries(
    queue: &mut VecDeque<GitRequest>,
    parent: &str,
    entries: Vec<uvr_core::manifest::RemoteEntry>,
    parent_dependencies: &std::collections::BTreeSet<String>,
) -> Result<()> {
    for entry in entries {
        match entry {
            uvr_core::manifest::RemoteEntry::Source(source) => {
                queue.push_back(GitRequest::transitive(source, parent_dependencies)?);
            }
            uvr_core::manifest::RemoteEntry::Unsupported {
                entry,
                reason,
                bound: true,
            } => {
                anyhow::bail!(
                    "Unsupported bound Remotes entry '{entry}' in '{parent}': {reason}; \
                     refusing registry fallback"
                );
            }
            uvr_core::manifest::RemoteEntry::Unsupported {
                entry,
                reason,
                bound: false,
            } => tracing::warn!(
                "Ignoring unbound Remotes entry '{entry}' in '{parent}': {reason}; \
                 falling back to registry resolution"
            ),
        }
    }
    Ok(())
}

fn ensure_bound_name(request: &GitRequest, resolved_name: &str) -> Result<()> {
    match &request.binding {
        NameBinding::None => Ok(()),
        NameBinding::Exact(expected) if expected == resolved_name => Ok(()),
        NameBinding::Exact(expected) => anyhow::bail!(
            "{} git dependency '{}' resolves to DESCRIPTION Package: '{}'; refusing registry fallback",
            match request.origin {
                RequestOrigin::Manifest => "manifest",
                RequestOrigin::Transitive => "Remotes",
            },
            expected,
            resolved_name
        ),
        NameBinding::ParentDependencies(dependencies) if dependencies.contains(resolved_name) => {
            Ok(())
        }
        NameBinding::ParentDependencies(dependencies) => {
            let dependencies = if dependencies.is_empty() {
                "none".to_string()
            } else {
                dependencies.iter().cloned().collect::<Vec<_>>().join(", ")
            };
            anyhow::bail!(
                "nested Remotes entry '{request}' resolves to DESCRIPTION Package: \
                 '{resolved_name}', which is not an install-time dependency of its parent \
                 (declared: {dependencies}); refusing registry fallback"
            )
        }
    }
}

fn commit_identity(request: &GitRequest) -> CommitIdentity {
    CommitIdentity {
        provider: request.provider,
        repository: match request.provider {
            GitKind::GitHub => request.repository.to_ascii_lowercase(),
            GitKind::Forgejo | GitKind::Gitlab | GitKind::Git => request.repository.clone(),
        },
        requested_ref: request.requested_ref.clone(),
    }
}

async fn memoized_commit<F, Fut>(
    memo: &mut HashMap<CommitIdentity, std::result::Result<String, String>>,
    key: CommitIdentity,
    fetch: F,
) -> Result<String>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = uvr_core::error::Result<String>>,
{
    if let Some(cached) = memo.get(&key) {
        return cached.clone().map_err(anyhow::Error::msg);
    }
    let fetched = fetch().await.map_err(|error| error.to_string());
    memo.insert(key, fetched.clone());
    fetched.map_err(anyhow::Error::msg)
}

/// A manifest `url` dependency, downloaded: the package, its `Remotes:`, and
/// its install-time dependency names.
type UrlSeed = (
    PackageInfo,
    Vec<uvr_core::manifest::RemoteEntry>,
    std::collections::BTreeSet<String>,
);

/// Download and check each manifest `url` dependency (#189). The tarball's
/// DESCRIPTION must name the manifest key; otherwise the key would quietly
/// resolve from a registry instead.
async fn resolve_url_deps(
    client: &reqwest::Client,
    manifest: &uvr_core::manifest::Manifest,
) -> Result<Vec<UrlSeed>> {
    let mut seeds = Vec::new();
    for (name, spec) in manifest
        .dependencies
        .iter()
        .chain(manifest.dev_dependencies.iter())
    {
        let Some(url) = spec.url() else {
            continue;
        };
        let seed = resolve_url_package(client, url).await?;
        check_url_package_name(name, url, &seed.0.name)?;
        seeds.push(seed);
    }
    Ok(seeds)
}

fn check_url_package_name(key: &str, url: &str, actual: &str) -> Result<()> {
    if key != actual {
        anyhow::bail!(
            "manifest url dependency '{key}' is package '{actual}' ({url}); rename the \
             uvr.toml entry to '{actual}'; refusing registry fallback"
        );
    }
    Ok(())
}

/// Seed `pre_resolved` with the manifest's `path` dependencies, read from
/// disk relative to `root` (the manifest directory). A path package is a
/// direct, user-chosen source like a manifest git dependency, so its
/// DESCRIPTION `Remotes:` are queued for the git walk too.
fn seed_local_deps(
    manifest: &uvr_core::manifest::Manifest,
    root: &std::path::Path,
    queue: &mut VecDeque<GitRequest>,
    pre_resolved: &mut HashMap<String, PackageInfo>,
    resolved_from: &mut HashMap<String, String>,
) -> Result<()> {
    for (key, spec) in manifest
        .dependencies
        .iter()
        .chain(manifest.dev_dependencies.iter())
    {
        let Some(path) = spec.path() else {
            continue;
        };
        let (info, remotes, dependencies) =
            uvr_core::registry::local::resolve_local_package(root, path)
                .with_context(|| format!("Failed to read local dependency '{key}'"))?;
        // The resolver looks the manifest key up in `pre_resolved`; a
        // different DESCRIPTION name would send the key to a registry.
        if info.name != *key {
            anyhow::bail!(
                "manifest path dependency '{key}' points at '{path}', whose DESCRIPTION \
                 declares Package: '{}'; rename the dependency to match or fix the path",
                info.name
            );
        }
        if let Some(previous) = pre_resolved.get(key) {
            if previous.source != info.source {
                anyhow::bail!(
                    "'{key}' is declared with two different local paths; keep one of them"
                );
            }
            continue;
        }
        resolved_from.insert(key.clone(), format!("path {path}"));
        pre_resolved.insert(key.clone(), info);
        enqueue_remote_entries(queue, key, remotes, &dependencies)?;
    }
    Ok(())
}

/// A URL tarball whose bytes changed since uvr.lock was written is accepted
/// only by `uvr lock --upgrade`, which says so. Any other re-lock (`uvr lock`
/// on a stale lock, `uvr add` of another package) refuses: it would
/// otherwise adopt the new bytes as a side effect, the change `uvr sync`
/// refuses as a checksum mismatch. Only for resolutions written to disk.
fn check_changed_url_tarballs(
    existing: Option<&Lockfile>,
    fresh: &Lockfile,
    upgrade: bool,
) -> Result<()> {
    let Some(existing) = existing else {
        return Ok(());
    };
    for pkg in fresh
        .packages
        .iter()
        .filter(|p| p.source == PackageSource::Url)
    {
        let Some(old) = existing.get_package(&pkg.name) else {
            continue;
        };
        if old.url == pkg.url && old.checksum != pkg.checksum {
            if !upgrade {
                anyhow::bail!(
                    "The file at {} changed since uvr.lock was written ({} -> {}). \
                     Run `uvr lock --upgrade` to accept the new file.",
                    pkg.url.as_deref().unwrap_or_default(),
                    old.checksum.as_deref().unwrap_or("no checksum"),
                    pkg.checksum.as_deref().unwrap_or("no checksum"),
                );
            }
            tracing::warn!(
                "The file at {} changed since uvr.lock was written ({} -> {}); uvr.lock now \
                 records the new checksum.",
                pkg.url.as_deref().unwrap_or_default(),
                old.checksum.as_deref().unwrap_or("no checksum"),
                pkg.checksum.as_deref().unwrap_or("no checksum"),
            );
        }
    }
    Ok(())
}

/// Resolve source-chained git dependencies. Bound requests are required and
/// enforce DESCRIPTION identity; unbound root hints may fall back to registries.
/// Commit identity is memoized separately from bound resolution identity.
async fn resolve_git_deps(
    client: &reqwest::Client,
    manifest: &uvr_core::manifest::Manifest,
    root: &std::path::Path,
    url_seeds: Vec<UrlSeed>,
) -> Result<HashMap<String, PackageInfo>> {
    let mut queue = collect_git_requests(manifest)?;
    let mut pre_resolved: HashMap<String, PackageInfo> = HashMap::new();
    let mut resolved_from: HashMap<String, String> = HashMap::new();
    // A manifest URL tarball is a manifest source like a git one, so its
    // `Remotes:` join the walk (#244 source-chain rule).
    for (info, remotes, parent_dependencies) in url_seeds {
        enqueue_remote_entries(&mut queue, &info.name, remotes, &parent_dependencies)?;
        resolved_from.insert(info.name.clone(), info.url.clone());
        pre_resolved.insert(info.name.clone(), info);
    }
    seed_local_deps(
        manifest,
        root,
        &mut queue,
        &mut pre_resolved,
        &mut resolved_from,
    )?;
    let mut outcomes: HashMap<RequestIdentity, std::result::Result<String, String>> =
        HashMap::new();
    let mut commit_memo: HashMap<CommitIdentity, std::result::Result<String, String>> =
        HashMap::new();

    while let Some(request) = queue.pop_front() {
        let identity = request.identity();
        if let Some(outcome) = outcomes.get(&identity) {
            match outcome {
                Ok(name) => ensure_bound_name(&request, name)?,
                Err(error) if request.required => {
                    anyhow::bail!("Failed to resolve bound git package {request}: {error}")
                }
                Err(_) => {}
            }
            continue;
        }

        let resolved: Result<_, anyhow::Error> = match request.provider {
            GitKind::GitHub => {
                let Some((owner, repo)) = request.repository.split_once('/') else {
                    anyhow::bail!("Invalid GitHub request '{request}'");
                };
                let commit_key = commit_identity(&request);
                match memoized_commit(&mut commit_memo, commit_key, || {
                    fetch_commit_sha(client, owner, repo, &request.requested_ref)
                })
                .await
                {
                    Ok(commit) => resolve_github_package_with_remote_entries_at_commit_bound(
                        client,
                        owner,
                        repo,
                        &commit,
                        request.subdirectory.as_deref(),
                        request.binding.is_bound(),
                    )
                    .await
                    .map(|(info, remotes)| {
                        let install_dependencies = info
                            .requires
                            .iter()
                            .map(|dependency| dependency.name.clone())
                            .collect();
                        (info, remotes, install_dependencies)
                    })
                    .map_err(Into::into),
                    Err(error) => Err(error),
                }
            }
            GitKind::Forgejo => {
                let parts: Vec<&str> = request.repository.split('/').collect();
                let [host, owner, repo] = parts.as_slice() else {
                    anyhow::bail!("Invalid Forgejo request '{request}'");
                };
                let commit_key = commit_identity(&request);
                match memoized_commit(&mut commit_memo, commit_key, || {
                    fetch_forgejo_commit_sha(client, host, owner, repo, &request.requested_ref)
                })
                .await
                {
                    Ok(commit) => {
                        resolve_forgejo_package_with_remote_entries_and_install_dependencies_at_commit_bound(
                            client,
                            host,
                            owner,
                            repo,
                            &commit,
                            request.binding.is_bound(),
                        )
                    }
                    .await
                    .map_err(Into::into),
                    Err(error) => Err(error),
                }
            }
            GitKind::Gitlab => {
                let Some((host, project)) = request.repository.split_once('/') else {
                    anyhow::bail!("Invalid GitLab request '{request}'");
                };
                let commit_key = commit_identity(&request);
                match memoized_commit(&mut commit_memo, commit_key, || {
                    fetch_gitlab_commit_sha(client, host, project, &request.requested_ref)
                })
                .await
                {
                    Ok(commit) => {
                        resolve_gitlab_package_with_remote_entries_and_install_dependencies_at_commit_bound(
                            client,
                            host,
                            project,
                            &commit,
                            request.binding.is_bound(),
                        )
                    }
                    .await
                    .map_err(Into::into),
                    Err(error) => Err(error),
                }
            }
            GitKind::Git => {
                let url = request.repository.as_str();
                let commit_key = commit_identity(&request);
                match memoized_commit(&mut commit_memo, commit_key, || {
                    git_generic::fetch_commit_sha(url, &request.requested_ref)
                })
                .await
                {
                    Ok(commit) => git_generic::resolve_git_package_at_commit_bound(
                        &uvr_core::env_vars::cache_dir_or_temp(),
                        url,
                        &commit,
                        request.binding.is_bound(),
                    )
                    .await
                    .map_err(Into::into),
                    Err(error) => Err(error),
                }
            }
        };

        let (info, remotes, parent_dependencies) = match resolved {
            Ok(resolved) => resolved,
            Err(error) => {
                let error = format!("{error:#}");
                outcomes.insert(identity, Err(error.clone()));
                if request.required {
                    anyhow::bail!("Failed to resolve bound git package {request}: {error}");
                }
                tracing::warn!(
                    "Failed to fetch unbound git Remote {request} ({error}); falling back to registry resolution"
                );
                continue;
            }
        };

        let parent = info.name.clone();
        outcomes.insert(identity, Ok(parent.clone()));
        ensure_bound_name(&request, &parent)?;

        if let Some(existing) = pre_resolved.get(&info.name) {
            if !is_same_resolution(existing, &info) {
                let previous = resolved_from
                    .get(&info.name)
                    .map(String::as_str)
                    .unwrap_or("?");
                return Err(anyhow::anyhow!(
                    "git dependency '{name}' resolves to two different sources:\n  \
                     - {previous} → v{previous_version} ({previous_checksum}, {previous_directory})\n  \
                     - {request} → v{version} ({checksum}, {directory})\n\
                     Pin a single source/ref/subdirectory for '{name}' to disambiguate.",
                    name = info.name,
                    previous_version = existing.version,
                    previous_checksum = existing.checksum.as_deref().unwrap_or("no checksum"),
                    previous_directory = existing
                        .subdirectory
                        .as_deref()
                        .unwrap_or("repository root"),
                    version = info.version,
                    checksum = info.checksum.as_deref().unwrap_or("no checksum"),
                    directory = info
                        .subdirectory
                        .as_deref()
                        .unwrap_or("repository root"),
                ));
            }
        } else {
            resolved_from.insert(info.name.clone(), request.to_string());
            pre_resolved.insert(info.name.clone(), info);
        }

        enqueue_remote_entries(&mut queue, &parent, remotes, &parent_dependencies)?;
    }

    Ok(pre_resolved)
}

fn is_same_resolution(a: &PackageInfo, b: &PackageInfo) -> bool {
    a.version == b.version && a.checksum == b.checksum && a.subdirectory == b.subdirectory
}

#[cfg(test)]
mod tests {
    use super::*;
    use uvr_core::manifest::{RemoteEntry, RemoteProvider, RemoteSource};

    #[tokio::test]
    async fn plain_lock_reuses_an_unchanged_resolution_without_network() {
        let temp = tempfile::TempDir::new().unwrap();
        let mut manifest = uvr_core::manifest::Manifest::new("test", None);
        manifest.add_dep(
            "jsonlite".into(),
            DependencySpec::Version("*".into()),
            false,
        );
        manifest.write(&temp.path().join("uvr.toml")).unwrap();
        let project = Project::find(temp.path()).unwrap();
        let mut locked: Lockfile = "[r]\nversion = \"*\"\n\n[[package]]\nname = \"jsonlite\"\nversion = \"1.8.8\"\nsource = \"cran\"\nurl = \"https://cran.example/jsonlite_1.8.8.tar.gz\"\n".parse().unwrap();
        locked.manifest_fingerprint = Some(manifest.lock_fingerprint().unwrap());
        project.save_lockfile(&locked).unwrap();
        let result = resolve_and_lock(&project, false).await.unwrap();
        assert_eq!(result, locked);
        assert_eq!(project.load_lockfile().unwrap().unwrap(), locked);
    }

    fn git_dep(git: &str, rev: Option<&str>, subdirectory: Option<&str>) -> DependencySpec {
        DependencySpec::Detailed(uvr_core::manifest::DetailedDep {
            git: Some(git.to_string()),
            rev: rev.map(str::to_string),
            subdirectory: subdirectory.map(str::to_string),
            ..Default::default()
        })
    }

    fn remote(
        name: &str,
        explicit_name: bool,
        repository: &str,
        requested_ref: Option<&str>,
        subdirectory: Option<&str>,
    ) -> RemoteEntry {
        RemoteEntry::Source(RemoteSource {
            name: name.to_string(),
            explicit_name,
            provider: RemoteProvider::GitHub,
            repository: repository.to_string(),
            requested_ref: requested_ref.map(str::to_string),
            subdirectory: subdirectory.map(str::to_string),
        })
    }

    fn package_info(version: &str, checksum: &str, subdirectory: Option<&str>) -> PackageInfo {
        PackageInfo {
            name: "nested".to_string(),
            version: semver::Version::parse(version).unwrap(),
            source: uvr_core::lockfile::PackageSource::GitHub,
            checksum: Some(checksum.to_string()),
            requires: Vec::new(),
            url: String::new(),
            raw_version: None,
            system_requirements: None,
            subdirectory: subdirectory.map(str::to_string),
        }
    }

    #[test]
    fn request_identity_includes_ref_provider_and_package_directory() {
        let make = |subdirectory: Option<&str>| GitRequest {
            provider: GitKind::GitHub,
            repository: "owner/repo".into(),
            requested_ref: "main".into(),
            subdirectory: subdirectory.map(str::to_string),
            binding: NameBinding::None,
            required: false,
            origin: RequestOrigin::Transitive,
        };
        assert_ne!(
            make(Some("pkgs/a")).identity(),
            make(Some("pkgs/b")).identity()
        );
        assert_ne!(make(Some("pkgs/a")).identity(), make(None).identity());

        let mut other_ref = make(Some("pkgs/a"));
        other_ref.requested_ref = "dev".into();
        assert_ne!(make(Some("pkgs/a")).identity(), other_ref.identity());

        let mut other_provider = make(Some("pkgs/a"));
        other_provider.provider = GitKind::Forgejo;
        assert_ne!(make(Some("pkgs/a")).identity(), other_provider.identity());

        let mut bound = make(Some("pkgs/a"));
        bound.binding = NameBinding::Exact("nested".into());
        assert_ne!(make(Some("pkgs/a")).identity(), bound.identity());
    }

    #[test]
    fn only_manifest_git_sources_seed_the_remote_walk() {
        let mut manifest = uvr_core::manifest::Manifest::new("t", None);
        manifest.add_dep(
            "registry".into(),
            DependencySpec::Version("*".into()),
            false,
        );
        manifest.add_dep(
            "nested".into(),
            git_dep("owner/repo", Some("main"), Some("pkgs/nested")),
            false,
        );
        manifest.add_dep("root".into(), git_dep("owner/root", None, None), true);

        let queue = collect_git_requests(&manifest).unwrap();
        assert_eq!(queue.len(), 2);
        assert!(queue.iter().all(|request| request.required));
        let nested = queue
            .iter()
            .find(|request| request.subdirectory.is_some())
            .unwrap();
        assert_eq!(nested.binding, NameBinding::Exact("nested".into()));
        let root = queue
            .iter()
            .find(|request| request.subdirectory.is_none())
            .unwrap();
        assert_eq!(root.binding, NameBinding::None);
    }

    #[test]
    fn malformed_manifest_git_specs_fail_closed_instead_of_seeding_an_empty_queue() {
        // A manifest key matching the repo basename used to yield an unbound
        // request, so an unparseable spec silently emptied the queue and let
        // the name resolve from a registry instead.
        let cases = [
            ("repo", "owner/repo", Some("bad ref")),
            ("aliased", "owner/repo", Some("bad ref")),
            ("root", "owner", None),
        ];
        for (name, git, rev) in cases {
            let mut manifest = uvr_core::manifest::Manifest::new("t", None);
            manifest.add_dep(name.into(), git_dep(git, rev, None), false);

            let error = collect_git_requests(&manifest)
                .expect_err("malformed git spec must not be dropped from the queue")
                .to_string();
            assert!(error.contains(name), "{error}");
            assert!(error.contains(git), "{error}");
            assert!(error.contains("refusing registry fallback"), "{error}");
            if let Some(rev) = rev {
                assert!(error.contains(rev), "{error}");
            }
        }
    }

    #[test]
    fn description_alias_bindings_survive_serialization_and_ordinary_root_stays_unbound() {
        let imported = uvr_core::manifest::Manifest::from_description_str(
            "Package: parent\nImports: Alias, repo, plain, Nested\n\
             Remotes: Alias=owner/aliased@main, repo=owner/repo, owner/plain, \
             Nested=owner/mono:packages/nested@dev\n",
        )
        .unwrap();
        let serialized = imported.to_toml_string().unwrap();
        let reparsed: uvr_core::manifest::Manifest = serialized.parse().unwrap();
        let queue = collect_git_requests(&reparsed).unwrap();

        let differing_alias = queue
            .iter()
            .find(|request| request.repository == "owner/aliased")
            .unwrap();
        assert_eq!(differing_alias.binding, NameBinding::Exact("Alias".into()));
        let same_name_alias = queue
            .iter()
            .find(|request| request.repository == "owner/repo")
            .unwrap();
        assert_eq!(same_name_alias.binding, NameBinding::Exact("repo".into()));
        let ordinary = queue
            .iter()
            .find(|request| request.repository == "owner/plain")
            .unwrap();
        assert_eq!(ordinary.binding, NameBinding::None);
        let nested = queue
            .iter()
            .find(|request| request.subdirectory.is_some())
            .unwrap();
        assert_eq!(nested.binding, NameBinding::Exact("Nested".into()));
    }

    #[test]
    fn explicit_transitive_aliases_are_exact_and_required_for_every_provider() {
        let cases = [
            (RemoteProvider::GitHub, "owner/repo"),
            (RemoteProvider::Forgejo, "code.example/team/repo"),
            (RemoteProvider::Gitlab, "gitlab.example/group/repo"),
        ];
        for (provider, repository) in cases {
            let request = GitRequest::transitive(
                RemoteSource {
                    name: "Alias".into(),
                    explicit_name: true,
                    provider,
                    repository: repository.into(),
                    requested_ref: Some("main".into()),
                    subdirectory: None,
                },
                &Default::default(),
            )
            .unwrap();
            assert_eq!(request.binding, NameBinding::Exact("Alias".into()));
            assert!(request.required);
            ensure_bound_name(&request, "Alias").unwrap();
            let error = ensure_bound_name(&request, "Actual")
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("Alias") && error.contains("Actual"),
                "{error}"
            );
        }
    }

    #[test]
    fn transitive_github_bindings_are_explicit_or_inferred_from_parent_deps() {
        let dependencies = ["actual", "other"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let mut queue = VecDeque::new();
        enqueue_remote_entries(
            &mut queue,
            "parent",
            vec![
                remote(
                    "alias",
                    true,
                    "owner/mono",
                    Some("main"),
                    Some("pkgs/component"),
                ),
                remote(
                    "component",
                    false,
                    "owner/mono",
                    Some("main"),
                    Some("pkgs/component"),
                ),
                remote("root", false, "owner/root", None, None),
            ],
            &dependencies,
        )
        .unwrap();

        assert_eq!(queue[0].binding, NameBinding::Exact("alias".into()));
        assert!(queue[0].required);
        ensure_bound_name(&queue[0], "alias").unwrap();
        assert_eq!(
            queue[1].binding,
            NameBinding::ParentDependencies(dependencies)
        );
        assert!(queue[1].required);
        assert_eq!(queue[2].binding, NameBinding::None);
        assert!(!queue[2].required);
        assert_eq!(queue[0].requested_ref, "main");
        assert_eq!(queue[0].subdirectory.as_deref(), Some("pkgs/component"));
    }

    #[test]
    fn unaliased_suggested_only_nested_remote_fails_closed() {
        let mut queue = VecDeque::new();
        enqueue_remote_entries(
            &mut queue,
            "parent",
            vec![remote(
                "suggested",
                false,
                "owner/mono",
                None,
                Some("pkgs/suggested"),
            )],
            &Default::default(),
        )
        .unwrap();
        let request = queue.pop_front().unwrap();
        assert!(request.required);
        assert_eq!(
            request.binding,
            NameBinding::ParentDependencies(Default::default())
        );
        let error = ensure_bound_name(&request, "suggested")
            .unwrap_err()
            .to_string();
        assert!(error.contains("not an install-time dependency"), "{error}");
        assert!(error.contains("refusing registry fallback"), "{error}");
    }

    #[test]
    fn recursive_enqueueing_keeps_nested_github_requests_bound() {
        let mut queue = VecDeque::new();
        let first_dependencies = ["child"].into_iter().map(str::to_string).collect();
        enqueue_remote_entries(
            &mut queue,
            "parent",
            vec![remote(
                "child",
                false,
                "owner/mono",
                None,
                Some("pkgs/child"),
            )],
            &first_dependencies,
        )
        .unwrap();
        let child = queue.pop_front().unwrap();
        ensure_bound_name(&child, "child").unwrap();

        let child_dependencies = ["grandchild"].into_iter().map(str::to_string).collect();
        enqueue_remote_entries(
            &mut queue,
            "parent",
            vec![remote(
                "grandchild",
                false,
                "owner/other",
                Some("v2"),
                Some("r/grandchild"),
            )],
            &child_dependencies,
        )
        .unwrap();
        let grandchild = queue.pop_front().unwrap();
        assert_eq!(grandchild.requested_ref, "v2");
        assert_eq!(grandchild.subdirectory.as_deref(), Some("r/grandchild"));
        ensure_bound_name(&grandchild, "grandchild").unwrap();
    }

    #[test]
    fn bound_failures_and_name_mismatches_refuse_fallback() {
        let mut queue = VecDeque::new();
        let error = enqueue_remote_entries(
            &mut queue,
            "parentpkg",
            vec![RemoteEntry::Unsupported {
                entry: "owner/repo/subdir#42".into(),
                reason: "pull requests are unsupported".into(),
                bound: true,
            }],
            &Default::default(),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("refusing registry fallback"), "{error}");
        assert!(
            error.contains("'owner/repo/subdir#42' in 'parentpkg'"),
            "{error}"
        );

        let exact = GitRequest {
            provider: GitKind::GitHub,
            repository: "owner/repo".into(),
            requested_ref: "main".into(),
            subdirectory: Some("pkgs/expected".into()),
            binding: NameBinding::Exact("expected".into()),
            required: true,
            origin: RequestOrigin::Transitive,
        };
        ensure_bound_name(&exact, "expected").unwrap();
        let error = ensure_bound_name(&exact, "actual").unwrap_err().to_string();
        assert!(
            error.contains("expected") && error.contains("actual"),
            "{error}"
        );
        assert!(error.contains("refusing registry fallback"), "{error}");

        let inferred = GitRequest {
            binding: NameBinding::ParentDependencies(
                ["actual"].into_iter().map(str::to_string).collect(),
            ),
            ..exact
        };
        ensure_bound_name(&inferred, "actual").unwrap();
        assert!(ensure_bound_name(&inferred, "other").is_err());
    }

    #[test]
    fn unsupported_unbound_root_remote_is_not_enqueued() {
        // Capture the warning: it must name the entry and the package that
        // declared it (#168).
        let log = tempfile::NamedTempFile::new().unwrap();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(std::sync::Arc::new(log.reopen().unwrap()))
            .with_ansi(false)
            .finish();
        let mut queue = VecDeque::new();
        tracing::subscriber::with_default(subscriber, || {
            enqueue_remote_entries(
                &mut queue,
                "parentpkg",
                vec![RemoteEntry::Unsupported {
                    entry: "owner/repo#42".into(),
                    reason: "pull requests are unsupported".into(),
                    bound: false,
                }],
                &Default::default(),
            )
            .unwrap();
        });
        assert!(queue.is_empty());
        let logged = std::fs::read_to_string(log.path()).unwrap();
        assert!(
            logged.contains("WARN") && logged.contains("'owner/repo#42' in 'parentpkg'"),
            "{logged}"
        );
    }

    #[tokio::test]
    async fn moving_ref_resolution_is_memoized_across_subdirectories() {
        let calls = std::cell::Cell::new(0usize);
        let mut memo = HashMap::new();
        let key = CommitIdentity {
            provider: GitKind::GitHub,
            repository: "owner/repo".into(),
            requested_ref: "main".into(),
        };
        let first = memoized_commit(&mut memo, key.clone(), || {
            calls.set(calls.get() + 1);
            async { Ok("commit-a".to_string()) }
        })
        .await
        .unwrap();
        let second = memoized_commit(&mut memo, key, || {
            calls.set(calls.get() + 1);
            async { Ok("commit-b".to_string()) }
        })
        .await
        .unwrap();
        assert_eq!(first, "commit-a");
        assert_eq!(second, "commit-a");
        assert_eq!(calls.get(), 1);
    }

    // #190: a `git::` dependency keeps its URL as the repository, its `rev`
    // apart from the URL, and binds its name only when the manifest key is
    // not the repository name.
    #[test]
    fn generic_git_manifest_requests_parse_without_joining_rev() {
        let request = |name: &str, git: &str, rev: Option<&str>| {
            let mut manifest = uvr_core::manifest::Manifest::new("t", None);
            manifest.add_dep(name.into(), git_dep(git, rev, None), false);
            collect_git_requests(&manifest).map(|mut queue| queue.pop_front().unwrap())
        };

        let plain = request("repo", "git::git@host:team/repo.git", Some("v1")).unwrap();
        assert_eq!(plain.provider, GitKind::Git);
        assert_eq!(plain.repository, "git@host:team/repo.git");
        assert_eq!(plain.requested_ref, "v1");
        assert_eq!(plain.binding, NameBinding::None);
        assert_eq!(plain.to_string(), "git::git@host:team/repo.git@v1");

        let head = request("repo", "git::https://Host.example/Team/repo.git", None).unwrap();
        assert_eq!(head.requested_ref, "HEAD");
        // A URL is not case-folded like a GitHub owner/repo.
        assert_eq!(
            head.identity().repository,
            "https://Host.example/Team/repo.git"
        );

        let aliased = request("anypkg", "git::git@host:repo.git", Some("main")).unwrap();
        assert_eq!(aliased.repository, "git@host:repo.git");
        assert_eq!(aliased.binding, NameBinding::Exact("anypkg".into()));

        let error = request("repo", "git::https://tok@host/repo.git", None)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("refusing registry fallback")
                && error.contains("credentials")
                && error.contains("https://***@host/repo.git"),
            "{error}"
        );
        assert!(!error.contains("tok@"), "{error}");
        let error = request("repo", "git::https://host/repo.git@v1", Some("v2"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("given twice"), "{error}");
    }

    #[test]
    fn commit_identity_is_shared_by_bound_and_unbound_requests_for_every_provider() {
        for provider in [
            GitKind::GitHub,
            GitKind::Forgejo,
            GitKind::Gitlab,
            GitKind::Git,
        ] {
            let unbound = GitRequest {
                provider,
                repository: "host/owner/repo".into(),
                requested_ref: "main".into(),
                subdirectory: None,
                binding: NameBinding::None,
                required: false,
                origin: RequestOrigin::Transitive,
            };
            let bound = GitRequest {
                binding: NameBinding::Exact("Alias".into()),
                required: true,
                ..unbound.clone()
            };
            assert_eq!(commit_identity(&unbound), commit_identity(&bound));
            assert_ne!(unbound.identity(), bound.identity());
        }
    }

    #[test]
    fn resolutions_differing_only_by_package_directory_conflict() {
        let sha = "git:0123456789abcdef0123456789abcdef01234567";
        let a = package_info("1.0.0", sha, Some("pkgs/a"));
        assert!(is_same_resolution(
            &a,
            &package_info("1.0.0", sha, Some("pkgs/a"))
        ));
        assert!(!is_same_resolution(
            &a,
            &package_info("1.0.0", sha, Some("pkgs/b"))
        ));
        assert!(!is_same_resolution(&a, &package_info("1.0.0", sha, None)));
        assert!(!is_same_resolution(
            &a,
            &package_info("1.0.1", sha, Some("pkgs/a"))
        ));
    }

    fn url_seed(remotes: Vec<RemoteEntry>) -> UrlSeed {
        let info = PackageInfo {
            name: "tpkg".to_string(),
            version: semver::Version::new(1, 2, 0),
            source: PackageSource::Url,
            checksum: Some(format!("sha256:{}", "ab".repeat(32))),
            requires: Vec::new(),
            url: "https://example.org/tpkg_1.2.0.tar.gz".to_string(),
            raw_version: Some("1.2.0".to_string()),
            system_requirements: None,
            subdirectory: None,
        };
        (info, remotes, Default::default())
    }

    fn url_manifest() -> uvr_core::manifest::Manifest {
        let mut manifest = uvr_core::manifest::Manifest::new("t", None);
        manifest.add_dep(
            "tpkg".into(),
            DependencySpec::Detailed(uvr_core::manifest::DetailedDep {
                url: Some("https://example.org/tpkg_1.2.0.tar.gz".into()),
                ..Default::default()
            }),
            false,
        );
        manifest
    }

    struct NoRegistry;

    impl uvr_core::resolver::PackageRegistry for NoRegistry {
        fn resolve_package(
            &self,
            name: &str,
            _constraint: Option<&str>,
        ) -> uvr_core::error::Result<PackageInfo> {
            Err(uvr_core::error::UvrError::PackageNotFound(name.to_string()))
        }
    }

    #[tokio::test]
    async fn url_dependency_is_locked_with_its_url_and_checksum() {
        let manifest = url_manifest();
        let pre_resolved = resolve_git_deps(
            &reqwest::Client::new(),
            &manifest,
            std::path::Path::new("."),
            vec![url_seed(Vec::new())],
        )
        .await
        .unwrap();
        let lockfile = Resolver::new(&NoRegistry)
            .resolve(&manifest, Some("4.4.2"), None, pre_resolved)
            .unwrap();

        let text = lockfile.to_toml_string().unwrap();
        assert!(text.contains(r#"source = "url""#), "{text}");
        assert!(
            text.contains(r#"url = "https://example.org/tpkg_1.2.0.tar.gz""#),
            "{text}"
        );
        assert!(text.contains(r#"checksum = "sha256:abab"#), "{text}");
        let reparsed: Lockfile = text.parse().unwrap();
        assert_eq!(reparsed, lockfile);
    }

    #[tokio::test]
    async fn url_dependency_remotes_join_the_walk() {
        // A bound Remotes entry the walk cannot follow fails closed, which
        // proves the URL package's DESCRIPTION reached the walk at all.
        let error = resolve_git_deps(
            &reqwest::Client::new(),
            &url_manifest(),
            std::path::Path::new("."),
            vec![url_seed(vec![RemoteEntry::Unsupported {
                entry: "Alias=url::https://example.org/other.tar.gz".into(),
                reason: "unsupported provider".into(),
                bound: true,
            }])],
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains("refusing registry fallback"), "{error}");
    }

    #[test]
    fn url_package_must_match_its_manifest_key() {
        check_url_package_name("tpkg", "https://example.org/t.tar.gz", "tpkg").unwrap();
        let error = check_url_package_name("tpkg", "https://example.org/t.tar.gz", "other")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("'tpkg'") && error.contains("'other'"),
            "{error}"
        );
        assert!(error.contains("refusing registry fallback"), "{error}");
    }

    fn path_dep(path: &str) -> DependencySpec {
        DependencySpec::Detailed(uvr_core::manifest::DetailedDep {
            path: Some(path.to_string()),
            ..Default::default()
        })
    }

    fn seed(
        manifest: &uvr_core::manifest::Manifest,
        root: &std::path::Path,
    ) -> Result<(VecDeque<GitRequest>, HashMap<String, PackageInfo>)> {
        let mut queue = VecDeque::new();
        let mut pre_resolved = HashMap::new();
        seed_local_deps(
            manifest,
            root,
            &mut queue,
            &mut pre_resolved,
            &mut HashMap::new(),
        )?;
        Ok((queue, pre_resolved))
    }

    #[test]
    fn path_deps_are_read_relative_to_the_manifest_and_seed_their_remotes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("project");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir_all(tmp.path().join("mypkg")).unwrap();
        std::fs::write(
            tmp.path().join("mypkg/DESCRIPTION"),
            "Package: mypkg\nVersion: 0.2.0\nImports: helper\nRemotes: owner/helper\n",
        )
        .unwrap();
        let mut manifest = uvr_core::manifest::Manifest::new("t", None);
        manifest.add_dep("mypkg".into(), path_dep("../mypkg"), true);

        let (queue, pre_resolved) = seed(&manifest, &root).unwrap();
        let info = &pre_resolved["mypkg"];
        assert_eq!(info.version.to_string(), "0.2.0");
        assert_eq!(
            info.source,
            uvr_core::lockfile::PackageSource::Local {
                path: "../mypkg".into()
            }
        );
        // A path package is a manifest source: its `Remotes:` join the walk,
        // bound to its own install-time dependencies like a git parent's.
        assert_eq!(queue.len(), 1);
        assert_eq!(queue[0].repository, "owner/helper");
        assert_eq!(queue[0].origin, RequestOrigin::Transitive);
    }

    #[test]
    fn path_dep_errors_name_the_dependency_and_never_fall_back() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("actual")).unwrap();
        std::fs::write(
            tmp.path().join("actual/DESCRIPTION"),
            "Package: actual\nVersion: 1.0.0\n",
        )
        .unwrap();

        let mut renamed = uvr_core::manifest::Manifest::new("t", None);
        renamed.add_dep("alias".into(), path_dep("actual"), false);
        let err = format!("{:#}", seed(&renamed, tmp.path()).unwrap_err());
        assert!(
            err.contains("'alias'") && err.contains("Package: 'actual'"),
            "{err}"
        );

        let mut missing = uvr_core::manifest::Manifest::new("t", None);
        missing.add_dep("gone".into(), path_dep("gone"), false);
        let err = format!("{:#}", seed(&missing, tmp.path()).unwrap_err());
        assert!(
            err.contains("'gone'") && err.contains("does not exist"),
            "{err}"
        );
    }

    #[test]
    fn exclude_newer_names_every_source_without_a_snapshot() {
        // #194: CRAN-only projects get no warning.
        let mut manifest = uvr_core::manifest::Manifest::new("t", None);
        manifest.add_dep("glue".into(), DependencySpec::Version("*".into()), false);
        assert_eq!(live_sources_note(&manifest), None);

        manifest.add_dep(
            "DESeq2".into(),
            DependencySpec::Detailed(uvr_core::manifest::DetailedDep {
                bioc: Some(true),
                ..Default::default()
            }),
            false,
        );
        manifest.add_dep("root".into(), git_dep("owner/root", None, None), true);
        manifest.sources.push(uvr_core::manifest::PackageSource {
            name: "internal".into(),
            url: "https://repo.example".into(),
        });
        assert_eq!(
            live_sources_note(&manifest).as_deref(),
            Some("Bioconductor packages, packages from repository 'internal', git dependencies")
        );
    }

    #[test]
    fn existing_provider_classification_is_unchanged() {
        assert_eq!(classify_git("tidyverse/ggplot2"), GitKind::GitHub);
        assert_eq!(
            classify_git("forgejo::codefloe.com/pat-s/mypkg"),
            GitKind::Forgejo
        );
        assert_eq!(
            classify_git("gitlab::gitlab.com/my-group/mypkg"),
            GitKind::Gitlab
        );
        assert_eq!(
            classify_git("git::https://git.corp.example/team/repo.git"),
            GitKind::Git
        );
        // A GitHub repository named like a prefix is still GitHub.
        assert_eq!(classify_git("git/git"), GitKind::GitHub);
    }

    // ── lock --upgrade-package (#196) ──

    const OLD_INDEX: &str = "Package: jsonlite\nVersion: 1.8.0\n\n\
        Package: shiny\nVersion: 1.0.0\nImports: rlang\n\n\
        Package: rlang\nVersion: 1.0.0\n";
    const NEW_INDEX: &str = "Package: jsonlite\nVersion: 1.9.0\n\n\
        Package: shiny\nVersion: 1.1.0\nImports: rlang\n\n\
        Package: rlang\nVersion: 1.1.0\n";

    /// Stand-in for `resolve_only_upgraded`: the same resolver, fed a
    /// fixture PACKAGES index instead of a live CRAN fetch.
    fn resolve_fixture(
        project: &Project,
        index: &str,
        pins: HashMap<String, PackageInfo>,
    ) -> Result<Lockfile> {
        let registry = CranRegistry::for_test(
            uvr_core::registry::cran::parse_packages_gz(index)?,
            "https://fixture.invalid/src/contrib".into(),
        );
        Ok(Resolver::new(&registry).resolve(&project.manifest, None, None, pins)?)
    }

    /// A project depending on jsonlite and shiny (rlang only transitively),
    /// locked against `OLD_INDEX`, with jsonlite 1.8.0 in its library.
    fn locked_project() -> (tempfile::TempDir, Project) {
        let dir = tempfile::TempDir::new().unwrap();
        let mut manifest = uvr_core::manifest::Manifest::new("t", None);
        for name in ["jsonlite", "shiny"] {
            manifest.add_dep(name.into(), DependencySpec::Version("*".into()), false);
        }
        manifest.write(&dir.path().join("uvr.toml")).unwrap();
        let project = Project::find(dir.path()).unwrap();
        let lock = resolve_fixture(&project, OLD_INDEX, HashMap::new()).unwrap();
        project.save_lockfile(&lock).unwrap();
        let installed = project.dot_uvr_dir().join("library").join("jsonlite");
        std::fs::create_dir_all(&installed).unwrap();
        std::fs::write(installed.join("DESCRIPTION"), "Version: 1.8.0\n").unwrap();
        (dir, project)
    }

    async fn upgrade(project: &Project, target: &str, index: &str) -> Result<bool> {
        upgrade_packages_in_lock(project, &[target.to_string()], |pins| {
            std::future::ready(resolve_fixture(project, index, pins))
        })
        .await
    }

    #[tokio::test]
    async fn upgrade_package_moves_only_the_named_package_and_installs_nothing() {
        let (_dir, project) = locked_project();
        assert!(upgrade(&project, "jsonlite", NEW_INDEX).await.unwrap());

        let lock = project.load_lockfile().unwrap().unwrap();
        let version = |name| lock.get_package(name).unwrap().version.clone();
        assert_eq!(version("jsonlite"), "1.9.0");
        assert_eq!(version("shiny"), "1.0.0", "direct dep must be held");
        assert_eq!(version("rlang"), "1.0.0", "transitive dep must be held");

        let library = project.dot_uvr_dir().join("library");
        let entries: Vec<_> = std::fs::read_dir(&library)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries, ["jsonlite"]);
        assert_eq!(
            std::fs::read_to_string(library.join("jsonlite").join("DESCRIPTION")).unwrap(),
            "Version: 1.8.0\n",
            "the library must not be touched"
        );
    }

    #[tokio::test]
    async fn upgrade_package_conflict_errors_and_leaves_the_lock_unchanged() {
        let (_dir, project) = locked_project();
        let before = std::fs::read(project.lock_path()).unwrap();
        // The new shiny needs a newer rlang than the held-back one.
        let index = NEW_INDEX.replace("Imports: rlang", "Imports: rlang (>= 1.1.0)");
        let err = upgrade(&project, "shiny", &index).await.unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("Version conflict for package 'rlang'"),
            "{msg}"
        );
        assert!(msg.contains("uvr.lock is unchanged"), "{msg}");
        assert_eq!(std::fs::read(project.lock_path()).unwrap(), before);
    }

    #[tokio::test]
    async fn repeated_upgrade_package_is_a_byte_identical_no_op() {
        let (_dir, project) = locked_project();
        assert!(upgrade(&project, "jsonlite", NEW_INDEX).await.unwrap());
        let before = std::fs::read(project.lock_path()).unwrap();
        assert!(!upgrade(&project, "jsonlite", NEW_INDEX).await.unwrap());
        assert_eq!(std::fs::read(project.lock_path()).unwrap(), before);
    }

    #[tokio::test]
    async fn upgrade_package_rejects_non_manifest_names_and_a_missing_lock() {
        let (_dir, project) = locked_project();
        let before = std::fs::read(project.lock_path()).unwrap();
        // Unknown, and transitive-only: `uvr update <pkg>` rejects both too.
        for name in ["nosuchpkg", "rlang"] {
            let err = upgrade(&project, name, NEW_INDEX).await.unwrap_err();
            assert!(
                err.to_string()
                    .contains(&format!("'{name}' is not in the manifest")),
                "{err}"
            );
        }
        assert_eq!(std::fs::read(project.lock_path()).unwrap(), before);

        std::fs::remove_file(project.lock_path()).unwrap();
        let err = upgrade(&project, "jsonlite", NEW_INDEX).await.unwrap_err();
        assert!(err.to_string().contains("No uvr.lock"), "{err}");
        assert!(!project.lock_path().exists());
    }

    #[tokio::test]
    async fn targeted_upgrade_keeps_four_part_versions_of_untouched_packages() {
        // Regression test for #342: `uvr lock -P <other>` must not double-normalize
        // already-locked 4-part versions (`1.18.6-4.1` → `1.18.6-4.4.1`).
        let index_v1 = "Package: target\nVersion: 1.0.0\n\n\
            Package: data.table\nVersion: 1.18.6.1\n\n\
            Package: traits.build\nVersion: 2.2.0.9000\n\n\
            Package: urltools\nVersion: 1.7.3.1\n";
        let index_v2 = "Package: target\nVersion: 2.0.0\n\n\
            Package: data.table\nVersion: 1.18.6.1\n\n\
            Package: traits.build\nVersion: 2.2.0.9000\n\n\
            Package: urltools\nVersion: 1.7.3.1\n";

        let dir = tempfile::TempDir::new().unwrap();
        let mut manifest = uvr_core::manifest::Manifest::new("t", None);
        for name in ["target", "data.table", "traits.build", "urltools"] {
            manifest.add_dep(name.into(), DependencySpec::Version("*".into()), false);
        }
        manifest.write(&dir.path().join("uvr.toml")).unwrap();
        let project = Project::find(dir.path()).unwrap();
        let mut initial = resolve_fixture(&project, index_v1, HashMap::new()).unwrap();
        // Simulate a Git-sourced 4-part package whose lock entry has no raw_version.
        initial
            .packages
            .iter_mut()
            .find(|p| p.name == "traits.build")
            .unwrap()
            .raw_version = None;
        project.save_lockfile(&initial).unwrap();

        assert!(upgrade(&project, "target", index_v2).await.unwrap());
        let lock = project.load_lockfile().unwrap().unwrap();
        assert_eq!(lock.get_package("target").unwrap().version, "2.0.0");
        assert_eq!(
            lock.get_package("data.table").unwrap().version,
            "1.18.6-4.1"
        );
        assert_eq!(
            lock.get_package("traits.build").unwrap().version,
            "2.2.0-4.9000"
        );
        assert_eq!(lock.get_package("urltools").unwrap().version, "1.7.3-4.1");

        // A second targeted run must be a no-op, not insert another `4.`.
        assert!(!upgrade(&project, "target", index_v2).await.unwrap());
        let after = project.load_lockfile().unwrap().unwrap();
        assert_eq!(after, lock);
    }
}
