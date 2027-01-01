use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};

use uvr_core::installer::binary_install::{
    inspect_tarball, install_binary_package, patch_installed_so_files, TarballMeta,
};
use uvr_core::installer::download::{DownloadSpec, Downloader};
use uvr_core::installer::install_marker;
use uvr_core::installer::nested_source::{self, NestedProvenance};
use uvr_core::installer::package_cache;
use uvr_core::installer::r_cmd_install::RCmdInstall;
use uvr_core::lockfile::{LockedPackage, Lockfile};
use uvr_core::project::Project;
use uvr_core::r_version::detector::{find_r_binary, query_r_version};
use uvr_core::r_version::downloader::Platform;
use uvr_core::registry::p3m::P3MBinaryIndex;
use uvr_core::resolver::topological_install_order;

use crate::ide::Ide;
use crate::ui;
use crate::ui::palette;

/// Per-package install plan resolved at sync time.
///
/// `is_binary` marks a binary URL; `classify_download` makes the final
/// `install_binary_package` vs. `R CMD INSTALL` call once the bytes are on
/// disk, since a binary URL can serve source (#225). `fallback_url` is
/// consulted by the downloader when the primary URL fails — typically the
/// binary URL falls back to the source URL recorded in the lockfile.
struct PkgPlan<'a> {
    pkg: &'a LockedPackage,
    url: String,
    fallback_url: Option<String>,
    is_binary: bool,
}

/// Read `SystemRequirements` out of the tarball just downloaded for `name`,
/// if one was downloaded at all.
///
/// Packages served from the package cache have no tarball in this run and
/// yield `None` — they are installed without compiling, so a build-time
/// system library can't be what's missing for them.
#[cfg(target_os = "linux")]
fn tarball_sysreqs(
    name: &str,
    plans: &[PkgPlan<'_>],
    results: &[uvr_core::installer::download::DownloadResult],
) -> Option<String> {
    let idx = plans.iter().position(|p| p.pkg.name == name)?;
    let path = &results.get(idx)?.path;
    uvr_core::installer::binary_install::detect_sysreqs_from_tarball(path, name)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InstallKind {
    /// Pre-built binary tarball with host-matching `Built:`. Fast-path extract.
    Binary,
    /// Pure-R package (`NeedsCompilation: no`). No compile, but R must do the
    /// lazyload / install hooks, so we still use `R CMD INSTALL`.
    PureR,
    /// Real source build (NeedsCompilation absent or "yes" with no matching Built:).
    Source,
}

fn is_repository_archive(pkg: &LockedPackage) -> bool {
    pkg.subdirectory.is_some()
        || matches!(
            pkg.source,
            uvr_core::lockfile::PackageSource::GitHub
                | uvr_core::lockfile::PackageSource::Forgejo { .. }
                | uvr_core::lockfile::PackageSource::Gitlab { .. }
                | uvr_core::lockfile::PackageSource::Git { .. }
        )
}

fn install_kind_from_metadata(
    pkg: &LockedPackage,
    used_binary: bool,
    meta: Option<uvr_core::installer::binary_install::TarballMeta>,
    host: &uvr_core::r_version::downloader::HostTriple,
    r_minor: &str,
) -> InstallKind {
    // A repository's DESCRIPTION may contain Built metadata copied from an
    // installed package. It still needs R CMD INSTALL from the pinned source.
    if is_repository_archive(pkg) || is_local(pkg) {
        return InstallKind::Source;
    }
    classify_download(used_binary, meta.as_ref(), host, r_minor)
}

/// Pure function: decide how to install one downloaded archive from its
/// inspected DESCRIPTION (`None` when none could be read) and whether it came
/// from a binary URL.
///
/// A binary URL is trusted unless DESCRIPTION has no `Built:` field at all.
/// That is proof of a source tarball: P3M's Linux repos serve source at the
/// binary URL for any package version not built for that repo yet (#225).
/// Every other binary-URL case stays `Binary` on purpose — Windows zips
/// (`None`), a `Built:` for another host, an unreadable DESCRIPTION — and
/// `verify_built_package` still guards a truncated archive.
fn classify_download(
    used_binary: bool,
    meta: Option<&TarballMeta>,
    host: &uvr_core::r_version::downloader::HostTriple,
    r_minor: &str,
) -> InstallKind {
    match meta {
        Some(m) if m.has_built_field || m.built.is_some() => {
            let host_matches = m
                .built
                .as_ref()
                .is_some_and(|b| b.matches_host(host, r_minor));
            if used_binary || host_matches {
                InstallKind::Binary
            } else if m.pure_r {
                InstallKind::PureR
            } else {
                InstallKind::Source
            }
        }
        Some(m) if m.pure_r => InstallKind::PureR,
        Some(_) => InstallKind::Source,
        None if used_binary => InstallKind::Binary,
        None => InstallKind::Source,
    }
}

/// Pure function: compute the install plan for one locked package given
/// the available binary sources and the host. No I/O.
///
/// Precedence:
/// 1. Try each `custom_binary` registry in declaration order. First hit wins.
/// 2. Try `p3m` if provided (callers pass `None` to suppress P3M).
/// 3. Fall back to the source URL from the lockfile entry.
///
/// When a binary source is selected, the lockfile's source URL becomes the
/// `fallback_url` so a 404 on the binary tarball gracefully falls back to
/// `R CMD INSTALL`.
fn select_pkg_plan<'a>(
    p: &'a LockedPackage,
    custom_binary: &[&uvr_core::registry::cran::CranRegistry],
    p3m: Option<&uvr_core::registry::p3m::P3MBinaryIndex>,
    host: &uvr_core::r_version::downloader::HostTriple,
    r_minor: &str,
    bioc_release: Option<&str>,
) -> PkgPlan<'a> {
    let source_url_str = source_url(p, bioc_release);

    // A Git repository's pinned commit, a URL tarball and a path package
    // cannot be substituted with a registry binary just because the package
    // name and version happen to match.
    if is_repository_archive(p) || p.source == uvr_core::lockfile::PackageSource::Url || is_local(p)
    {
        return PkgPlan {
            pkg: p,
            url: source_url_str,
            fallback_url: None,
            is_binary: false,
        };
    }

    for src in custom_binary {
        if let Some(url) = src.binary_url_for(&p.name, &p.version, host, r_minor) {
            return PkgPlan {
                pkg: p,
                url,
                fallback_url: Some(source_url_str),
                is_binary: true,
            };
        }
    }

    if let Some(p3m) = p3m {
        if let Some(url) = p3m.binary_url(&p.name, &p.version) {
            return PkgPlan {
                pkg: p,
                url: url.to_string(),
                fallback_url: Some(source_url_str),
                is_binary: true,
            };
        }
    }

    PkgPlan {
        pkg: p,
        url: source_url_str,
        fallback_url: None,
        is_binary: false,
    }
}

/// Re-fetch each `[[sources]]` registry. Each is a `CranRegistry` against
/// the source's `url` (HTTP-cached via ETag/Last-Modified). Network failures
/// without a cache mark that source non-binary-capable; failures with a cache
/// use the cached PACKAGES.gz.
///
/// `user_agent` is forwarded on each PACKAGES.gz request so hosts like
/// cran.rpkgs.com can route to the correct binary flavour based on the UA.
async fn fetch_custom_registries(
    client: &reqwest::Client,
    sources: &[uvr_core::manifest::PackageSource],
    user_agent: Option<&str>,
) -> Vec<uvr_core::registry::cran::CranRegistry> {
    let mut out = Vec::new();
    for src in sources {
        match uvr_core::registry::cran::CranRegistry::fetch_custom(
            client, &src.name, &src.url, /* force_refresh */ false, user_agent,
        )
        .await
        {
            Ok(reg) => out.push(reg),
            Err(e) => {
                tracing::warn!(
                    "Failed to fetch custom source '{}' ({}): {e}; treating as non-binary-capable",
                    src.name,
                    uvr_core::auth::redact_url(&src.url),
                );
            }
        }
    }
    out
}

pub async fn run(
    frozen: bool,
    no_dev: bool,
    jobs: usize,
    library: Option<PathBuf>,
    timeout: Option<Duration>,
    ide: Ide,
    prune_all: bool,
) -> Result<()> {
    let project = Project::find_cwd().context("Not inside a uvr project")?;
    // CLI --library takes precedence, then UVR_LIBRARY env var.
    let library = library.or_else(uvr_core::env_vars::library);
    run_inner(
        &project,
        frozen,
        no_dev,
        jobs,
        library.as_deref(),
        timeout,
        ide,
        prune_all,
    )
    .await
}

/// Local (path) packages whose directory no longer matches uvr.lock: a new
/// DESCRIPTION version, or a dependency the lock does not hold. The lock is a
/// snapshot of a directory the user keeps editing, and installing an edited
/// package against the old resolution fails on its first new import.
///
/// A dependency the active R ships (a recommended package such as Matrix) is
/// left out of the lock on purpose, so it does not count as new; R is only
/// asked for that list when some dependency is missing from the lock.
fn changed_local_packages(
    project: &Project,
    lockfile: &Lockfile,
    r_binary: Option<&std::path::Path>,
) -> Vec<String> {
    let locked: std::collections::HashSet<&str> =
        lockfile.packages.iter().map(|p| p.name.as_str()).collect();
    let mut r_ships: Option<Vec<String>> = None;
    let mut changed = Vec::new();
    for pkg in &lockfile.packages {
        let uvr_core::lockfile::PackageSource::Local { path } = &pkg.source else {
            continue;
        };
        // An unreadable directory is the install's to report.
        let Ok((info, _, _)) =
            uvr_core::registry::local::resolve_local_package(&project.root, path)
        else {
            continue;
        };
        let mut new_deps = info.requires.iter().filter(|d| {
            !uvr_core::resolver::is_base_package(&d.name) && !locked.contains(d.name.as_str())
        });
        let has_new_dep = new_deps.any(|d| {
            let ships = r_ships.get_or_insert_with(|| {
                r_binary
                    .and_then(uvr_core::r_version::detector::query_r_base_packages)
                    .unwrap_or_default()
            });
            !ships.iter().any(|b| b == &d.name)
        });
        if has_new_dep || info.version.to_string() != pkg.version {
            changed.push(pkg.name.clone());
        }
    }
    changed
}

/// Install all packages from the existing lockfile.
///
/// Does NOT re-resolve — the lockfile is the source of truth.
/// Use `uvr lock` or `uvr add` to update the lockfile.
///
/// With `frozen = true` (CI mode): first verify that the lockfile is consistent
/// with the current manifest. If the manifest has diverged, exit with an error
/// rather than silently installing a stale environment.
///
/// `prune_all` (`--prune-all`) also removes unlocked packages uvr did not
/// install (#255).
#[allow(clippy::too_many_arguments)]
pub async fn run_inner(
    project: &Project,
    frozen: bool,
    no_dev: bool,
    jobs: usize,
    library_override: Option<&std::path::Path>,
    timeout: Option<Duration>,
    ide: Ide,
    prune_all: bool,
) -> Result<()> {
    let lockfile = project
        .load_lockfile()
        .context("Failed to read uvr.lock")?
        .ok_or_else(|| anyhow::anyhow!("No lockfile found. Run `uvr lock` to generate one."))?;
    validate_lock_identity(&lockfile)?;

    if frozen {
        // Before the validation, so the warning shows even when that fails.
        if let Some(warning) = local_packages_warning(&lockfile) {
            ui::warn(warning);
        }
        validate_frozen_lock(project, &lockfile)?;
    }

    if let Some(lib) = library_override {
        std::fs::create_dir_all(lib)
            .with_context(|| format!("Failed to create library dir: {}", lib.display()))?;
    } else {
        project
            .ensure_library_dir()
            .context("Failed to create .uvr/library/")?;
    }

    // Ensure the project plumbing is present. Bare projects (`uvr init
    // --bare`) stay bare: their library is reached through `uvr run`, so
    // a later sync must not re-add the scaffolding it opted out of.
    // `--unattended` / `UVR_UNATTENDED=1` likewise writes nothing here.
    // This runs after the `--frozen` validation above: a frozen sync that
    // bails on a stale lockfile must not write any scaffolding.
    if !project.manifest.project.bare && !uvr_core::env_vars::unattended() {
        // Ensure .Rprofile exists so any R session started from the project
        // root links the uvr library.
        crate::commands::init::ensure_rprofile(&project.root)
            .context("Failed to write .Rprofile")?;

        // Write .vscode/settings.json only when targeting Positron.
        if ide.is_positron() {
            crate::commands::init::ensure_positron_settings(
                &project.root,
                project.manifest.project.r_version.as_deref(),
            )
            .context("Failed to write Positron settings")?;
        }

        // Add uvr entries to .Rbuildignore only when DESCRIPTION has `Package:`
        // (real R package source tree). DESCRIPTION may have been created after
        // `uvr init`, so we check on every sync.
        if crate::commands::init::is_r_package_dir(&project.root) {
            let _ = crate::commands::init::write_rbuildignore(&project.root);
        }
    }

    // #85: a lockfile resolved for a different R minor must be re-resolved,
    // not installed as-is — package URLs (P3M binaries) and the Bioconductor
    // release are per-R-minor, so installing the old resolution under the new
    // R produces wrong artifacts. Worse, uvr.lock never learned the new R, so
    // every subsequent sync saw the same mismatch and wiped the library again
    // (B-Nilson's wipe-loop). Re-resolve once, write the lockfile, and let the
    // sentinel logic below decide the (now one-time) wipe. Skipped under
    // --frozen, which has already bailed on any out-of-date lockfile above.
    // Resolve R binary + version once for the whole sync (spawning R is
    // ~250ms): the #85 re-resolve check and install_from_lockfile share this
    // single detection, which also removes the window where two independent
    // detections could disagree (e.g. a concurrent `uvr r use`).
    let r_constraint = project.manifest.project.r_version.as_deref();
    let r_info: Option<(std::path::PathBuf, String)> = find_r_binary(r_constraint)
        .ok()
        .and_then(|bin| query_r_version(&bin).map(|ver| (bin, ver)));

    let lockfile = if !frozen {
        match &r_info {
            Some((_, cur))
                if looks_like_version(&lockfile.r.version)
                    && r_minor(cur) != r_minor(&lockfile.r.version) =>
            {
                let from = r_minor(&lockfile.r.version);
                let to = r_minor(cur);
                ui::warn(format!(
                    "uvr.lock was resolved for R {} but the active R is {} — re-resolving \
                     the lockfile for R {}. If this switch is unintended, pin the old \
                     version with `uvr r pin {from}` and re-run `uvr sync`.",
                    palette::dim(&from),
                    palette::info(&to),
                    palette::info(&to),
                ));
                crate::commands::lock::resolve_and_lock(project, false)
                    .await
                    .context("Failed to re-resolve uvr.lock for the new R version")?
            }
            _ => {
                let r_bin = r_info.as_ref().map(|(bin, _)| bin.as_path());
                let changed = changed_local_packages(project, &lockfile, r_bin);
                if changed.is_empty() {
                    lockfile
                } else {
                    ui::info(format!(
                        "Local package {} changed since uvr.lock was written; re-resolving",
                        changed.join(", ")
                    ));
                    crate::commands::lock::resolve_and_lock(project, false)
                        .await
                        .context("Failed to re-resolve uvr.lock for a changed local package")?
                }
            }
        }
    } else {
        lockfile
    };

    // When --no-dev is set, filter out dev-only packages before installing.
    let lockfile = if no_dev {
        let mut filtered = lockfile.clone();
        let before = filtered.packages.len();
        filtered.packages.retain(|p| !p.dev);
        let skipped = before - filtered.packages.len();
        if skipped > 0 {
            ui::bullet_dim(format!("Skipping {skipped} dev-only package(s)"));
        }
        filtered
    } else {
        lockfile
    };

    install_from_lockfile_with_r(
        project,
        &lockfile,
        jobs,
        library_override,
        timeout,
        r_info,
        // Only `uvr sync` prunes: it is the command the `uvr remove` hint
        // names, and the one whose contract is "make the library match".
        if prune_all {
            Prune::All
        } else {
            Prune::UvrInstalled
        },
    )
    .await
}

/// Download and install any packages in `lockfile` not yet present in the project library.
///
/// Prefers pre-built binary packages from Posit Package Manager (P3M) — no compilation
/// or system library dependencies required. Falls back to CRAN source + `R CMD INSTALL`
/// for packages that don't have a binary available.
///
/// If the currently active R version differs from the one in the lockfile (major.minor),
/// the project library is wiped and all packages are reinstalled from scratch to avoid
/// ABI incompatibilities.
///
/// Purely additive: never removes packages from the library (that is
/// `uvr sync`'s job — see [`prune_unused_packages`]), so `add`/`import`/
/// `update`/`run` cannot delete anything a user placed there manually.
pub async fn install_from_lockfile(
    project: &Project,
    lockfile: &Lockfile,
    jobs: usize,
    library_override: Option<&std::path::Path>,
    timeout: Option<Duration>,
) -> Result<()> {
    // Resolve R binary + version once (spawning R is ~250ms, so avoid repeating).
    let r_constraint = project.manifest.project.r_version.as_deref();
    let r_info: Option<(PathBuf, String)> = find_r_binary(r_constraint)
        .ok()
        .and_then(|bin| query_r_version(&bin).map(|ver| (bin, ver)));
    install_from_lockfile_with_r(
        project,
        lockfile,
        jobs,
        library_override,
        timeout,
        r_info,
        Prune::Off,
    )
    .await
}

/// Which unlocked packages a successful install removes from the library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Prune {
    /// `add`/`import`/`update`/`run`: purely additive.
    Off,
    /// `uvr sync`: only packages uvr installed (#255). Anything else in the
    /// library was put there by the user or another tool.
    UvrInstalled,
    /// `uvr sync --prune-all`: every package directory.
    All,
}

/// The library to install into, created if it is missing.
///
/// `uvr sync` creates it before it gets here, but `add`, `import` and
/// `update` do not, and `.uvr/` is gitignored, so in a fresh clone the
/// library does not exist yet. `R CMD INSTALL` then fails with "cannot cd to
/// directory" and a binary install cannot create its staging directory.
fn prepare_library(
    project: &Project,
    library_override: Option<&std::path::Path>,
) -> Result<PathBuf> {
    match library_override {
        Some(lib) => {
            std::fs::create_dir_all(lib)
                .with_context(|| format!("Failed to create library dir: {}", lib.display()))?;
            Ok(lib.to_path_buf())
        }
        None => {
            project
                .ensure_library_dir()
                .context("Failed to create .uvr/library/")?;
            Ok(project.library_path())
        }
    }
}

/// [`install_from_lockfile`] with the R detection already done — `uvr sync`
/// resolves R once and shares it between the #85 re-resolve check and the
/// install, so the two can never observe different Rs. `prune` opts in to
/// removing unused packages after a successful install (sync only).
#[allow(clippy::too_many_arguments)]
async fn install_from_lockfile_with_r(
    project: &Project,
    lockfile: &Lockfile,
    jobs: usize,
    library_override: Option<&std::path::Path>,
    timeout: Option<Duration>,
    r_info: Option<(PathBuf, String)>,
    prune: Prune,
) -> Result<()> {
    validate_lock_identity(lockfile)?;

    let library = prepare_library(project, library_override)?;

    // Self-heal R installs made before the OpenMP shim existed: without it,
    // every P3M binary package built with -fopenmp (Rtsne, dotCall64, mgcv,
    // ...) fails to load with "symbol not found in flat namespace". Runs
    // before the up-to-date early return below, because a fully-installed
    // library is exactly the case where the packages are present but won't
    // load. Only uvr-managed installs are edited — a system/CRAN R is not
    // ours to write into. It needs the shim just the same (#261: CRAN's R
    // does *not* link libomp), and gets it per invocation instead, via the
    // `R_PROFILE` that `REnv::vars()` and `R CMD INSTALL` set.
    if let Some((ref r_bin, _)) = r_info {
        if let Some(r_home) = uvr_core::r_version::openmp::r_home_from_binary(r_bin) {
            let managed = uvr_core::env_vars::r_install_dir()
                .map(|d| r_home.starts_with(d))
                .unwrap_or(false);
            if managed {
                match uvr_core::r_version::openmp::ensure_openmp_shim(r_home) {
                    Ok(true) => ui::bullet_dim(
                        "Enabled the bundled OpenMP runtime for this R (needed by Rtsne, mgcv, \
                         and other packages built with OpenMP)."
                            .to_string(),
                    ),
                    Ok(false) => {}
                    Err(e) => tracing::warn!("Could not configure the OpenMP runtime: {e}"),
                }
            }
        }
    }

    // Detect R version mismatch in two places:
    //   (a) lockfile R minor vs current R → user retargeted lockfile but library is stale.
    //   (b) library sentinel R minor vs current R → user upgraded R out from under the library
    //       even though the lockfile already reflects the new R (issue #66).
    // (b) is the load-bearing check on its own; (a) stays for the case where there is no
    // sentinel yet (older libraries, fresh checkouts that ran `uvr lock` before `uvr sync`).
    if let Some((_, ref current_r)) = r_info {
        let current_minor = r_minor(current_r);
        let locked_minor = r_minor(&lockfile.r.version);
        let sentinel_minor = read_library_r_sentinel(&library);
        let calling_minor_opt = calling_r_minor();

        // The sentinel records what the library actually contains, so when it
        // exists it is authoritative and the lockfile check is skipped: a
        // stale lockfile R (now re-resolved upstream in run_inner, #85) must
        // not re-trigger a wipe of a library the sentinel says already
        // matches the current R — that was B-Nilson's every-sync wipe-loop.
        let lockfile_mismatch = sentinel_minor.is_none()
            && looks_like_version(&lockfile.r.version)
            && current_minor != locked_minor;
        let sentinel_mismatch = sentinel_minor.as_ref().is_some_and(|m| m != &current_minor);
        let wipe_needed = lockfile_mismatch || sentinel_mismatch;
        let calling_mismatch = calling_minor_opt
            .as_ref()
            .is_some_and(|c| c != &current_minor);

        // Two destructive risks to surface:
        //   - sentinel/lockfile mismatch → about to wipe the project library
        //   - calling R minor != install target → rebuilt library would not
        //     load in the calling R session (#70).
        // Pre-#85, the calling-R bail fired before the wipe-confirm prompt,
        // making the prompt unreachable in the most common pinned-R-mismatch
        // case (post-bundle review). Combine both signals into a single
        // message + confirm path so the user sees one clear story.
        if wipe_needed && calling_mismatch {
            let from = sentinel_minor.clone().unwrap_or(locked_minor.clone());
            let calling = calling_minor_opt.as_deref().unwrap_or("?");
            ui::warn(format!(
                "R version changed ({} {} {}) — about to wipe project library and reinstall, \
                 but uvr is running inside R {calling} so the rebuilt library would NOT load in this session",
                palette::dim(&from),
                palette::dim(ui::glyph::arrow()),
                palette::info(&current_minor),
            ));
            if !confirm_library_wipe(&library)? {
                anyhow::bail!(
                    "Aborted: not wiping project library. Restart R against the install target \
                     (e.g. point your IDE at ~/.uvr/r-versions/{current_r}/bin/R) and re-run \
                     `uvr sync`, or update the pin so it matches this {calling} session."
                );
            }
            // User explicitly accepted — proceed with wipe + reinstall, but
            // bail with the calling-R explanation before installing into a
            // mismatched session (the rebuilt library still won't load here).
            anyhow::bail!(
                "Refusing to install: uvr is running inside R {calling} but the lockfile resolves \
                 to R {target}. Restart R against {target} (e.g. point your IDE at \
                 ~/.uvr/r-versions/{target_full}/bin/R), or update the pin to match this session, \
                 then re-run `uvr sync`. (Project library left intact — accepted wipe will run \
                 on the next sync from the matching R.)",
                calling = calling,
                target = current_minor,
                target_full = current_r,
            );
        } else if wipe_needed {
            let from = sentinel_minor.unwrap_or(locked_minor);
            ui::warn(format!(
                "R version changed ({} {} {}) — about to wipe project library and reinstall",
                palette::dim(&from),
                palette::dim(ui::glyph::arrow()),
                palette::info(&current_minor),
            ));
            if !confirm_library_wipe(&library)? {
                anyhow::bail!(
                    "Aborted: not wiping project library. \
                     If the R version detection is wrong, point uvr at the right R \
                     (e.g. `uvr r pin {current_minor}` if your active R is {current_minor}.x) \
                     and re-run `uvr sync`."
                );
            }
            if library.exists() {
                std::fs::remove_dir_all(&library).context("Failed to wipe project library")?;
            }
            std::fs::create_dir_all(&library).context("Failed to recreate library directory")?;
        } else if calling_mismatch {
            // #70 guard — pure-bail path when no wipe is needed (library is
            // empty or sentinel matches current_minor). The bail is correct:
            // installing new packages under R `current` would still produce
            // artefacts unloadable in the calling `calling` session.
            let calling = calling_minor_opt.as_deref().unwrap_or("?");
            anyhow::bail!(
                "Refusing to install: uvr is running inside R {calling} but the project pin/lockfile \
                 resolves to R {target}. Packages built for R {target} would not load in this {calling} \
                 session. Restart R against {target} (e.g. point your IDE at \
                 ~/.uvr/r-versions/{target_full}/bin/R), or update the pin to match this session, \
                 then re-run `uvr sync`.",
                calling = calling,
                target = current_minor,
                target_full = current_r,
            );
        }
    }

    let start = ui::now();

    // `uvr remove` promises "run `uvr sync` to remove unused packages from
    // the library" — but pruning is a destructive act, so it is doubly
    // gated: only `uvr sync` opts in (`prune`; add/import/update/run stay
    // purely additive), and only for the project's own `.uvr/library/`
    // (`library_override` covers both `--library` and `UVR_LIBRARY`, which
    // may point at shared or system libraries that hold packages other
    // projects depend on). Deferred until after a successful install so a
    // failed sync remains a no-op on the library.
    let do_prune = prune != Prune::Off && library_override.is_none();
    let prune_all = prune == Prune::All;

    let all_ordered = topological_install_order(&lockfile.packages)
        .context("Failed to determine install order")?;
    let (installed, to_install): (Vec<&LockedPackage>, Vec<&LockedPackage>) = all_ordered
        .into_iter()
        .partition(|p| is_installed(p, &library));

    // With `--install-system-deps`, locked packages already in the library
    // get their system dependencies checked too. A library volume shared
    // between containers carries the R packages but not the system
    // libraries they load, so skipping them leaves e.g. units without
    // libudunits2 in a fresh container. Off without the flag: reporting
    // missing libraries for packages nobody is installing would be noise.
    #[cfg(target_os = "linux")]
    let check_present = sysreqs_install_enabled();
    #[cfg(target_os = "linux")]
    let mut present: Vec<&LockedPackage> = if check_present { installed } else { Vec::new() };
    #[cfg(not(target_os = "linux"))]
    let _ = installed;

    // Install the uvr R companion package if not already present.
    // Skip the (expensive) R version check when all packages are up to date
    // and the companion is already installed. Opted out via `--no-companion`
    // / `--unattended` / `UVR_NO_COMPANION=1` / `UVR_UNATTENDED=1`, and
    // never installed in a bare project.
    let companion_wanted = !uvr_core::env_vars::no_companion() && !project.manifest.project.bare;
    let companion_installed = library.join("uvr").join("DESCRIPTION").exists();
    if companion_wanted && (!companion_installed || !to_install.is_empty()) {
        if let Some((ref r_bin, ref current_r)) = r_info {
            ensure_companion_package(&library, current_r, r_bin);
        }
    }

    if to_install.is_empty() {
        #[cfg(target_os = "linux")]
        {
            let mut queries = present_sysreq_queries(&present, &library);
            // The project's own requirements still need checking when every
            // package is installed: a package built from this checkout fails
            // at configure without them. Only with the install flag, like the
            // quiet up-to-date path otherwise.
            queries.extend(project_sysreq_query(project).filter(|_| sysreqs_install_enabled()));
            if !queries.is_empty() {
                let client = crate::commands::util::build_client()?;
                let r_bin_dir = r_info.as_ref().and_then(|(bin, _)| bin.parent());
                check_system_requirements(&client, &queries, r_bin_dir).await?;
            }
        }
        if do_prune {
            prune_unused_packages(&library, lockfile, prune_all);
        }
        if let Some((_, ref current_r)) = r_info {
            write_library_r_sentinel(&library, &r_minor(current_r));
        }
        ui::summary(
            "Everything is up to date",
            format!(
                "{} package(s) in {}",
                lockfile.packages.len(),
                palette::format_duration(start.elapsed())
            ),
        );
        return Ok(());
    }

    // Show what's changing: new installs vs upgrades.
    let mut new_count = 0usize;
    let mut upgrade_count = 0usize;
    for pkg in &to_install {
        match installed_version(&pkg.name, &library) {
            // A path package rebuilt at the version it already has is no upgrade.
            Some(old) if !(is_local(pkg) && version_matches(&old, pkg)) => {
                ui::row_upgrade(&pkg.name, &old, &pkg.version);
                upgrade_count += 1;
            }
            _ => new_count += 1,
        }
    }

    let client = crate::commands::util::build_client()?;

    let cache_dir = uvr_core::env_vars::cache_dir_or_temp();

    // Use the R binary resolved at the top of install_from_lockfile.
    let (r_binary, r_version_str) = r_info
        .as_ref()
        .map(|(b, v)| (b.clone(), v.clone()))
        .ok_or_else(|| {
            anyhow::anyhow!("R not found. Install R or use `uvr r install <version>`")
        })?;

    // For uvr-managed R installs, compute the path to libR.dylib so binary
    // packages extracted from P3M can be patched to reference the managed R's
    // libR instead of the CRAN framework path baked into their `.so` files.
    // (The portable R runtime itself is relocatable and needs no patching.)
    let r_home_opt = r_binary
        .parent()
        .and_then(|p| p.parent())
        .map(|p| p.to_path_buf());
    let managed_versions_dir = uvr_core::env_vars::r_install_dir();
    let r_is_managed = |r_home: &std::path::Path| {
        managed_versions_dir
            .as_ref()
            .map(|d| r_home.starts_with(d))
            .unwrap_or(false)
    };

    let libr_path: Option<std::path::PathBuf> = if let Some(ref r_home) = r_home_opt {
        if r_is_managed(r_home) {
            let libr_name = if cfg!(target_os = "macos") {
                "libR.dylib"
            } else if cfg!(target_os = "windows") {
                "R.dll"
            } else {
                "libR.so"
            };
            Some(r_home.join("lib").join(libr_name))
        } else {
            None
        }
    } else {
        None
    };

    // Retroactively patch already-installed binary packages whose .so files still
    // reference the CRAN framework libR path (installed before patching support was
    // added). macOS only — Windows DLLs use PATH, not install names.
    if cfg!(target_os = "macos") {
        if let Some(ref libr) = libr_path {
            if libr.exists() {
                for pkg in &lockfile.packages {
                    let pkg_dir = library.join(&pkg.name);
                    if pkg_dir.exists() {
                        patch_installed_so_files(&pkg_dir, libr);
                    }
                }
            }
        }
    }

    let r_minor_str = r_minor(&r_version_str);
    let bioc_release = lockfile.r.bioc_version.as_deref();

    // ── Phase 1: check global package cache ──────────────────────────────
    // (see `binary_packages_usable` below for the binary-entry gate)
    // Packages found in the cache are cloned into the library instantly
    // (CoW on APFS, recursive copy elsewhere) — no download or extraction.
    // This runs BEFORE the P3M index fetch so a fully-cached sync skips
    // the ~1s network round-trip entirely.
    //
    // `--ignore-cache` / `UVR_IGNORE_CACHE=1` (#93) forces every package
    // to re-download, useful when troubleshooting a broken cached entry
    // for a single package without wiping the entire cache (which would
    // force every other project to rebuild). The flag suppresses the
    // lookup; the cache is still written to on successful install so
    // future syncs benefit again.
    let mut cache_misses: Vec<&LockedPackage> = Vec::new();
    // The packages themselves, not just a count: `-v` prints them (#205).
    let mut cache_hits: Vec<&LockedPackage> = Vec::new();
    let ignore_cache = cache_lookup_disabled();
    // Whether a cached *binary* entry is usable here at all — see
    // `package_cache::lookup_any`.
    let force_source = source_installs_forced();
    if force_source {
        ui::bullet_dim("Building from source (--no-binary / UVR_NO_BINARY).");
    }
    let binary_flavor: Option<String> = if force_source {
        None
    } else {
        binary_repo_flavor()
    };
    // A cached *binary* is not eligible when the user asked for source
    // builds — serving one would silently defeat the flag.
    let binary_cache_allowed =
        !force_source && (binary_flavor.is_some() || !cfg!(target_os = "linux"));
    if ignore_cache {
        ui::bullet_dim("Ignoring package cache (--ignore-cache / UVR_IGNORE_CACHE).");
    }

    for pkg in &to_install {
        // A path package's content can change without its version, so it is
        // never served from (or stored in) the global package cache.
        if ignore_cache || is_local(pkg) {
            cache_misses.push(pkg);
            continue;
        }
        let nested = NestedProvenance::from_locked(pkg)?;
        let nested_identity = nested.as_ref().map(NestedProvenance::cache_identity);
        if let Some(cached_dir) = package_cache::lookup_any(
            &pkg.name,
            &pkg.version,
            nested_identity.as_deref().or(pkg.checksum.as_deref()),
            &r_minor_str,
            binary_cache_allowed && nested.is_none(),
            libr_path.as_deref(),
            binary_flavor.as_deref(),
        )
        .filter(|dir| nested_source::provenance_matches(dir, nested.as_ref()))
        {
            match package_cache::clone_to_library(&cached_dir, &library, &pkg.name) {
                Ok(()) => {
                    cache_hits.push(pkg);
                    tracing::debug!("Cache hit: {} {}", pkg.name, pkg.version);
                }
                Err(e) => {
                    tracing::debug!(
                        "Package cache clone failed for {}: {e}, will download",
                        pkg.name
                    );
                    cache_misses.push(pkg);
                }
            }
        } else {
            cache_misses.push(pkg);
        }
    }

    // #205: under `-v`, name each package served straight from the package
    // cache. Printed here rather than with the download rows below because
    // an all-cached sync never enters that block at all.
    if tracing::event_enabled!(tracing::Level::DEBUG) {
        for pkg in &cache_hits {
            ui::bullet_dim(format!("{} {} — cached", pkg.name, pkg.version));
        }
    }

    // A cache hit is in the library now, as present as an installed package.
    #[cfg(target_os = "linux")]
    if check_present {
        present.extend(cache_hits.iter().copied());
    }

    // ── Phase 2: download + install remaining packages ────────────────
    // Only fetch P3M binary index if there are packages to download.

    // Linux-specific UA. PPM serves source vs. binary at the same URL, gated
    // by the User-Agent. The index fetch in `P3MBinaryIndex::fetch` sets this
    // UA on its own request; we need to set the same UA on the per-package
    // tarball downloads or PPM serves source for those even though the index
    // told us they were binary (would extract a source tree as if it were a
    // binary package — silent breakage). Built once and attached per-spec
    // below.
    let detected_platform = Platform::detect();

    // Build HostInfo once — used for UA construction and Built: matching.
    let host_info = uvr_core::r_version::downloader::host_info(&r_minor_str);
    let user_agent = uvr_core::r_version::downloader::user_agent(&host_info);
    // For backward compat with downstream code expecting Option<String>:
    let linux_ppm_user_agent: Option<String> = match detected_platform {
        Ok(Platform::LinuxX86_64 | Platform::LinuxArm64) => Some(user_agent.clone()),
        _ => None,
    };

    // Sync-time only: UVR_REPOS env-injected sources are added here so a
    // CI runner can swap binary mirrors at install time without changing
    // uvr.toml or contaminating uvr.lock. Lock-time (lock.rs) only sees
    // uvr.toml's [[sources]], so the lockfile stays reproducible across
    // environments.
    let env_repos = uvr_core::env_vars::repos().unwrap_or_default();
    let combined_sources: Vec<uvr_core::manifest::PackageSource> = env_repos
        .iter()
        .map(|r| uvr_core::manifest::PackageSource {
            name: r.name.clone(),
            url: r.url.clone(),
        })
        .chain(project.manifest.sources.iter().cloned())
        .collect();

    let mut binary_index_available = false;
    let plans: Vec<PkgPlan> = if cache_misses.iter().any(|p| !is_local(p)) {
        // Re-fetch each [[sources]] (HTTP-cached → 304 normally) and partition
        // into binary-capable vs. source-only. A registry is "binary-capable"
        // when at least one of its PACKAGES entries has a Built: line that
        // matches the running host triple + R minor.
        let custom_registries =
            fetch_custom_registries(&client, &combined_sources, Some(user_agent.as_str())).await;
        let custom_binary: Vec<&uvr_core::registry::cran::CranRegistry> = custom_registries
            .iter()
            .filter(|r| r.is_binary_capable(&host_info.triple, &r_minor_str))
            .collect();

        // (C) decision: any binary-capable custom source fully replaces P3M
        // for this sync. P3M is not consulted at all.
        let p3m = if force_source {
            // Nothing to consult: every package takes the source path below.
            None
        } else if custom_binary.is_empty() {
            match detected_platform {
                Ok(platform) => {
                    let slug = if matches!(platform, Platform::LinuxX86_64 | Platform::LinuxArm64) {
                        Some(uvr_core::r_version::downloader::detect_posit_distro_slug())
                    } else {
                        None
                    };
                    Some(
                        P3MBinaryIndex::fetch(
                            &client,
                            &r_minor_str,
                            platform,
                            bioc_release,
                            slug.as_deref(),
                            // A dated lock installs from the same snapshot (#194).
                            lockfile.r.resolved_as_of.as_deref(),
                        )
                        .await,
                    )
                }
                Err(_) => Some(P3MBinaryIndex::empty()),
            }
        } else {
            tracing::info!(
                "Using {} binary-capable custom source(s); P3M suppressed.",
                custom_binary.len()
            );
            // #205: `-v` names them — "1 custom source(s)" is not enough to
            // debug why a package resolved (or didn't) to a binary.
            if tracing::event_enabled!(tracing::Level::DEBUG) {
                for reg in &custom_binary {
                    let (name, base) = reg.name_and_base();
                    ui::bullet_dim(format!("{name} ({})", uvr_core::auth::redact_url(base)));
                }
            }
            None
        };
        binary_index_available =
            !custom_binary.is_empty() || p3m.as_ref().is_some_and(|index| !index.is_empty());

        cache_misses
            .iter()
            .map(|p| {
                select_pkg_plan(
                    p,
                    &custom_binary,
                    p3m.as_ref(),
                    &host_info.triple,
                    &r_minor_str,
                    bioc_release,
                )
            })
            .collect()
    } else {
        // Nothing (or only path packages) to fetch: skip the index round trips.
        cache_misses
            .iter()
            .map(|p| select_pkg_plan(p, &[], None, &host_info.triple, &r_minor_str, bioc_release))
            .collect()
    };

    // Guard against packages with no download URL.
    for plan in &plans {
        if plan.url.is_empty() {
            anyhow::bail!(
                "Package '{}' has no download URL. Re-run `uvr lock` to regenerate the lockfile.",
                plan.pkg.name
            );
        }
        // Sync does not re-resolve, so a lock taken to another machine (or a
        // moved directory) must fail here, before anything is downloaded.
        if let uvr_core::lockfile::PackageSource::Local { path } = &plan.pkg.source {
            uvr_core::registry::local::resolve_local_package(&project.root, path)
                .with_context(|| format!("Cannot install path package '{}'", plan.pkg.name))?;
        }
    }

    let mut runtime_binary = 0usize;
    let mut runtime_source = 0usize;

    if !plans.is_empty() {
        // GitHub/GitLab/Forgejo tarballs of private repositories need the
        // host's token. The Downloader takes it from the package source and
        // sends it only to URLs on that host (#187).
        let specs: Vec<DownloadSpec> = plans
            .iter()
            .filter(|p| !is_local(p.pkg))
            .map(|p| DownloadSpec {
                pkg: p.pkg,
                url: &p.url,
                fallback_url: p.fallback_url.as_deref(),
                is_binary: p.is_binary,
                // Attach the host R UA on Linux for any binary URL — P3M needs
                // it for tarball serving (not just index), and custom binary
                // sources may use UA to route between musl and gnu builds.
                // Source URLs go through CRAN which doesn't gate on UA.
                // `linux_ppm_user_agent` is None on macOS/Windows so this
                // is still effectively Linux-only.
                user_agent: if p.is_binary {
                    linux_ppm_user_agent.as_deref()
                } else {
                    None
                },
            })
            .collect();

        // Cloned rather than moved: the sysreqs check below still needs the
        // client, and it now runs after the download phase (#207).
        // Each [[sources]] repository's env credential (#185), sent only to
        // URLs under that repository.
        let repositories = combined_sources
            .iter()
            .map(|s| uvr_core::auth::Repository::new(&s.name, &s.url))
            .collect();
        let downloader =
            Downloader::new(client.clone(), cache_dir, jobs).with_repositories(repositories);
        let mut downloaded = downloader
            .download_all(&specs)
            .await
            .map_err(|e| explain_url_checksum_mismatch(e, &plans))
            .context("Download failed")?
            .into_iter();
        // Path packages build straight from their directory. Splice them back
        // in plan order, which keeps the whole install topologically sorted.
        let results: Vec<uvr_core::installer::download::DownloadResult> = plans
            .iter()
            .map(|p| match &p.pkg.source {
                uvr_core::lockfile::PackageSource::Local { path } => {
                    Ok(uvr_core::installer::download::DownloadResult {
                        path: project.root.join(path),
                        used_binary: false,
                    })
                }
                _ => downloaded
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("missing download for {}", p.pkg.name)),
            })
            .collect::<Result<_>>()?;

        // Phase: pre-sniff every downloaded tarball so the upfront message and
        // "no binary repo" hint both reflect runtime classification rather than
        // the lock-time pre-estimate.  For repos like cran.rpkgs.com that
        // publish pre-built tarballs without advertising them in PACKAGES.gz,
        // this means users see the correct binary/source split throughout the
        // run, not just in the final summary.
        let detected_per_plan: Vec<InstallKind> = plans
            .iter()
            .zip(results.iter())
            .map(|(plan, result)| {
                // Inspect a binary-URL download too: P3M can serve a source
                // tarball there (#225). Path packages are built from their
                // directory: there is no archive.
                let meta = if is_repository_archive(plan.pkg) || is_local(plan.pkg) {
                    None
                } else {
                    inspect_tarball(&result.path, &plan.pkg.name)
                };
                let kind = install_kind_from_metadata(
                    plan.pkg,
                    result.used_binary,
                    meta,
                    &host_info.triple,
                    &r_minor_str,
                );
                if result.used_binary && kind != InstallKind::Binary {
                    // Same shape as the downloader's 404-fallback line.
                    tracing::info!(
                        "{} {}: binary URL served a source tarball, installing from source",
                        plan.pkg.name,
                        plan.pkg.version
                    );
                }
                kind
            })
            .collect();

        runtime_binary = detected_per_plan
            .iter()
            .filter(|k| matches!(**k, InstallKind::Binary | InstallKind::PureR))
            .count();
        runtime_source = detected_per_plan
            .iter()
            .filter(|k| **k == InstallKind::Source)
            .count();

        // Compact plan line: "3 cached · 4 binary · 1 from source"
        let cache_hit_count = cache_hits.len();
        if cache_hit_count > 0 || runtime_binary > 0 || runtime_source > 0 {
            let mut parts = Vec::new();
            if cache_hit_count > 0 {
                parts.push(format!("{cache_hit_count} cached"));
            }
            if runtime_binary > 0 {
                parts.push(format!("{runtime_binary} binary"));
            }
            if runtime_source > 0 {
                parts.push(format!("{runtime_source} from source"));
            }
            let sep = format!(" {} ", ui::glyph::bullet());
            let action = match (new_count, upgrade_count) {
                (n, 0) => format!("Installing {n} package(s)"),
                (0, u) => format!("Upgrading {u} package(s)"),
                (n, u) => format!("Installing {n}, upgrading {u}"),
            };
            // Colon between the action and the breakdown reads cleaner than a bullet,
            // which visually duplicates the separators inside `parts` — especially in
            // ASCII mode where `bullet()` renders as `.` and the line ends up looking
            // like "Installing 116 package(s) . 111 binary . 5 from source".
            ui::info(format!("{}: {}", action, palette::dim(parts.join(&sep))));
        }

        // #205: `-v` expands the aggregate into per-package rows — how each
        // package installs and the URL it resolved to — so an unexpected
        // source build is explained *before* compilation starts instead of
        // being reverse-engineered from uvr.lock afterwards. Gated on the
        // debug filter, which is exactly what `-v` enables; classification
        // is the post-download sniff above, so the rows show what will
        // actually happen, not the lock-time estimate.
        if tracing::event_enabled!(tracing::Level::DEBUG) {
            for ((plan, kind), result) in plans.iter().zip(&detected_per_plan).zip(&results) {
                let kind_label = match kind {
                    InstallKind::Binary => "binary",
                    InstallKind::PureR => "pure R",
                    InstallKind::Source => "source",
                };
                // The URL that actually served the bytes: when a binary
                // plan's download fell back to source, showing the binary
                // URL next to a "source" row would mislead in exactly the
                // debug case these rows exist for.
                let url = if plan.is_binary && !result.used_binary {
                    plan.fallback_url.as_deref().unwrap_or(&plan.url)
                } else {
                    &plan.url
                };
                ui::bullet_dim(format!(
                    "{} {} — {kind_label} — {}",
                    plan.pkg.name,
                    plan.pkg.version,
                    uvr_core::auth::redact_url(url)
                ));
            }
        }

        // "No binary repo" hint — only fires when binaries were allowed, no
        // packages were binary, and at least one registry source build
        // (compilation) is needed. Pure-R, path, Git, and URL packages have no
        // binary repo form, and `--no-binary` already explained why it builds
        // from source.
        let registry_source = plans
            .iter()
            .zip(&detected_per_plan)
            .filter(|(p, k)| {
                **k == InstallKind::Source
                    && matches!(
                        p.pkg.source,
                        uvr_core::lockfile::PackageSource::Cran
                            | uvr_core::lockfile::PackageSource::Bioconductor
                            | uvr_core::lockfile::PackageSource::Custom { .. }
                    )
            })
            .count();
        // A binary plan means a repo exists; it just served source (#225).
        if !force_source
            && runtime_binary == 0
            && registry_source > 0
            && !plans.iter().any(|p| p.is_binary)
        {
            ui::line(source_build_hint(
                &host_info.distro_label,
                &r_minor_str,
                registry_source,
                binary_index_available,
            ));
        }

        // Check for missing system dependencies: the tarballs are on disk
        // now, and nothing has been compiled yet.
        //
        // Reading `SystemRequirements` from the downloaded tarball is what
        // makes the check work at all on distributions Posit's sysreqs API
        // doesn't cover (#207). The field never survives the trip through a
        // `PACKAGES` index — CRAN's omits it — so `p.system_requirements`
        // from the lockfile is `None` for every CRAN package, and the
        // vendored local rules had nothing to match. The tarball is also
        // authoritative for the exact version being installed, which an
        // index-level lookup wouldn't be.
        #[cfg(target_os = "linux")]
        {
            // `present` covers locked packages already in the library and
            // cache hits; it is empty unless the install flag is set. A
            // cache hit has no tarball in this run, so its query comes from
            // the installed DESCRIPTION there, leaving `cache_misses` (the
            // rest of `to_install`) to query here.
            let pending: &[&LockedPackage] = if check_present {
                &cache_misses
            } else {
                &to_install
            };
            let queries: Vec<uvr_core::sysreqs::PackageSysReqQuery> = pending
                .iter()
                .map(|p| {
                    sysreq_query(
                        p,
                        p.system_requirements
                            .clone()
                            .or_else(|| tarball_sysreqs(&p.name, &plans, &results)),
                    )
                })
                .chain(present_sysreq_queries(&present, &library))
                .chain(project_sysreq_query(project))
                .collect();
            check_system_requirements(&client, &queries, r_binary.parent()).await?;
        }

        let installer = RCmdInstall::new(r_binary.to_string_lossy());

        // Aggregate progress bar — one line for the whole install phase.
        let total = plans.len() as u64;
        let pb = ui::make_aggregate_bar(total);
        for ((plan, result), &kind) in plans
            .iter()
            .zip(results.iter())
            .zip(detected_per_plan.iter())
        {
            tracing::debug!(
                "install plan for {} {}: plan.is_binary={} used_binary={} kind={:?}",
                plan.pkg.name,
                plan.pkg.version,
                plan.is_binary,
                result.used_binary,
                kind,
            );

            let verb = match kind {
                InstallKind::Binary => "installing",
                InstallKind::PureR => "installing", // also fast — no compile
                InstallKind::Source => "compiling",
            };
            pb.set_message(format!("{verb} {} {}", plan.pkg.name, plan.pkg.version));

            match kind {
                InstallKind::Binary => {
                    install_binary_package(
                        &result.path,
                        &library,
                        &plan.pkg.name,
                        libr_path.as_deref(),
                    )
                    .with_context(|| format!("Failed to install {}", plan.pkg.name))?;
                }
                InstallKind::PureR | InstallKind::Source => {
                    // R CMD INSTALL handles both: PureR is a fast no-compile install;
                    // Source actually compiles. R detects which from DESCRIPTION.
                    let name = plan.pkg.name.clone();
                    let version = plan.pkg.version.clone();
                    let pb_for_closure = pb.clone();
                    let nested_dir = match plan.pkg.subdirectory.as_deref() {
                        Some(sub) => Some(
                            nested_source::prepare(&result.path, &library, &plan.pkg.name, sub)
                                .with_context(|| {
                                    format!(
                                        "Failed to extract '{}' from subdirectory '{sub}'",
                                        plan.pkg.name
                                    )
                                })?,
                        ),
                        None => None,
                    };
                    let source_path = match &nested_dir {
                        Some(dir) => dir.path(),
                        None => result.path.as_path(),
                    };
                    installer
                        .install_streaming(source_path, &library, &plan.pkg.name, timeout, |line| {
                            let short = shorten_build_line(line);
                            pb_for_closure
                                .set_message(format!("{verb} {name} {version} ({short})"));
                        })
                        .with_context(|| format!("Failed to install {}", plan.pkg.name))?;
                }
            }

            pb.inc(1);

            // Store the newly installed package in the global cache for future reuse.
            // cache_key takes a bool — Binary is true; PureR + Source are false.
            let cache_key_binary = matches!(kind, InstallKind::Binary);
            let nested_provenance = NestedProvenance::from_locked(plan.pkg)?;
            let nested_identity = nested_provenance
                .as_ref()
                .map(NestedProvenance::cache_identity);
            let key = package_cache::cache_key(
                &plan.pkg.name,
                &plan.pkg.version,
                nested_identity.as_deref().or(plan.pkg.checksum.as_deref()),
                &r_minor_str,
                cache_key_binary,
                libr_path.as_deref(),
                binary_flavor.as_deref(),
            );
            let pkg_dir = library.join(&plan.pkg.name);
            match &nested_provenance {
                Some(provenance) => nested_source::write_marker(&pkg_dir, provenance)
                    .with_context(|| {
                        format!("Failed to record nested source for {}", plan.pkg.name)
                    })?,
                None => nested_source::clear_marker(&pkg_dir).with_context(|| {
                    format!("Failed to clear nested source for {}", plan.pkg.name)
                })?,
            }
            // Recorded inside the entry so `uvr cache clean --r-version` can
            // filter by R minor — the key only carries it hashed.
            let entry_meta = package_cache::EntryMeta {
                r_minor: r_minor_str.clone(),
                is_binary: cache_key_binary,
            };
            if is_local(plan.pkg) {
                continue; // never cached; see the lookup above
            }
            if let Err(e) = package_cache::store(&pkg_dir, &key, &plan.pkg.name, Some(&entry_meta))
            {
                tracing::debug!("Failed to cache {}: {e}", plan.pkg.name);
            }
        }
        pb.finish_and_clear();
    } else {
        // Every package came from the cache, so the check above never ran.
        #[cfg(target_os = "linux")]
        {
            let mut queries = present_sysreq_queries(&present, &library);
            queries.extend(project_sysreq_query(project).filter(|_| sysreqs_install_enabled()));
            if !queries.is_empty() {
                check_system_requirements(&client, &queries, r_binary.parent()).await?;
            }
        }
    }

    // Final summary: "✓ Ready — N packages in 1.8s" + cache hit rate subtitle.
    let total_count = to_install.len();
    let elapsed = palette::format_duration(start.elapsed());
    let headline = match (new_count, upgrade_count) {
        (n, 0) => format!("Installed {n} package(s) in {elapsed}"),
        (0, u) => format!("Upgraded {u} package(s) in {elapsed}"),
        (n, u) => format!("Installed {n}, upgraded {u} in {elapsed}"),
    };
    let mut sub_parts: Vec<String> = Vec::new();
    if total_count > 0 {
        let hit_pct = (cache_hits.len() as f64 / total_count as f64 * 100.0).round() as u64;
        sub_parts.push(format!("{hit_pct}% cache hit"));
    }
    if runtime_binary > 0 {
        sub_parts.push(format!("{runtime_binary} binary"));
    }
    if runtime_source > 0 {
        sub_parts.push(format!("{runtime_source} from source"));
    }
    // Install succeeded — now (and only now) drop unused packages, so a
    // failed sync never leaves the library smaller than it started.
    if do_prune {
        prune_unused_packages(&library, lockfile, prune_all);
    }

    let sep = format!(" {} ", ui::glyph::bullet());
    ui::summary(headline, sub_parts.join(&sep));

    if let Some((_, ref current_r)) = r_info {
        write_library_r_sentinel(&library, &r_minor(current_r));
    }

    Ok(())
}

/// A sysreqs query for a locked package with the given `SystemRequirements`.
#[cfg(target_os = "linux")]
pub(super) fn sysreq_query(
    pkg: &LockedPackage,
    system_requirements: Option<String>,
) -> uvr_core::sysreqs::PackageSysReqQuery {
    uvr_core::sysreqs::PackageSysReqQuery {
        name: pkg.name.clone(),
        system_requirements,
        // A path package's name is no CRAN identity either, so
        // it takes the local-rules route like Bioconductor.
        bioc: matches!(
            pkg.source,
            uvr_core::lockfile::PackageSource::Bioconductor
                | uvr_core::lockfile::PackageSource::Local { .. }
        ),
    }
}

/// Sysreqs queries for packages already in `library`.
///
/// The lockfile's `SystemRequirements` is `None` for CRAN packages (see
/// `tarball_sysreqs`), so the installed DESCRIPTION fills it in. Without it
/// the vendored rules have nothing to match on distributions Posit's API
/// does not serve, such as Alpine.
#[cfg(target_os = "linux")]
pub(super) fn present_sysreq_queries(
    pkgs: &[&LockedPackage],
    library: &std::path::Path,
) -> Vec<uvr_core::sysreqs::PackageSysReqQuery> {
    pkgs.iter()
        .map(|p| {
            let declared = p
                .system_requirements
                .clone()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| installed_system_requirements(&p.name, library));
            sysreq_query(p, declared)
        })
        .collect()
}

/// A sysreqs query for the project's own `[project] system_requirements`.
///
/// Routed like a Bioconductor package, to the vendored rules only: the
/// project's name is no CRAN identity for Posit's API to look up.
#[cfg(target_os = "linux")]
pub(super) fn project_sysreq_query(
    project: &Project,
) -> Option<uvr_core::sysreqs::PackageSysReqQuery> {
    let reqs = project.manifest.system_requirements()?;
    let name = match project.manifest.project.name.trim() {
        "" => "project",
        name => name,
    };
    Some(uvr_core::sysreqs::PackageSysReqQuery {
        name: name.to_string(),
        system_requirements: Some(reqs.to_string()),
        bioc: true,
    })
}

/// Check `queries` for missing system dependencies, then report them or, with
/// `--install-system-deps` / `UVR_INSTALL_SYSREQS=1`, install them.
#[cfg(target_os = "linux")]
async fn check_system_requirements(
    client: &reqwest::Client,
    queries: &[uvr_core::sysreqs::PackageSysReqQuery],
    r_bin_dir: Option<&std::path::Path>,
) -> Result<()> {
    use uvr_core::sysreqs;

    let Some(distro) = sysreqs::detect_linux_distro() else {
        return Ok(());
    };
    if queries.is_empty() {
        return Ok(());
    }
    let check = sysreqs::check_system_deps(client, queries, &distro).await?;
    for description in &check.overrides_applied {
        ui::info_err(format!("System dependency override: {description}"));
    }

    // #30 follow-up: only fire the unsupported-distro warning
    // when at least one package actually declares
    // `SystemRequirements`. pat-s reported that on Alpine 3.23.x
    // a binaries-only install of `cli/glue/rlang` (no sysreqs
    // at all) still triggered the loud "System dependency check
    // skipped" warning, which reads as a real problem when in
    // fact nothing needed checking. Gate on the presence of
    // sysreqs so the warning fires only when there's actually
    // a check we couldn't perform.
    //
    // Counted, not `any()`: the gate below asks whether the
    // local rules covered *every* declaring package, so it
    // needs the denominator, not just "at least one".
    let pkgs_with_sysreqs = queries
        .iter()
        .filter(|q| {
            q.system_requirements
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
        })
        .count();

    if check.lookup_failed && local_check_incomplete(&check, pkgs_with_sysreqs) {
        // The sysreqs API couldn't be reached/parsed for at least
        // one package and the local-rules fallback found nothing
        // missing (#148). Say the check was degraded rather than
        // silently implying it passed.
        eprintln!();
        ui::warn_block(
            "System dependency check degraded",
            vec![
                "The Posit sysreqs API could not be consulted (network or service issue); the vendored local rules were used instead.".to_string(),
                "Packages with system-library requirements may fail to compile from source if the local rules missed something.".to_string(),
            ],
        );
        eprintln!();
    } else if check.unsupported_distro && local_check_incomplete(&check, pkgs_with_sysreqs) {
        // The API declined this distro AND the vendored rules
        // did not cover every declaring package. Only then was
        // part of the check genuinely skipped: for the packages
        // the local rules did resolve, an empty `missing` means
        // every requirement is already installed.
        eprintln!();
        ui::warn_block(
            &format!("System dependency check skipped on {distro}"),
            vec![
                "Posit's sysreqs API doesn't serve this distribution, and no vendored rule matched the declared SystemRequirements.".to_string(),
                "Packages with system-library requirements may fail to compile from source.".to_string(),
            ],
        );
        ui::hint(
            "Install build prerequisites manually (e.g. libxml2-dev, libcurl-dev, libssl-dev) if source builds fail.",
        );
        eprintln!();
    } else if check.missing.is_empty() && check.local_unresolved > 0 {
        // The index fetch itself was fine, so neither flag
        // above is set — but some packages took the local
        // route anyway (Bioc always does, #202) and declared
        // requirements no vendored rule matched. Saying
        // nothing here would report a check that never
        // happened as a check that passed.
        eprintln!();
        ui::warn_block(
            &format!(
                "System dependencies unverified for {} package(s)",
                check.local_unresolved
            ),
            vec![
                "They declare SystemRequirements that no vendored rule matched, and Posit's sysreqs API doesn't cover them (it is CRAN-only, so Bioconductor packages always take this path).".to_string(),
                "They may fail to compile from source if a system library is missing.".to_string(),
            ],
        );
        eprintln!();
    } else if !check.missing.is_empty() {
        let missing = &check.missing;
        let all_pkgs: Vec<&str> = missing
            .values()
            .flat_map(|reqs| reqs.iter().map(|r| r.package.as_str()))
            .collect::<std::collections::BTreeSet<&str>>()
            .into_iter()
            .collect();

        eprintln!();
        // Structured warning with a loud `⚠ WARN` header and one
        // bullet per package → missing deps. The user's fix is
        // delivered as a proper hint below, not an extra warn line.
        let body: Vec<String> = missing
            .iter()
            .map(|(pkg_name, reqs)| {
                let names: Vec<&str> = reqs.iter().map(|r| r.package.as_str()).collect();
                format!("{pkg_name} needs: {}", names.join(", "))
            })
            .collect();
        ui::warn_block(
            &format!(
                "Missing system dependencies for {} package(s)",
                missing.len()
            ),
            body,
        );
        // Pick the platform's installer (returns None when sudo
        // is needed but missing — reviewer-flagged regression
        // in minimal containers). For the display hint, fall
        // back to a manual command shape so the user still has
        // an actionable line even when uvr can't run it.
        let installer = pick_sysreqs_installer(&all_pkgs);
        // The display hint is needed even when uvr can't run
        // the install (no sudo, or no package manager it
        // knows). Naming the packages and admitting uvr
        // doesn't know the command beats naming a command
        // that isn't installed (#226).
        let install_cmd_display = match &installer {
            Some((prog, args)) => format!("{} {}", prog, args.join(" ")),
            None => match uvr_core::sysreqs::PackageManager::detect() {
                Some(pm) => pm.install_command(&all_pkgs),
                None => String::new(),
            },
        };
        let install_hint = sysreqs_install_hint(&install_cmd_display, &all_pkgs);

        let want_run = sysreqs_install_enabled();
        match (want_run, installer) {
            (true, None) => {
                ui::warn(
                    "--install-system-deps requested, but `sudo` is not on PATH and uvr is not running as root.",
                );
                // Same shape as the `(false, _)` arm below:
                // the package-manager command alone is not a
                // working recipe when a rule needs a repo
                // enabled first (EPEL, crb), so print the
                // setup commands here too rather than handing
                // the user a line that fails when pasted.
                for cmd in &check.pre_install {
                    ui::hint(format!("First run: {}", cmd.command));
                }
                ui::hint(&install_hint);
                for cmd in &check.post_install {
                    ui::hint(format!("Then run: {}", cmd.command));
                }
                ui::hint("Or run uvr as root in this container.");
            }
            (true, Some((install_program, install_args))) => {
                // Before consent, not after: the prompt below
                // names only the package-manager command, but
                // answering yes also authorises every
                // pre_install/post_install command a rule
                // carries. See `print_sysreqs_disclosure` for
                // what it prints and why it prints it there.
                print_sysreqs_disclosure(
                    &check.pre_install,
                    &install_cmd_display,
                    &check.post_install,
                );
                if confirm_sysreqs_install(&install_cmd_display)? {
                    // Refresh the package index first where the
                    // manager needs it: fresh openSUSE/Arch
                    // containers ship no synced metadata at all,
                    // and the install would report "package not
                    // found" for packages that exist. Best-effort
                    // — a failed refresh still lets the install
                    // try (it may have usable cached lists).
                    //
                    // Before the rules' own setup, not after:
                    // `gdal.json` opens its Ubuntu pre_install
                    // with `apt-get install -y
                    // software-properties-common`, which needs
                    // lists a fresh container doesn't have. The
                    // rules re-refresh themselves where their own
                    // repo additions require it (that same rule
                    // ends with `apt-get update` after the PPA).
                    run_sysreqs_refresh();
                    // Setup next: several rules need a repo
                    // enabled (EPEL, crb) before their packages
                    // exist. Entries contain shell operators,
                    // so they go through `sh -c`. A failed
                    // setup step bails: the package install
                    // below would fail anyway.
                    //
                    // No R bin dir, hence no `PATH` override
                    // at all: nothing in a `pre_install` rule
                    // needs R, and leaving `PATH` alone keeps
                    // sudo's `secure_path` in force for these
                    // root-run shell strings.
                    run_rule_commands(&check.pre_install, "setup", None, true)?;
                    // stderr, like the disclosure above: this
                    // is the audit trail for what was just
                    // consented to, not command output.
                    ui::info_err(format!("Running: {install_cmd_display}"));
                    let mut cmd = std::process::Command::new(&install_program);
                    cmd.args(&install_args);
                    if let Some(pm) = uvr_core::sysreqs::PackageManager::detect() {
                        for (k, v) in pm.install_env() {
                            cmd.env(k, v);
                        }
                    }
                    let status = cmd
                        .status()
                        .with_context(|| format!("Failed to spawn {install_program}"))?;
                    if !status.success() {
                        anyhow::bail!(
                            "System dependency install failed (exit {}). \
                             Re-run `{install_cmd_display}` manually or \
                             install the listed libraries before retrying `uvr sync`.",
                            status.code().unwrap_or(-1)
                        );
                    }
                    // Post-install runs after the packages
                    // are already installed, so a failure
                    // here (e.g. `R CMD javareconf` still
                    // missing something) warns and continues
                    // instead of failing an otherwise-
                    // successful sync.
                    run_rule_commands(&check.post_install, "post-install", r_bin_dir, false)?;
                    ui::success("System dependencies installed.");
                } else {
                    ui::hint(&install_hint);
                    ui::hint("Continuing — some packages may fail to compile without these.");
                }
            }
            (false, _) => {
                for cmd in &check.pre_install {
                    ui::hint(format!("First run: {}", cmd.command));
                }
                ui::hint(&install_hint);
                for cmd in &check.post_install {
                    ui::hint(format!("Then run: {}", cmd.command));
                }
                ui::hint(
                    "Or set --install-system-deps / UVR_INSTALL_SYSREQS=1 to let uvr run that for you.",
                );
                ui::hint("Continuing — some packages may fail to compile without these.");
            }
        }
        eprintln!();
    }
    Ok(())
}

/// Remove installed packages that are not in `lockfile`'s selected set,
/// making the library match the resolution (what `uvr remove`'s "run
/// `uvr sync` to remove unused packages" hint has always promised).
///
/// Only packages uvr installed are removed (#255): the library is on
/// `R_LIBS_USER` in an activated shell, so `install.packages()` and other
/// tools install there too. The rest are kept and listed once, unless
/// `prune_all` (`--prune-all`) asks for the old remove-everything behaviour.
/// Locked packages are uvr's by definition, so they are marked here as well,
/// which adopts libraries installed before the marker existed.
///
/// Guards: only real package dirs (with a DESCRIPTION) are candidates; the
/// uvr companion package and non-package files (e.g. the `.uvr-r-version`
/// sentinel) are skipped. A library written before #248 can still hold a
/// directory symlink into the global package cache — those are unlinked,
/// never traversed. Callers gate this
/// to the project's own `.uvr/library/` (never `--library`/`UVR_LIBRARY`
/// targets, which may be shared) and to explicit `uvr sync` runs.
///
/// Returns the number of packages removed and the names of the packages kept
/// because uvr did not install them.
fn prune_unused_packages(
    library: &std::path::Path,
    lockfile: &Lockfile,
    prune_all: bool,
) -> (usize, Vec<String>) {
    let locked_names: std::collections::HashSet<&str> =
        lockfile.packages.iter().map(|p| p.name.as_str()).collect();
    let mut removed_unused = 0usize;
    let mut kept = Vec::new();
    if let Ok(entries) = std::fs::read_dir(library) {
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            // The companion is installed (and marked) by uvr but is never in
            // uvr.lock, so it needs its own exemption in both modes.
            if name == "uvr" || !entry.path().join("DESCRIPTION").exists() {
                continue;
            }
            if locked_names.contains(name) {
                install_marker::mark(&entry.path());
                continue;
            }
            if !prune_all && !install_marker::is_marked(&entry.path()) {
                kept.push(name.to_string());
                continue;
            }
            let version = installed_version(name, library);
            let is_symlink = entry.file_type().map(|ft| ft.is_symlink()).unwrap_or(false);
            let removal = if is_symlink {
                std::fs::remove_file(entry.path())
            } else {
                std::fs::remove_dir_all(entry.path())
            };
            match removal {
                Ok(()) => {
                    ui::row_removed(name, version.as_deref().unwrap_or(""));
                    removed_unused += 1;
                }
                Err(e) => {
                    tracing::warn!("Could not remove unused package {name}: {e}")
                }
            }
        }
    }
    if removed_unused > 0 {
        ui::bullet_dim(format!(
            "Removed {removed_unused} unused package(s) from the library"
        ));
    }
    if !kept.is_empty() {
        kept.sort();
        ui::bullet_dim(format!(
            "Kept {} unmanaged package(s) not in uvr.lock: {} \
             (`uvr sync --prune-all` removes them)",
            kept.len(),
            kept.join(", ")
        ));
    }
    (removed_unused, kept)
}

/// Pinned commit SHA and expected SHA-256 hash of the companion R package tarball.
///
/// IMPORTANT — `COMPANION_HASH` is the SHA-256 of the GitHub
/// `https://api.github.com/repos/<owner>/<repo>/tarball/<sha>` endpoint output,
/// **not** the `https://github.com/<owner>/<repo>/archive/<sha>.tar.gz` archive.
/// Both are gzipped tarballs of the same tree but use different compression
/// settings → different SHA-256. To compute a new hash:
///   curl -sL "https://api.github.com/repos/nbafrank/uvr-r/tarball/<sha>" | shasum -a 256
/// Mismatch is silently fatal: `ensure_companion_package` swallows install
/// failures and the user just doesn't get the companion R package.
const COMPANION_SHA: &str = "f20019c39d8ab16dd360632c0f44b7e6a947162d";
const COMPANION_HASH: &str = "1bc618215ad80666eea815d88f6bf53ca1c201f7883b970647c96eb18b677ffe";

/// Install the uvr R companion package from GitHub into the project library
/// if it's not already installed. Failures are silently ignored — the companion
/// package is a convenience, not a requirement.
///
/// Security: the download is pinned to an immutable commit SHA and verified
/// against a hardcoded SHA-256 hash, preventing supply-chain attacks via the
/// companion repo.
pub fn ensure_companion_package(
    library: &std::path::Path,
    current_r_version: &str,
    r_binary: &std::path::Path,
) {
    let desc_path = library.join("uvr").join("DESCRIPTION");
    if desc_path.exists() {
        // Check if the companion was built with a different R major.minor.
        // If so, reinstall to avoid "built under R x.y.z" warnings.
        if !companion_needs_rebuild(&desc_path, current_r_version) {
            return;
        }
        // Remove stale companion before reinstalling
        let _ = std::fs::remove_dir_all(library.join("uvr"));
    }

    let cache_dir = uvr_core::env_vars::cache_dir().unwrap_or_else(|| {
        // HOME-less environment (sandbox/CI): degrade to the system temp dir
        // instead of dropping the companion tarball into the working directory.
        let fallback = std::env::temp_dir().join("uvr-cache");
        tracing::warn!(
            "HOME and UVR_CACHE_DIR are unset; caching companion tarball in {}",
            fallback.display()
        );
        fallback
    });
    let _ = std::fs::create_dir_all(&cache_dir);
    let tarball = cache_dir.join(format!("uvr-r-{}.tar.gz", &COMPANION_SHA[..8]));

    // Retry once if the first attempt fails with a bad cached tarball or a
    // transient download/install failure.
    let mut last_err: Option<String> = None;
    for attempt in 0..2 {
        match try_install_companion(library, &tarball, r_binary) {
            Ok(()) => {
                // #60: don't surface the install in the user-facing output —
                // by the time they see uvr::sync()'s output they've already
                // loaded the companion. Available under -v / --verbose.
                tracing::debug!("uvr R companion package installed");
                return;
            }
            Err(e) => {
                last_err = Some(e.to_string());
                // Force re-download on next attempt — wipe the cached tarball
                // regardless of hash, since any failure here means the cached
                // file is suspect (wrong hash, truncated, corrupted).
                let _ = std::fs::remove_file(&tarball);
                if attempt == 0 {
                    tracing::debug!("Companion install attempt 1 failed: {e}; retrying");
                }
            }
        }
    }

    ui::warn(format!(
        "Could not install the uvr R companion package automatically ({}).\n   \
         Install manually from R: remotes::install_github(\"nbafrank/uvr-r\", lib = .libPaths()[1])",
        last_err.as_deref().unwrap_or("unknown error"),
    ));
}

/// Attempt the download + verify + install cycle once. Returns the first
/// failure on any step. Caller decides retry policy.
///
/// Install uses `R CMD INSTALL` on the extracted source tree — required for
/// `library(uvr)` to work, since R's loader expects the compiled install
/// layout (`Meta/package.rds`, lazy-load `.rdb`/`.rdx`, help indices) that
/// only `R CMD INSTALL` produces. An earlier shortcut that directly copied
/// source files was ~400ms faster but produced a directory that looked
/// installed to `.Rprofile`'s package count but that R refused to load.
fn try_install_companion(
    library: &std::path::Path,
    tarball: &std::path::Path,
    r_binary: &std::path::Path,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    // Download if cached tarball is missing (pinned SHA = immutable, no TTL needed).
    if !tarball.exists() {
        let url = format!("https://api.github.com/repos/nbafrank/uvr-r/tarball/{COMPANION_SHA}");
        // Platform verifier: trust the OS store (incl. corporate
        // TLS-inspection CAs) like every other uvr download does via
        // reqwest's native-roots (#201).
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                    .build(),
            )
            .build()
            .into();
        let resp = agent.get(&url).header("User-Agent", "uvr").call()?;
        let bytes = resp.into_body().read_to_vec()?;
        std::fs::write(tarball, &bytes)?;
    }

    // Verify SHA-256 checksum on every run (cache could be corrupted or tampered with).
    let bytes = std::fs::read(tarball)?;
    {
        use sha2::{Digest, Sha256};
        let hash = hex::encode(Sha256::digest(&bytes));
        if hash != COMPANION_HASH {
            return Err(format!(
                "companion tarball checksum mismatch (expected {}, got {})",
                &COMPANION_HASH[..12],
                &hash[..12]
            )
            .into());
        }
    }

    // R CMD INSTALL can take a tarball directly — it extracts, finds the
    // package dir by DESCRIPTION, and installs to --library. The GitHub
    // tarball has a `nbafrank-uvr-r-<sha>/` top-level dir, but R CMD INSTALL
    // keys on the Package: field from DESCRIPTION, so the installed dir ends
    // up correctly named `uvr/`.
    let installer =
        uvr_core::installer::r_cmd_install::RCmdInstall::new(r_binary.to_string_lossy());
    installer
        .install(tarball, library, "uvr")
        .map_err(|e| Box::<dyn std::error::Error>::from(e.to_string()))?;

    // Postcondition: Meta/package.rds is what `library()` checks first.
    let dest = library.join("uvr");
    if !dest.join("Meta").join("package.rds").exists() {
        return Err(format!(
            "R CMD INSTALL reported success but Meta/package.rds missing at {}",
            dest.display()
        )
        .into());
    }

    Ok(())
}

/// Check if the installed companion package was built under a different R major.minor.
fn companion_needs_rebuild(desc_path: &std::path::Path, current_r_version: &str) -> bool {
    let desc = match std::fs::read_to_string(desc_path) {
        Ok(d) => d,
        Err(_) => return true,
    };

    // Extract "Built: R x.y.z; ..." line from DESCRIPTION
    let built_version = desc.lines().find_map(|line| {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("Built:") {
            // Format: "R 4.5.3; ; 2026-04-03 ..."
            let rest = rest.trim();
            rest.strip_prefix("R ")
                .and_then(|v| v.split(';').next())
                .map(|v| v.trim().to_string())
        } else {
            None
        }
    });

    let built_minor = match built_version {
        Some(v) => r_minor(&v),
        None => return true, // No Built field — can't verify, rebuild to be safe
    };

    let current_minor = r_minor(current_r_version);

    built_minor != current_minor
}

/// Called before any network request, cache use, or library mutation.
fn validate_lock_identity(lockfile: &Lockfile) -> Result<()> {
    for pkg in &lockfile.packages {
        NestedProvenance::from_locked(pkg)?;
    }
    Ok(())
}

fn is_local(pkg: &LockedPackage) -> bool {
    matches!(pkg.source, uvr_core::lockfile::PackageSource::Local { .. })
}

/// `--frozen` promises a reproducible install; a path package breaks that
/// promise, so say which ones do.
fn local_packages_warning(lockfile: &Lockfile) -> Option<String> {
    let names: Vec<&str> = lockfile
        .packages
        .iter()
        .filter(|p| is_local(p))
        .map(|p| p.name.as_str())
        .collect();
    (!names.is_empty()).then(|| {
        format!(
            "uvr.lock contains local path dependencies ({}); it is not reproducible across \
             machines — each directory must exist at the same place, and its contents are \
             not recorded in the lockfile",
            names.join(", ")
        )
    })
}

fn is_installed(pkg: &LockedPackage, library: &std::path::Path) -> bool {
    // ponytail: a path package is rebuilt on every install, because edits to
    // its directory change neither the lock nor its version. Rebuilds reuse
    // the `src/*.o` files R CMD INSTALL leaves in the directory. If that is
    // still too slow, record a directory fingerprint (newest mtime, walked
    // with the `ignore` crate) next to the installed package and compare it.
    if is_local(pkg) {
        return false;
    }
    let Ok(nested) = NestedProvenance::from_locked(pkg) else {
        return false;
    };
    if !nested_source::provenance_matches(&library.join(&pkg.name), nested.as_ref()) {
        return false;
    }
    let Some(content) = read_installed_description(&pkg.name, library) else {
        return false;
    };
    let fields = uvr_core::dcf::parse_dcf_fields(&content);
    fields
        .get("Version")
        .is_some_and(|v| version_matches(v.trim(), pkg))
}

/// Whether an installed DESCRIPTION `Version:` is the locked version.
fn version_matches(installed: &str, pkg: &LockedPackage) -> bool {
    installed == pkg.version
        || uvr_core::resolver::normalize_version(installed) == pkg.version
        || pkg.raw_version.as_deref() == Some(installed)
}

/// Read the installed version of a package from its DESCRIPTION, or None if not installed.
fn installed_version(name: &str, library: &std::path::Path) -> Option<String> {
    let content = read_installed_description(name, library)?;
    let fields = uvr_core::dcf::parse_dcf_fields(&content);
    fields.get("Version").map(|v| v.trim().to_string())
}

/// Read a package's installed DESCRIPTION. Lossy, so a Latin-1 file still
/// yields its ASCII fields instead of counting as not installed.
fn read_installed_description(name: &str, library: &std::path::Path) -> Option<String> {
    let raw = std::fs::read(library.join(name).join("DESCRIPTION")).ok()?;
    Some(String::from_utf8_lossy(&raw).into_owned())
}

/// Read `SystemRequirements` from a package's installed DESCRIPTION.
#[cfg(target_os = "linux")]
fn installed_system_requirements(name: &str, library: &std::path::Path) -> Option<String> {
    uvr_core::dcf::parse_dcf_fields(&read_installed_description(name, library)?)
        .remove("SystemRequirements")
        .filter(|s| !s.trim().is_empty())
}

/// Frozen sync checks the recorded resolution inputs without consulting live
/// registries. A new CRAN release must not invalidate an existing lock (#305).
pub(super) fn validate_frozen_lock(project: &Project, lockfile: &Lockfile) -> Result<()> {
    validate_lock_identity(lockfile)?;
    let stale = || {
        anyhow::anyhow!(
            "Lockfile is out of date with the current manifest.\n\
         Run `uvr lock` to update it, then commit the result."
        )
    };
    match lockfile.manifest_fingerprint.as_deref() {
        Some(recorded) => {
            if recorded != project.manifest.lock_fingerprint()? {
                return Err(stale());
            }
        }
        None => {
            // Legacy locks do not record the requested Git ref or repository
            // configuration. A local version/graph check cannot prove those
            // inputs unchanged, so require a one-time migration.
            if !project.manifest.sources.is_empty()
                || lockfile.packages.iter().any(|p| {
                    matches!(
                        p.source,
                        uvr_core::lockfile::PackageSource::GitHub
                            | uvr_core::lockfile::PackageSource::Forgejo { .. }
                            | uvr_core::lockfile::PackageSource::Gitlab { .. }
                            | uvr_core::lockfile::PackageSource::Custom { .. }
                            | uvr_core::lockfile::PackageSource::Git { .. }
                            | uvr_core::lockfile::PackageSource::Url
                    )
                })
            {
                anyhow::bail!("This legacy lockfile does not record source inputs. Run `uvr lock` once and commit the updated lockfile before using --frozen.");
            }
        }
    }
    validate_locked_manifest(project, lockfile)?;

    // The fingerprint covers `[resolution] exclude-newer`. When uvr.toml
    // names a date, a lock made at another date (or live) is out of date
    // (#194). When it names none, a dated lock came from `uvr lock
    // --exclude-newer` and is current, as a `--resolution` lock is. The
    // manifest date is normalized as `uvr lock` does it; a date with no
    // snapshot is an error here too.
    let wanted = project
        .manifest
        .exclude_newer()
        .map(uvr_core::registry::cran::snapshot_date)
        .transpose()?;
    if wanted.is_some() && lockfile.r.resolved_as_of != wanted {
        let describe = |date: Option<&str>| match date {
            Some(date) => format!("as of {date}"),
            None => "without a date limit".to_string(),
        };
        anyhow::bail!(
            "uvr.lock was resolved {}, but uvr.toml asks for a resolution {}.\n\
             Run `uvr lock` to update it, then commit the result.",
            describe(lockfile.r.resolved_as_of.as_deref()),
            describe(wanted.as_deref())
        );
    }

    // The manifest fingerprint covers the R constraint, while the lock also
    // records the concrete R minor used to resolve binary/Bioc packages.
    if let Ok(r_binary) = find_r_binary(project.manifest.project.r_version.as_deref()) {
        if let Some(active) = query_r_version(&r_binary) {
            if looks_like_version(&lockfile.r.version)
                && r_minor(&active) != r_minor(&lockfile.r.version)
            {
                anyhow::bail!(
                    "uvr.lock was resolved for R {}, but the active R is {}. Run `uvr lock` with the intended R version.",
                    r_minor(&lockfile.r.version),
                    r_minor(&active)
                );
            }
        }
    }
    Ok(())
}

/// Verify roots, graph closure, and development classification as well as the
/// input fingerprint. A matching fingerprint alone cannot detect a damaged
/// or manually edited lockfile.
fn validate_locked_manifest(project: &Project, lockfile: &Lockfile) -> Result<()> {
    use uvr_core::resolver::{
        is_base_package, normalize_version, parse_locked_version, parse_version_req,
        version_matches_req,
    };

    let manifest = &project.manifest;
    let has_bioc = manifest
        .dependencies
        .values()
        .chain(manifest.dev_dependencies.values())
        .any(|s| s.is_bioc());
    let lock_has_bioc = lockfile
        .packages
        .iter()
        .any(|p| p.source == uvr_core::lockfile::PackageSource::Bioconductor);
    if let Some(release) = manifest.project.bioc_version.as_deref() {
        if (has_bioc || lock_has_bioc) && lockfile.r.bioc_version.as_deref() != Some(release) {
            anyhow::bail!(
                "The locked Bioconductor release differs from the manifest; run `uvr lock`"
            );
        }
    }
    // A CRAN package may import a Bioconductor one, so the lock can hold
    // Bioconductor packages that uvr.toml does not name. Once the Bioconductor
    // index is loaded, a direct dependency without `bioc = true` can resolve
    // from there too; `uvr lock` writes such locks, so accept them.
    if let Some(req) = manifest.project.r_version.as_deref() {
        if looks_like_version(&lockfile.r.version) {
            // Same reading of a bare version as R selection (#320).
            if !uvr_core::r_version::detector::r_version_satisfies(req, &lockfile.r.version)? {
                anyhow::bail!(
                    "Locked R {} does not satisfy {req}; run `uvr lock`",
                    lockfile.r.version
                );
            }
        }
    }
    let mut names = std::collections::HashSet::new();
    for pkg in &lockfile.packages {
        if !names.insert(pkg.name.to_ascii_lowercase()) {
            anyhow::bail!("uvr.lock contains duplicate package {}", pkg.name);
        }
    }
    let mut reachable = std::collections::HashSet::new();
    let mut pending = Vec::new();
    for (name, spec) in manifest
        .dependencies
        .iter()
        .chain(manifest.dev_dependencies.iter())
    {
        if is_base_package(name) {
            continue;
        }
        let pkg = lockfile.get_package(name).ok_or_else(|| {
            anyhow::anyhow!("uvr.lock does not contain manifest dependency {name}")
        })?;
        // An override replaces every requirement on the package, the
        // manifest's own included (#195), so the lock must hold its version.
        if let Some(forced) = manifest.override_dependencies.get(name) {
            let locked = parse_locked_version(&pkg.version)?;
            let expected = semver::Version::parse(&normalize_version(forced))?;
            if locked != expected {
                anyhow::bail!(
                    "Locked {} {} is not the override version {forced}; run `uvr lock`",
                    name,
                    pkg.version
                );
            }
        } else if let Some(req) = spec.version_req().filter(|s| !s.is_empty() && *s != "*") {
            let version = parse_locked_version(&pkg.version)?;
            if !version_matches_req(&version, &parse_version_req(req)?) {
                anyhow::bail!("Locked {} {} does not satisfy {req}", name, pkg.version);
            }
        }
        if let Some(url) = spec.url() {
            if pkg.source != uvr_core::lockfile::PackageSource::Url
                || pkg.url.as_deref() != Some(url)
            {
                anyhow::bail!(
                    "Locked URL source for {name} differs from the manifest; run `uvr lock`"
                );
            }
        } else if pkg.source == uvr_core::lockfile::PackageSource::Url {
            anyhow::bail!("Locked URL source for {name} is not declared in the manifest");
        }
        if let Some(path) = spec.path() {
            if !matches!(&pkg.source, uvr_core::lockfile::PackageSource::Local { path: locked } if locked == path)
            {
                anyhow::bail!(
                    "Locked path source for {name} differs from the manifest; run `uvr lock`"
                );
            }
        } else if is_local(pkg) {
            anyhow::bail!("Locked path source for {name} is not declared in the manifest");
        }
        if let Some(git) = spec.git() {
            let matching_provider = if git.starts_with("git::") {
                // The lock records the clone URL without the `@ref` that
                // `git = "git::<url>@<ref>"` may carry inline.
                let url = uvr_core::registry::git_generic::manifest_spec(git, None)
                    .map_err(|e| anyhow::anyhow!("Invalid git dependency for {name}: {e}"))?
                    .url;
                matches!(&pkg.source, uvr_core::lockfile::PackageSource::Git { url: locked } if *locked == url)
            } else if git.starts_with("forgejo::") {
                matches!(
                    pkg.source,
                    uvr_core::lockfile::PackageSource::Forgejo { .. }
                )
            } else if git.starts_with("gitlab::") {
                matches!(pkg.source, uvr_core::lockfile::PackageSource::Gitlab { .. })
            } else {
                matches!(pkg.source, uvr_core::lockfile::PackageSource::GitHub)
            };
            if !matching_provider
                || !pkg
                    .checksum
                    .as_deref()
                    .is_some_and(|c| c.starts_with("git:"))
            {
                anyhow::bail!("Locked source for {name} does not match its Git dependency");
            }
        } else if matches!(
            pkg.source,
            uvr_core::lockfile::PackageSource::GitHub
                | uvr_core::lockfile::PackageSource::Forgejo { .. }
                | uvr_core::lockfile::PackageSource::Gitlab { .. }
                | uvr_core::lockfile::PackageSource::Git { .. }
        ) {
            anyhow::bail!("Locked Git source for {name} is not declared in the manifest");
        }
        if spec.is_bioc()
            && spec.git().is_none()
            && !matches!(
                pkg.source,
                uvr_core::lockfile::PackageSource::Bioconductor
                    | uvr_core::lockfile::PackageSource::Custom { .. }
            )
        {
            anyhow::bail!("Locked source for {name} does not match its Bioconductor dependency");
        }
        if spec.subdirectory() != pkg.subdirectory.as_deref() {
            anyhow::bail!("Locked package directory for {name} differs from the manifest");
        }
        pending.push(name.as_str());
    }
    while let Some(name) = pending.pop() {
        if !reachable.insert(name.to_ascii_lowercase()) {
            continue;
        }
        let pkg = lockfile
            .get_package(name)
            .ok_or_else(|| anyhow::anyhow!("uvr.lock is missing required package {name}"))?;
        for dep in &pkg.requires {
            if !is_base_package(dep) {
                pending.push(dep);
            }
        }
    }
    if lockfile
        .packages
        .iter()
        .any(|p| !reachable.contains(&p.name.to_ascii_lowercase()))
    {
        anyhow::bail!("uvr.lock contains packages no longer reachable from the manifest");
    }

    let mut production = std::collections::HashSet::new();
    let mut pending: Vec<&str> = manifest.dependencies.keys().map(String::as_str).collect();
    while let Some(name) = pending.pop() {
        if is_base_package(name) || !production.insert(name.to_ascii_lowercase()) {
            continue;
        }
        let pkg = lockfile
            .get_package(name)
            .ok_or_else(|| anyhow::anyhow!("uvr.lock is missing required package {name}"))?;
        pending.extend(pkg.requires.iter().map(String::as_str));
    }
    if lockfile
        .packages
        .iter()
        .any(|p| p.dev == production.contains(&p.name.to_ascii_lowercase()))
    {
        anyhow::bail!("Development dependency classification has changed; run `uvr lock`");
    }
    Ok(())
}

/// Return true only if `s` looks like an actual version number (e.g. `"4.5.3"`),
/// not a semver constraint (`">=4.0.0"`) or wildcard (`"*"`).
/// Used to guard the version-mismatch wipe so that old lockfiles with constraint
/// strings don't trigger a library wipe on every sync run.
fn looks_like_version(s: &str) -> bool {
    !s.is_empty() && s.starts_with(|c: char| c.is_ascii_digit())
}

/// Extract `"major.minor"` from a version string like `"4.4.2"` or `"4.4"`.
fn r_minor(version: &str) -> String {
    let parts: Vec<&str> = version.splitn(3, '.').collect();
    if parts.len() >= 2 {
        format!("{}.{}", parts[0], parts[1])
    } else {
        version.to_string()
    }
}

/// Whether pre-built binary packages are usable on this machine at all.
///
/// macOS and Windows binaries are not distro-specific, so they always are.
/// On Linux it depends on whether Posit publishes for this distro: when no
/// PPM codename matches, any binary sitting in the package cache is a
/// leftover from a uvr that mis-identified the distro (#175). It links
/// shared libraries this system does not have and fails at `library()`, so
/// only source-built entries may be reused.
///
/// Cheap — reads `/etc/os-release`, no network.
fn binary_repo_flavor() -> Option<String> {
    match Platform::detect() {
        Ok(Platform::LinuxX86_64) | Ok(Platform::LinuxArm64) => {
            let slug = uvr_core::r_version::downloader::detect_posit_distro_slug();
            uvr_core::registry::p3m::ppm_linux_repo(&slug).map(str::to_string)
        }
        // macOS/Windows binaries are not repo-specific, so they need no
        // flavour in the cache key — and keeping it `None` there leaves those
        // keys byte-identical to before this change.
        _ => None,
    }
}

/// `--no-binary` flag or `UVR_NO_BINARY=1` env var: build everything from
/// source, ignoring pre-built binaries.
///
/// The escape hatch for a binary that doesn't suit the host — including
/// opting out of the preview portable `manylinux` repo — without having to
/// pin a different distro.
fn source_installs_forced() -> bool {
    uvr_core::env_vars::truthy("UVR_NO_BINARY")
}

/// `--ignore-cache` flag or `UVR_IGNORE_CACHE=1` env var (#93).
/// Force re-download instead of cache lookup — useful for
/// troubleshooting a single corrupted cached package without nuking
/// the whole cache (which would force every other project to rebuild).
fn cache_lookup_disabled() -> bool {
    uvr_core::env_vars::truthy("UVR_IGNORE_CACHE")
}

/// `--install-system-deps` flag or `UVR_INSTALL_SYSREQS=1` env var
/// (#30). Both opt-in — uvr never auto-runs the system package manager
/// without explicit consent because that crosses a "writes outside the
/// project tree" line. Linux-only because the system-deps install path
/// itself is `cfg(linux)` — macOS uses brew (out of uvr's scope) and
/// Windows source builds need a separate Rtools story.
#[cfg(target_os = "linux")]
fn sysreqs_install_enabled() -> bool {
    uvr_core::env_vars::truthy("UVR_INSTALL_SYSREQS")
}

/// True when the effective UID is 0 (root). Used to decide whether the
/// system package manager invocation needs a `sudo` prefix.
#[cfg(target_os = "linux")]
fn is_effective_root() -> bool {
    // SAFETY: geteuid() takes no arguments, has no side effects, and
    // is always present on Linux.
    unsafe { libc::geteuid() == 0 }
}

/// Pick the platform's package manager + install args, gated on whether
/// the elevation mechanism we'd need is actually available.
///
/// Returns `None` when the only path forward would hard-fail (e.g.,
/// non-root user with no `sudo` on PATH — minimal containers, distroless
/// images). The caller falls back to print-the-hint behaviour rather
/// than spawning a process that's guaranteed to error with a confusing
/// message (#30 review: missing-sudo regression).
///
/// `apk` (Alpine) historically didn't get a `sudo` prefix because Alpine
/// is typically root-in-container. The reviewer-flagged footgun: non-
/// container Alpine, rootless Docker, podman-rootless setups run apk as
/// a non-root user, which fails with a permission error and no
/// diagnostic. Same "sudo when not root" rule now applies across all
/// three package managers.
/// Refresh the host package manager's index before an auto-install, for
/// managers that don't do it implicitly (#226 follow-up). Best-effort:
/// failure is logged and the install proceeds — stale metadata may still
/// resolve, and the install's own error is the more actionable one.
#[cfg(target_os = "linux")]
fn run_sysreqs_refresh() {
    let Some(pm) = uvr_core::sysreqs::PackageManager::detect() else {
        return;
    };
    let Some(refresh) = pm.refresh_args() else {
        return;
    };
    let needs_sudo = !is_effective_root();
    let (program, args): (String, Vec<String>) = if needs_sudo {
        let mut a = vec![pm.program().to_string()];
        a.extend(refresh.iter().map(|s| s.to_string()));
        ("sudo".to_string(), a)
    } else {
        (
            pm.program().to_string(),
            refresh.iter().map(|s| s.to_string()).collect(),
        )
    };
    ui::info(format!(
        "Refreshing package index: {} {}",
        program,
        args.join(" ")
    ));
    match std::process::Command::new(&program).args(&args).status() {
        Ok(s) if s.success() => {}
        Ok(s) => ui::warn(format!(
            "Package index refresh exited {} — continuing with existing metadata.",
            s.code().unwrap_or(-1)
        )),
        Err(e) => ui::warn(format!(
            "Could not run package index refresh ({e}) — continuing with existing metadata."
        )),
    }
}

/// The line telling the user how to install missing system dependencies.
///
/// When uvr recognizes the host's package manager it names the exact
/// command. When it doesn't, it names the packages and says to use the
/// system package manager — because the alternative uvr used to print was
/// an `apt-get` line on hosts that have no apt-get (#226), which is worse
/// than no command at all: the package names were right and the command
/// was the only wrong part.
#[cfg(target_os = "linux")]
fn sysreqs_install_hint(install_cmd_display: &str, packages: &[&str]) -> String {
    if install_cmd_display.is_empty() {
        format!(
            "Install with your system package manager: {}",
            packages.join(" ")
        )
    } else {
        format!("Install with: {install_cmd_display}")
    }
}

#[cfg(target_os = "linux")]
fn pick_sysreqs_installer(packages: &[&str]) -> Option<(String, Vec<String>)> {
    let pkgs: Vec<String> = packages.iter().map(|p| p.to_string()).collect();
    let needs_sudo = !is_effective_root();
    if needs_sudo && which::which("sudo").is_err() {
        return None;
    }

    // No known package manager on PATH: uvr can't run the install and must
    // not name a command that doesn't exist (#226). Callers fall back to
    // naming the packages alone.
    let pm = uvr_core::sysreqs::PackageManager::detect()?;
    let (pkg_mgr, install_args) = (pm.program(), pm.install_args());

    if needs_sudo {
        let mut args = vec![pkg_mgr.to_string()];
        args.extend(install_args.into_iter().map(|s| s.to_string()));
        args.extend(pkgs);
        Some(("sudo".to_string(), args))
    } else {
        let mut args: Vec<String> = install_args.into_iter().map(|s| s.to_string()).collect();
        args.extend(pkgs);
        Some((pkg_mgr.to_string(), args))
    }
}

/// Whether the vendored local rules left part of the check unanswered.
///
/// `pkgs_with_sysreqs` is how many packages in this sync declare a
/// non-empty `SystemRequirements`; `check.local_resolved` is how many of
/// them the local rules matched to at least one system package.
///
/// This is deliberately a *per-package* comparison rather than
/// `local_resolved == 0`. The any-package form silences the warning for
/// a whole sync as soon as a single package resolves: a 40-package
/// Alpine sync where only `xml2` matches a vendored rule would report
/// nothing, implying uvr had checked all 40. `curl`/`openssl`/`xml2`
/// resolve on nearly every distro, so in practice the warning became
/// unreachable. Warn whenever at least one declaring package went
/// unchecked.
///
/// `missing` must still be empty: when something is actually missing,
/// the caller reports that instead, which is strictly more useful than a
/// "the check may be incomplete" note.
#[cfg(target_os = "linux")]
fn local_check_incomplete(
    check: &uvr_core::sysreqs::SysReqsCheck,
    pkgs_with_sysreqs: usize,
) -> bool {
    check.missing.is_empty() && pkgs_with_sysreqs > 0 && check.local_resolved < pkgs_with_sysreqs
}

/// Base `PATH` for rule commands that run as root. Mirrors the default
/// `secure_path` shipped in `/etc/sudoers` on Debian/Ubuntu, Fedora/RHEL
/// and Alpine, so a rule command sees the same search path it would have
/// seen under plain `sudo`. Only ever extended with the R bin directory
/// uvr manages — never with the invoking user's `$PATH`.
#[cfg(target_os = "linux")]
const ROOT_SAFE_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// Run a rule's setup/post-install commands via `sh -c`: entries such as
/// `rpm -q epel-release || yum install -y https://...` rely on shell
/// operators, so a direct `Command::new` of the first token would break
/// them.
///
/// Escalates with the same `sudo` rule as `pick_sysreqs_installer`: these
/// commands enable repos and install RPMs/DEBs, which need root just like
/// the package install itself. The caller only reaches this function via
/// the `(true, Some(..))` match arm, where `pick_sysreqs_installer` has
/// already returned `None` (and short-circuited to the `(true, None)`
/// arm instead) whenever `sudo` would be needed but isn't on PATH — so
/// `sudo` is guaranteed to exist here whenever it's needed.
///
/// `r_bin_dir` is the directory holding the R binary this sync is using
/// (`r_binary`'s parent). It is `Some` only for the `post_install`
/// phase: that is the one phase whose commands need R on `PATH` (`R CMD
/// javareconf` for rJava). A uvr-managed R install lives under uvr's own
/// managed directory and is never added to `$PATH`, so that command
/// failed with exit 127 on every uvr-managed R.
///
/// SECURITY — the `PATH` seen by a root shell is built from a fixed,
/// known-safe base ([`ROOT_SAFE_PATH`]), never from the invoking user's
/// `$PATH`. Inheriting `$PATH` into `sudo env PATH=…` would defeat
/// `sudo`'s `secure_path`, which exists precisely to stop a root command
/// resolving binaries out of an unprivileged user's search path: with
/// conda or `~/.local/bin` active, `rpm -q epel-release || yum install
/// -y …` would consult the *user's* `rpm`, and some vendored rules pipe
/// a downloaded script through the user's `curl`, as root. `pre_install`
/// therefore passes no `PATH` override at all, leaving `sudo`'s own
/// `secure_path` in force; `post_install` prepends only the R bin
/// directory, which uvr itself installed, to the safe base.
///
/// `sudo`'s default `env_reset` discards the environment it inherited
/// and rebuilds one from its own policy (`secure_path`, `env_keep`), so
/// setting `PATH` on the `sudo` child via `Command::env` would not
/// reliably survive into the command sudo execs. Hence `sudo env
/// PATH=<path> sh -c <cmd>` when a `PATH` is needed at all: `env` is the
/// program sudo execs (resolved via `secure_path`, so it's found
/// regardless of the sanitised `PATH`), and setting a variable via
/// `env`'s own argv is not subject to `env_keep`/`env_delete` filtering
/// the way an inherited variable would be — it reaches `sh`
/// unconditionally.
///
/// `bail_on_failure` is why `pre_install` and `post_install` are no
/// longer symmetric: a `pre_install` failure (e.g. a repo that didn't
/// enable) means the package install that follows will fail anyway, so
/// failing fast with a clear message is correct. `post_install` runs
/// after the packages are already installed, so a failure there (e.g.
/// `javareconf` still missing a system lib) must not turn an otherwise-
/// successful sync into a failed one — it warns, names the command to
/// re-run, and continues. Do not merge these back into one "just bail"
/// path; that regresses the exact case this feature exists for (rJava +
/// `--install-system-deps`).
#[cfg(target_os = "linux")]
fn run_rule_commands(
    cmds: &[uvr_core::sysreqs::SetupCommand],
    phase: &str,
    r_bin_dir: Option<&std::path::Path>,
    bail_on_failure: bool,
) -> Result<()> {
    let needs_sudo = !is_effective_root();
    // Deliberately NOT `std::env::var("PATH")`: see the security note above.
    let path_env = r_bin_dir.map(|dir| format!("{}:{ROOT_SAFE_PATH}", dir.display()));
    for cmd in cmds.iter().map(|c| &c.command) {
        // stderr: this is the audit line for a privileged command, and it
        // belongs with the disclosure and the prompt that preceded it.
        ui::info_err(format!("Running: {cmd}"));
        let status = if needs_sudo {
            let mut command = std::process::Command::new("sudo");
            if let Some(path) = &path_env {
                command.args(["env", &format!("PATH={path}")]);
            }
            command.args(["sh", "-c", cmd]).status()
        } else {
            let mut command = std::process::Command::new("sh");
            command.arg("-c").arg(cmd);
            if let Some(path) = &path_env {
                command.env("PATH", path);
            }
            command.status()
        }
        .with_context(|| format!("Failed to spawn: {cmd}"))?;
        if !status.success() {
            let code = status.code().unwrap_or(-1);
            if bail_on_failure {
                anyhow::bail!("System dependency {phase} failed (exit {code}): {cmd}");
            }
            ui::warn(format!(
                "System dependency {phase} failed (exit {code}): {cmd}"
            ));
            ui::hint(format!("Run `{cmd}` manually to finish {phase}."));
        }
    }
    Ok(())
}

/// Print the full plan before `confirm_sysreqs_install` asks for consent.
///
/// Every command is listed with two annotations, because a user approving
/// root execution is answering two different questions and the block used
/// to answer neither:
///
/// - **source** — a vendored command is a compile-time constant from the
///   reviewed `vendor/r-system-requirements` snapshot; a `Posit's sysreqs
///   API` one arrived over the network during this sync. On Ubuntu and the
///   RHEL family the API answers, so that is most users.
/// - **note** — what the command actually does. Provenance alone would be
///   actively misleading here: `curl … https://sh.rustup.rs | sh` and
///   `dnf install -y --nogpgcheck https://mirrors.rpmfusion.org/…` are
///   *vendored*, and "vendored" means a human reviewed the rule, not that
///   they vouched for what it does at runtime.
///
/// The closing line says outright that an unannotated command is one uvr
/// recognised no pattern in rather than one it has cleared, so the notes
/// are not read as a whitelist. Everything goes to stderr, where
/// `confirm_sysreqs_install` prompts, so redirecting stdout to a build log
/// cannot separate the consent from what it covers.
///
/// Unconditional: `confirm_sysreqs_install` returns `true` without
/// prompting on a non-TTY, so printing this only when a prompt will appear
/// would leave CI runs with no record of what ran as root.
#[cfg(target_os = "linux")]
fn print_sysreqs_disclosure(
    pre_install: &[uvr_core::sysreqs::SetupCommand],
    install_cmd_display: &str,
    post_install: &[uvr_core::sysreqs::SetupCommand],
) {
    if pre_install.is_empty() && post_install.is_empty() {
        // Nothing but the package-manager command, which the prompt itself
        // names in full — a disclosure block would only repeat it.
        return;
    }
    ui::info_err("The following will run as root:");
    let describe = |cmd: &uvr_core::sysreqs::SetupCommand| {
        ui::bullet_err(&cmd.command);
        ui::sub_err(format!("source: {}", cmd.source.label()));
        let effects = cmd.effects();
        if !effects.is_empty() {
            let notes: Vec<&str> = effects.iter().map(|e| e.label()).collect();
            ui::sub_err(format!("note: {}", notes.join("; ")));
        }
    };
    for cmd in pre_install {
        describe(cmd);
    }
    // uvr builds this one itself from the resolved package names, so it has
    // no rule provenance to report and needs no note.
    ui::bullet_err(install_cmd_display);
    for cmd in post_install {
        describe(cmd);
    }
    ui::note_err(
        "Commands without a note are ones uvr matched no pattern in, not ones it has vetted.",
    );
}

/// Prompt before invoking the system package manager. Same TTY-only
/// pattern as `confirm_library_wipe` — non-interactive sessions
/// (CI, scripts) proceed without prompting since the user opted in via
/// `--install-system-deps` / env var. Default on missed input is "no"
/// so a fat-finger doesn't run `sudo apt-get install` unattended.
#[cfg(target_os = "linux")]
fn confirm_sysreqs_install(cmd: &str) -> Result<bool> {
    use std::io::{self, BufRead, IsTerminal, Write};
    if !io::stdin().is_terminal() {
        return Ok(true);
    }
    eprint!("  Run `{cmd}`? [y/N] ");
    io::stderr().flush().ok();
    let mut line = String::new();
    if io::stdin().lock().read_line(&mut line).is_err() {
        return Ok(false);
    }
    Ok(matches!(
        line.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

/// Prompt before wiping the project library — destructive action that
/// nukes hand-built or pinned-version packages a user may have spent
/// real time on (B-Nilson's case in #85, where Matrix + s2 were custom
/// builds). Skipped when stdin is not a TTY so CI / scripts run as
/// before. The non-interactive default if the user just hits Enter is
/// "no" — losing work to a missed prompt is worse than asking twice.
fn confirm_library_wipe(library: &std::path::Path) -> Result<bool> {
    use std::io::{self, BufRead, IsTerminal, Write};
    if !io::stdin().is_terminal() {
        return Ok(true);
    }
    let count = std::fs::read_dir(library)
        .map(|d| {
            d.flatten()
                .filter(|e| e.file_name() != ".uvr-r-version")
                .count()
        })
        .unwrap_or(0);
    eprint!(
        "  Wipe project library at {} ({count} package(s))? [y/N] ",
        library.display()
    );
    io::stderr().flush().ok();
    let mut line = String::new();
    if io::stdin().lock().read_line(&mut line).is_err() {
        return Ok(false);
    }
    Ok(matches!(
        line.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

/// Major.minor of the R session that invoked uvr, if any. Read from
/// `R_HOME` (set by R when it spawns child processes); used by the sync
/// wipe guard to refuse a destructive rebuild that would strand the
/// calling R session with packages built for a different R (#70).
fn calling_r_minor() -> Option<String> {
    let r_home = std::env::var("R_HOME").ok()?;
    let r_name = if cfg!(windows) { "R.exe" } else { "R" };
    let bin = std::path::PathBuf::from(&r_home).join("bin").join(r_name);
    let ver = uvr_core::r_version::detector::query_r_version(&bin)?;
    Some(r_minor(&ver))
}

/// Path to the per-library sentinel that records which R minor the library
/// was last populated against. Used to detect cross-R-minor reuse (#66).
fn library_sentinel_path(library: &std::path::Path) -> std::path::PathBuf {
    library.join(".uvr-r-version")
}

/// Read the library's R-minor sentinel. Returns `None` when the sentinel is
/// absent (legacy library or fresh sync) or the file is malformed.
fn read_library_r_sentinel(library: &std::path::Path) -> Option<String> {
    let raw = std::fs::read_to_string(library_sentinel_path(library)).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Write the library's R-minor sentinel. Best-effort: failures are swallowed
/// (they only cost us the next-run safety net, not correctness today).
fn write_library_r_sentinel(library: &std::path::Path, minor: &str) {
    let _ = std::fs::create_dir_all(library);
    let _ = std::fs::write(library_sentinel_path(library), format!("{minor}\n"));
}

/// A URL dependency whose file no longer matches uvr.lock (#189): name the
/// URL and say how to accept the change. Other errors pass through.
fn explain_url_checksum_mismatch(
    e: uvr_core::error::UvrError,
    plans: &[PkgPlan<'_>],
) -> anyhow::Error {
    if let uvr_core::error::UvrError::ChecksumMismatch {
        package,
        expected,
        actual,
    } = &e
    {
        let url_plan = plans.iter().find(|p| {
            p.pkg.name == *package && p.pkg.source == uvr_core::lockfile::PackageSource::Url
        });
        if let Some(plan) = url_plan {
            return anyhow::anyhow!(
                "Checksum mismatch for {package}: the file at {url} is {actual}, but uvr.lock \
                 records {expected}. The file changed since it was locked; run `uvr lock --upgrade` if \
                 the change is expected.",
                url = plan.url
            );
        }
    }
    e.into()
}

/// Return the source download URL for a locked package.
/// Prefers the stored `url` field; falls back to reconstructing it.
/// Uses `raw_version` (e.g. `"1.1-3"`) when available so the reconstructed
/// filename matches the actual CRAN tarball (e.g. `scales_1.1-3.tar.gz`).
fn source_url(pkg: &LockedPackage, bioc_release: Option<&str>) -> String {
    if let Some(url) = &pkg.url {
        return url.clone();
    }
    let ver = pkg.raw_version.as_deref().unwrap_or(&pkg.version);
    use uvr_core::lockfile::PackageSource;
    match &pkg.source {
        PackageSource::Cran => format!(
            "https://cran.r-project.org/src/contrib/{}_{}.tar.gz",
            pkg.name, ver
        ),
        PackageSource::Bioconductor => {
            let release = bioc_release.unwrap_or("release");
            format!(
                "https://bioconductor.org/packages/{release}/bioc/src/contrib/{}_{}.tar.gz",
                pkg.name, ver
            )
        }
        // A path package has no URL: its "URL" is the directory, relative to
        // the project root (the install step resolves it).
        PackageSource::Local { ref path } => path.clone(),
        // Forgejo, GitLab, GitHub, and URL always have `url` populated by
        // the resolver; the
        // `if let Some(url) ...` guard at the top of this function takes
        // the URL straight from `pkg.url`. If we reach this arm with no
        // URL, something earlier mis-resolved; return empty and let the
        // sync surface a clear download error.
        PackageSource::Forgejo { .. }
        | PackageSource::Gitlab { .. }
        | PackageSource::GitHub
        | PackageSource::Url => String::new(),
        // A `git::` package locks no `url`: the downloader fetches the
        // locked commit from the clone URL (#190).
        PackageSource::Git { url } => url.clone(),
        PackageSource::Custom { .. } => {
            // Custom repo packages should always have a stored URL from resolution.
            // Fall back to empty if somehow missing.
            String::new()
        }
    }
}

/// The note before a source build where no package has a binary. A P3M index
/// with packages means that the repo exists but lacks the locked versions, for
/// example because a newer release replaced them in the index (#272).
fn source_build_hint(
    distro: &str,
    r_minor: &str,
    count: usize,
    p3m_index_available: bool,
) -> String {
    if p3m_index_available {
        format!(
            "  i  No binary for the locked version of {count} package(s) on {distro}, \
             R {r_minor}; compiling from source. This can take many minutes."
        )
    } else {
        format!(
            "  i  No binary repo for {distro} on R {r_minor}; compiling {count} package(s) \
             from source."
        )
    }
}

/// Shorten a build output line for the progress bar. All compiler lines of a
/// package start with the same long prefix of flags, so show the source file. Any
/// other line is short or is best known by its start.
fn shorten_build_line(line: &str) -> String {
    const MAX_CHARS: usize = 50;
    const SOURCE_EXTENSIONS: [&str; 10] =
        ["c", "cc", "cpp", "cxx", "f", "f90", "f95", "m", "mm", "s"];

    let tokens: Vec<&str> = line.split_whitespace().collect();
    let source = tokens.contains(&"-c").then(|| {
        tokens.iter().rev().find(|token| {
            std::path::Path::new(token)
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| SOURCE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
        })
    });
    match source.flatten() {
        Some(source) => {
            let skip = source.chars().count().saturating_sub(MAX_CHARS);
            source.chars().skip(skip).collect()
        }
        None => line.chars().take(MAX_CHARS).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uvr_core::lockfile::{LockedPackage, Lockfile, PackageSource, RVersionPin};

    // Env-var manipulation must be serialised across the process — Rust
    // tests run in parallel by default and `set_var` is global. Using a
    // mutex per the standard idiom; one test for every accepted/rejected
    // value to avoid the consolidated-test panic-leak issue from PR #79.
    #[cfg(target_os = "linux")]
    static SYSREQS_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[cfg(target_os = "linux")]
    fn with_sysreqs_env<F: FnOnce()>(value: Option<&str>, f: F) {
        let _guard = SYSREQS_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = std::env::var("UVR_INSTALL_SYSREQS").ok();
        match value {
            Some(v) => std::env::set_var("UVR_INSTALL_SYSREQS", v),
            None => std::env::remove_var("UVR_INSTALL_SYSREQS"),
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        match prev {
            Some(v) => std::env::set_var("UVR_INSTALL_SYSREQS", v),
            None => std::env::remove_var("UVR_INSTALL_SYSREQS"),
        }
        if let Err(e) = result {
            std::panic::resume_unwind(e);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_partially_resolved_local_check_still_warns() {
        use uvr_core::sysreqs::SysReqsCheck;

        // The case an `== 0` gate silently swallowed: 40 packages declare
        // `SystemRequirements`, the vendored rules match exactly one of them
        // (`xml2` on Alpine), and the other 39 were never checked. Staying
        // quiet here implies uvr checked all 40.
        let one_of_forty = SysReqsCheck {
            local_resolved: 1,
            ..Default::default()
        };
        assert!(local_check_incomplete(&one_of_forty, 40));

        // Every declaring package resolved: nothing was skipped, so an empty
        // `missing` is a genuine pass (the Alpine false positive in #30).
        let all_resolved = SysReqsCheck {
            local_resolved: 40,
            ..Default::default()
        };
        assert!(!local_check_incomplete(&all_resolved, 40));

        // No package declares anything: there was no check to perform.
        assert!(!local_check_incomplete(&SysReqsCheck::default(), 0));

        // Something is actually missing — the caller reports the packages
        // instead, which supersedes any "check may be incomplete" note.
        let with_missing = SysReqsCheck {
            local_resolved: 1,
            missing: std::collections::HashMap::from([("sf".to_string(), Vec::new())]),
            ..Default::default()
        };
        assert!(!local_check_incomplete(&with_missing, 40));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn project_system_requirements_become_a_local_rules_query() {
        let project = |toml: &str| Project {
            root: PathBuf::from("/nonexistent"),
            manifest: toml.parse().unwrap(),
            manifest_source: uvr_core::project::ManifestSource::Toml,
        };

        let query = project_sysreq_query(&project(
            "[project]\nname = \"terra\"\nsystem_requirements = \"GDAL, PROJ\"\n",
        ))
        .unwrap();
        assert_eq!(query.name, "terra");
        assert_eq!(query.system_requirements.as_deref(), Some("GDAL, PROJ"));
        assert!(query.bioc, "the project name is no CRAN identity");

        let query = project_sysreq_query(&project(
            "[project]\nname = \"\"\nsystem_requirements = \"hdf5\"\n",
        ))
        .unwrap();
        assert_eq!(query.name, "project");

        assert!(project_sysreq_query(&project("[project]\nname = \"t\"\n")).is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sysreqs_install_enabled_accepts_truthy_values() {
        for v in ["1", "true", "yes", "TRUE", "YES"] {
            with_sysreqs_env(Some(v), || {
                assert!(sysreqs_install_enabled(), "expected truthy for {v:?}");
            });
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sysreqs_install_enabled_rejects_other_values() {
        for v in ["", "0", "false", "no", "True", "off", "anything"] {
            with_sysreqs_env(Some(v), || {
                assert!(!sysreqs_install_enabled(), "expected falsy for {v:?}");
            });
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sysreqs_install_enabled_default_is_false() {
        with_sysreqs_env(None, || {
            assert!(!sysreqs_install_enabled());
        });
    }

    #[test]
    fn r_minor_three_component() {
        assert_eq!(r_minor("4.4.2"), "4.4");
    }

    #[test]
    fn library_sentinel_roundtrip() {
        let tmp = tempfile::TempDir::new().unwrap();
        let lib = tmp.path().join("library");
        assert!(read_library_r_sentinel(&lib).is_none());
        write_library_r_sentinel(&lib, "4.5");
        assert_eq!(read_library_r_sentinel(&lib).as_deref(), Some("4.5"));
        // Overwriting reflects the new value.
        write_library_r_sentinel(&lib, "4.6");
        assert_eq!(read_library_r_sentinel(&lib).as_deref(), Some("4.6"));
    }

    #[test]
    fn library_sentinel_handles_whitespace() {
        let tmp = tempfile::TempDir::new().unwrap();
        let lib = tmp.path().join("library");
        std::fs::create_dir_all(&lib).unwrap();
        std::fs::write(library_sentinel_path(&lib), "  4.5\n\n").unwrap();
        assert_eq!(read_library_r_sentinel(&lib).as_deref(), Some("4.5"));
    }

    #[test]
    fn library_sentinel_empty_returns_none() {
        let tmp = tempfile::TempDir::new().unwrap();
        let lib = tmp.path().join("library");
        std::fs::create_dir_all(&lib).unwrap();
        std::fs::write(library_sentinel_path(&lib), "").unwrap();
        assert!(read_library_r_sentinel(&lib).is_none());
    }

    #[test]
    fn r_minor_two_component() {
        assert_eq!(r_minor("4.4"), "4.4");
    }

    #[test]
    fn r_minor_single_component() {
        assert_eq!(r_minor("4"), "4");
    }

    #[test]
    fn looks_like_version_valid() {
        assert!(looks_like_version("4.5.3"));
        assert!(looks_like_version("4.4"));
        assert!(looks_like_version("3.6.3"));
    }

    #[test]
    fn looks_like_version_invalid() {
        assert!(!looks_like_version(""));
        assert!(!looks_like_version(">=4.0.0"));
        assert!(!looks_like_version("*"));
    }

    #[test]
    fn a_missing_library_is_created_before_installing() {
        // A fresh clone has no `.uvr/` (it is gitignored), and `uvr add`
        // installs without `uvr sync`'s setup: the library must be created
        // here, or R CMD INSTALL fails with "cannot cd to directory".
        let temp = tempfile::TempDir::new().unwrap();
        uvr_core::manifest::Manifest::new("fresh", None)
            .write(&temp.path().join("uvr.toml"))
            .unwrap();
        let project = Project::find(temp.path()).unwrap();
        assert!(!project.library_path().exists());
        assert_eq!(
            prepare_library(&project, None).unwrap(),
            project.library_path()
        );
        assert!(project.library_path().is_dir());
        assert!(temp.path().join(".uvr").join(".gitignore").is_file());

        let other = temp.path().join("elsewhere").join("lib");
        assert_eq!(prepare_library(&project, Some(&other)).unwrap(), other);
        assert!(other.is_dir());
    }

    #[test]
    fn frozen_lock_ignores_new_registry_releases_but_detects_manifest_changes() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("uvr.toml");
        let mut manifest = uvr_core::manifest::Manifest::new("research", None);
        manifest.add_dep(
            "rlang".into(),
            uvr_core::manifest::DependencySpec::Version("*".into()),
            false,
        );
        manifest.write(&path).unwrap();
        let mut project = Project::find(temp.path()).unwrap();
        let lock = Lockfile {
            manifest_fingerprint: Some(manifest.lock_fingerprint().unwrap()),
            r: RVersionPin {
                version: "*".into(),
                bioc_version: None,
                resolved_as_of: None,
            },
            packages: vec![locked_pkg(
                "rlang",
                "1.1.6",
                "https://cran.example/rlang.tar.gz",
            )],
        };
        // No registry lookup occurs, so the lock remains valid even when
        // the current registry offers a newer rlang release.
        validate_frozen_lock(&project, &lock).unwrap();
        project.manifest.project.description = Some("updated notes".into());
        validate_frozen_lock(&project, &lock).unwrap();
        project.manifest.add_dep(
            "jsonlite".into(),
            uvr_core::manifest::DependencySpec::default(),
            false,
        );
        assert!(validate_frozen_lock(&project, &lock).is_err());
    }

    #[test]
    fn frozen_lock_accepts_a_path_package_and_detects_a_changed_path() {
        let temp = tempfile::TempDir::new().unwrap();
        let path_dep = |path: &str| {
            uvr_core::manifest::DependencySpec::Detailed(uvr_core::manifest::DetailedDep {
                path: Some(path.into()),
                ..Default::default()
            })
        };
        let mut manifest = uvr_core::manifest::Manifest::new("research", None);
        manifest.add_dep("mypkg".into(), path_dep("../mypkg"), false);
        manifest.write(&temp.path().join("uvr.toml")).unwrap();
        let mut project = Project::find(temp.path()).unwrap();
        let mut lock = lockfile_with(&[]);
        lock.packages.push(local_locked("mypkg", "../mypkg"));
        // A legacy lock (no fingerprint) is checked against the manifest path.
        lock.manifest_fingerprint = None;
        validate_frozen_lock(&project, &lock).unwrap();
        lock.manifest_fingerprint = Some(manifest.lock_fingerprint().unwrap());
        validate_frozen_lock(&project, &lock).unwrap();

        project
            .manifest
            .add_dep("mypkg".into(), path_dep("../other"), false);
        assert!(validate_frozen_lock(&project, &lock).is_err());
        lock.manifest_fingerprint = None;
        let err = validate_frozen_lock(&project, &lock).unwrap_err();
        assert!(err.to_string().contains("path source"), "{err}");
    }

    #[test]
    fn frozen_lock_date_must_match_a_manifest_date() {
        // #194: a lock dated by `uvr lock --exclude-newer` is current while
        // uvr.toml names no date, as a `--resolution` lock is. Once uvr.toml
        // names one, the lock must have been resolved at that date.
        let temp = tempfile::TempDir::new().unwrap();
        let mut manifest = uvr_core::manifest::Manifest::new("research", None);
        manifest.add_dep(
            "rlang".into(),
            uvr_core::manifest::DependencySpec::Version("*".into()),
            false,
        );
        let check = |manifest: &uvr_core::manifest::Manifest, as_of: Option<&str>| {
            // A new file each time: `write` keeps an existing uvr.toml's
            // `[resolution]`, which no command edits.
            let path = temp.path().join("uvr.toml");
            let _ = std::fs::remove_file(&path);
            manifest.write(&path).unwrap();
            let project = Project::find(temp.path()).unwrap();
            let lock = Lockfile {
                manifest_fingerprint: Some(manifest.lock_fingerprint().unwrap()),
                r: RVersionPin {
                    version: "*".into(),
                    bioc_version: None,
                    resolved_as_of: as_of.map(str::to_string),
                },
                packages: vec![locked_pkg(
                    "rlang",
                    "1.1.6",
                    "https://cran.example/rlang.tar.gz",
                )],
            };
            validate_frozen_lock(&project, &lock)
        };
        check(&manifest, None).unwrap();
        check(&manifest, Some("2024-01-01")).unwrap();

        manifest.resolution = Some(uvr_core::manifest::ResolutionConfig {
            exclude_newer: Some("2024-01-01".into()),
            ..Default::default()
        });
        check(&manifest, Some("2024-01-01")).unwrap();
        for other in [None, Some("2023-06-01")] {
            let err = check(&manifest, other).unwrap_err();
            assert!(err.to_string().contains("as of 2024-01-01"), "{err}");
        }
    }

    #[test]
    fn legacy_frozen_lock_checks_roots_without_network() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("uvr.toml");
        let mut manifest = uvr_core::manifest::Manifest::new("research", None);
        manifest.add_dep(
            "rlang".into(),
            uvr_core::manifest::DependencySpec::Version(">=1.0".into()),
            false,
        );
        manifest.write(&path).unwrap();
        let project = Project::find(temp.path()).unwrap();
        let lock = Lockfile {
            manifest_fingerprint: None,
            r: RVersionPin {
                version: "*".into(),
                bioc_version: None,
                resolved_as_of: None,
            },
            packages: vec![locked_pkg(
                "rlang",
                "1.1.6",
                "https://cran.example/rlang.tar.gz",
            )],
        };
        validate_frozen_lock(&project, &lock).unwrap();
        let mut missing = lock.clone();
        missing.packages.clear();
        assert!(validate_frozen_lock(&project, &missing).is_err());
    }

    #[test]
    fn matching_fingerprint_does_not_accept_a_broken_graph_or_dev_flags() {
        let temp = tempfile::TempDir::new().unwrap();
        let mut manifest = uvr_core::manifest::Manifest::new("test", None);
        manifest.add_dep(
            "rlang".into(),
            uvr_core::manifest::DependencySpec::default(),
            false,
        );
        manifest.write(&temp.path().join("uvr.toml")).unwrap();
        let project = Project::find(temp.path()).unwrap();
        let mut lock = Lockfile {
            manifest_fingerprint: Some(manifest.lock_fingerprint().unwrap()),
            r: RVersionPin {
                version: "*".into(),
                bioc_version: None,
                resolved_as_of: None,
            },
            packages: vec![locked_pkg(
                "rlang",
                "1.1.6",
                "https://cran.example/rlang.tar.gz",
            )],
        };
        lock.packages[0].requires.push("missing".into());
        assert!(validate_frozen_lock(&project, &lock).is_err());
        lock.packages[0].requires.clear();
        lock.packages[0].dev = true;
        assert!(validate_frozen_lock(&project, &lock).is_err());
        lock.packages[0].dev = false;
        lock.packages.push(lock.packages[0].clone());
        assert!(validate_frozen_lock(&project, &lock).is_err());
    }

    #[test]
    fn frozen_lock_accepts_an_inline_git_ref() {
        // The lock records the clone URL without the `@ref` that
        // `git = "git::<url>@<ref>"` carries inline.
        for (git, rev) in [
            ("git::https://example.org/demo.git@v1", None),
            ("git::https://example.org/demo.git", Some("v1")),
        ] {
            let temp = tempfile::TempDir::new().unwrap();
            let mut manifest = uvr_core::manifest::Manifest::new("test", None);
            manifest.add_dep(
                "demo".into(),
                uvr_core::manifest::DependencySpec::Detailed(uvr_core::manifest::DetailedDep {
                    git: Some(git.into()),
                    rev: rev.map(Into::into),
                    ..Default::default()
                }),
                false,
            );
            manifest.write(&temp.path().join("uvr.toml")).unwrap();
            let project = Project::find(temp.path()).unwrap();
            let mut pkg = locked_pkg("demo", "1.0.0", "https://example.org/demo.git");
            pkg.url = None;
            pkg.source = PackageSource::Git {
                url: "https://example.org/demo.git".into(),
            };
            pkg.checksum = Some(format!("git:{}", "a".repeat(40)));
            let lock = Lockfile {
                manifest_fingerprint: Some(manifest.lock_fingerprint().unwrap()),
                r: RVersionPin {
                    version: "*".into(),
                    bioc_version: None,
                    resolved_as_of: None,
                },
                packages: vec![pkg],
            };
            validate_frozen_lock(&project, &lock).unwrap_or_else(|e| panic!("{git}: {e}"));
        }
    }

    #[test]
    fn legacy_lock_rejects_a_changed_bioconductor_release() {
        let temp = tempfile::TempDir::new().unwrap();
        let mut manifest = uvr_core::manifest::Manifest::new("test", None);
        manifest.project.bioc_version = Some("3.22".into());
        manifest.add_dep(
            "S4Vectors".into(),
            uvr_core::manifest::DependencySpec::Detailed(uvr_core::manifest::DetailedDep {
                bioc: Some(true),
                ..Default::default()
            }),
            false,
        );
        manifest.write(&temp.path().join("uvr.toml")).unwrap();
        let project = Project::find(temp.path()).unwrap();
        let mut pkg = locked_pkg(
            "S4Vectors",
            "0.46.0",
            "https://bioconductor.org/packages/3.21/bioc/src/contrib/S4Vectors_0.46.0.tar.gz",
        );
        pkg.source = PackageSource::Bioconductor;
        let lock = Lockfile {
            manifest_fingerprint: None,
            r: RVersionPin {
                version: "*".into(),
                bioc_version: Some("3.21".into()),
                resolved_as_of: None,
            },
            packages: vec![pkg],
        };
        assert!(validate_frozen_lock(&project, &lock).is_err());
    }

    /// A project whose CRAN dependency `cranpkg` imports the Bioconductor
    /// package `biocdep`.
    fn transitive_bioc_project(
        temp: &tempfile::TempDir,
        bioc_version: Option<&str>,
    ) -> (Project, Lockfile) {
        let mut manifest = uvr_core::manifest::Manifest::new("test", None);
        manifest.project.bioc_version = bioc_version.map(Into::into);
        manifest.add_dep(
            "cranpkg".into(),
            uvr_core::manifest::DependencySpec::Version("*".into()),
            false,
        );
        manifest.write(&temp.path().join("uvr.toml")).unwrap();
        let project = Project::find(temp.path()).unwrap();
        let mut cranpkg = locked_pkg("cranpkg", "1.0.0", "https://cran.example/cranpkg.tar.gz");
        cranpkg.requires = vec!["biocdep".into()];
        let mut biocdep = locked_pkg("biocdep", "2.0.0", "https://bioc.example/biocdep.tar.gz");
        biocdep.source = PackageSource::Bioconductor;
        let lock = Lockfile {
            manifest_fingerprint: Some(manifest.lock_fingerprint().unwrap()),
            r: RVersionPin {
                version: "*".into(),
                bioc_version: Some("3.22".into()),
                resolved_as_of: None,
            },
            packages: vec![cranpkg, biocdep],
        };
        (project, lock)
    }

    #[test]
    fn frozen_lock_accepts_a_transitive_bioconductor_package() {
        let temp = tempfile::TempDir::new().unwrap();
        let (project, lock) = transitive_bioc_project(&temp, Some("3.22"));
        validate_frozen_lock(&project, &lock).unwrap();
    }

    #[test]
    fn frozen_lock_checks_the_release_of_a_transitive_bioconductor_package() {
        let temp = tempfile::TempDir::new().unwrap();
        let (project, mut lock) = transitive_bioc_project(&temp, Some("3.22"));
        lock.manifest_fingerprint = None;
        lock.r.bioc_version = Some("3.21".into());
        assert!(validate_frozen_lock(&project, &lock)
            .unwrap_err()
            .to_string()
            .contains("Bioconductor release differs"));
    }

    #[test]
    fn frozen_lock_accepts_a_direct_bioconductor_package_without_bioc() {
        // `uvr lock` resolves a direct dependency without `bioc = true` from
        // Bioconductor once the index is loaded, so `--frozen` must accept it.
        let temp = tempfile::TempDir::new().unwrap();
        let (project, mut lock) = transitive_bioc_project(&temp, None);
        lock.packages[0].source = PackageSource::Bioconductor;
        validate_frozen_lock(&project, &lock).unwrap();
    }

    #[test]
    fn legacy_git_locks_need_migration_but_fingerprinted_locks_use_the_commit() {
        let temp = tempfile::TempDir::new().unwrap();
        let mut manifest = uvr_core::manifest::Manifest::new("test", None);
        manifest.add_dep(
            "rlang".into(),
            uvr_core::manifest::DependencySpec::Detailed(uvr_core::manifest::DetailedDep {
                git: Some("o/r".into()),
                rev: Some("main".into()),
                ..Default::default()
            }),
            false,
        );
        manifest.write(&temp.path().join("uvr.toml")).unwrap();
        let project = Project::find(temp.path()).unwrap();
        let mut lock = Lockfile {
            manifest_fingerprint: None,
            r: RVersionPin {
                version: "*".into(),
                bioc_version: None,
                resolved_as_of: None,
            },
            packages: vec![nested_locked("rlang", NESTED_SHA, None)],
        };
        assert!(validate_frozen_lock(&project, &lock)
            .unwrap_err()
            .to_string()
            .contains("legacy lockfile"));
        lock.manifest_fingerprint = Some(manifest.lock_fingerprint().unwrap());
        validate_frozen_lock(&project, &lock).unwrap();
    }

    #[test]
    fn frozen_lock_validates_four_part_constraints_and_overrides() {
        let make_lock = |manifest: &uvr_core::manifest::Manifest| Lockfile {
            manifest_fingerprint: Some(manifest.lock_fingerprint().unwrap()),
            r: RVersionPin {
                version: "*".into(),
                bioc_version: None,
                resolved_as_of: None,
            },
            packages: vec![LockedPackage {
                name: "data.table".into(),
                version: "1.18.6-4.1".into(),
                raw_version: Some("1.18.6.1".into()),
                source: PackageSource::Cran,
                checksum: None,
                url: Some(
                    "https://cran.r-project.org/src/contrib/data.table_1.18.6.1.tar.gz".into(),
                ),
                requires: vec![],
                system_requirements: None,
                subdirectory: None,
                dev: false,
            }],
        };

        // Exact 4-part constraint must match locked `1.18.6-4.1` (regression for #342).
        let temp = tempfile::TempDir::new().unwrap();
        std::fs::write(
            temp.path().join("uvr.toml"),
            "[project]\nname = \"test\"\n\n[dependencies]\n\"data.table\" = \"==1.18.6.1\"\n",
        )
        .unwrap();
        let project = Project::find(temp.path()).unwrap();
        validate_frozen_lock(&project, &make_lock(&project.manifest)).unwrap();

        // A different 4-part exact pin (`==1.18.6.2`) must fail.
        let temp = tempfile::TempDir::new().unwrap();
        std::fs::write(
            temp.path().join("uvr.toml"),
            "[project]\nname = \"test\"\n\n[dependencies]\n\"data.table\" = \"==1.18.6.2\"\n",
        )
        .unwrap();
        let project = Project::find(temp.path()).unwrap();
        assert!(validate_frozen_lock(&project, &make_lock(&project.manifest)).is_err());

        // Override for a 4-part version must match locked `1.18.6-4.1` and reject `1.18.6.2`.
        let temp = tempfile::TempDir::new().unwrap();
        std::fs::write(
            temp.path().join("uvr.toml"),
            "[project]\nname = \"test\"\n\n[dependencies]\n\"data.table\" = \"*\"\n\n[override-dependencies]\n\"data.table\" = \"1.18.6.1\"\n",
        )
        .unwrap();
        let project = Project::find(temp.path()).unwrap();
        validate_frozen_lock(&project, &make_lock(&project.manifest)).unwrap();

        let temp = tempfile::TempDir::new().unwrap();
        std::fs::write(
            temp.path().join("uvr.toml"),
            "[project]\nname = \"test\"\n\n[dependencies]\n\"data.table\" = \"*\"\n\n[override-dependencies]\n\"data.table\" = \"1.18.6.2\"\n",
        )
        .unwrap();
        let project = Project::find(temp.path()).unwrap();
        assert!(validate_frozen_lock(&project, &make_lock(&project.manifest)).is_err());
    }

    #[test]
    fn source_url_cran() {
        let pkg = LockedPackage {
            name: "jsonlite".into(),
            version: "1.8.8".into(),
            raw_version: None,
            source: PackageSource::Cran,
            checksum: None,
            requires: vec![],
            url: None,
            system_requirements: None,
            dev: false,
            subdirectory: None,
        };
        let url = source_url(&pkg, None);
        assert_eq!(
            url,
            "https://cran.r-project.org/src/contrib/jsonlite_1.8.8.tar.gz"
        );
    }

    #[test]
    fn source_url_uses_raw_version() {
        let pkg = LockedPackage {
            name: "scales".into(),
            version: "1.1.3".into(),
            raw_version: Some("1.1-3".into()),
            source: PackageSource::Cran,
            checksum: None,
            requires: vec![],
            url: None,
            system_requirements: None,
            dev: false,
            subdirectory: None,
        };
        let url = source_url(&pkg, None);
        assert!(url.contains("scales_1.1-3.tar.gz"));
    }

    #[test]
    fn source_url_prefers_stored_url() {
        let pkg = LockedPackage {
            name: "jsonlite".into(),
            version: "1.8.8".into(),
            raw_version: None,
            source: PackageSource::Cran,
            checksum: None,
            requires: vec![],
            url: Some("https://custom-mirror.org/jsonlite.tar.gz".into()),
            system_requirements: None,
            dev: false,
            subdirectory: None,
        };
        let url = source_url(&pkg, None);
        assert_eq!(url, "https://custom-mirror.org/jsonlite.tar.gz");
    }

    #[test]
    fn source_url_bioconductor() {
        let pkg = LockedPackage {
            name: "DESeq2".into(),
            version: "1.42.0".into(),
            raw_version: None,
            source: PackageSource::Bioconductor,
            checksum: None,
            requires: vec![],
            url: None,
            system_requirements: None,
            dev: false,
            subdirectory: None,
        };
        let url = source_url(&pkg, Some("3.20"));
        assert!(url.contains("bioconductor.org"));
        assert!(url.contains("3.20"));
        assert!(url.contains("DESeq2_1.42.0.tar.gz"));
    }

    #[test]
    fn source_url_github_empty() {
        let pkg = LockedPackage {
            name: "mypkg".into(),
            version: "0.1.0".into(),
            raw_version: None,
            source: PackageSource::GitHub,
            checksum: None,
            requires: vec![],
            url: None,
            system_requirements: None,
            dev: false,
            subdirectory: None,
        };
        assert!(source_url(&pkg, None).is_empty());
    }

    #[test]
    fn is_installed_check() {
        let dir = tempfile::TempDir::new().unwrap();
        let pkg = LockedPackage {
            name: "jsonlite".into(),
            version: "1.8.8".into(),
            raw_version: None,
            source: PackageSource::Cran,
            checksum: None,
            requires: vec![],
            url: None,
            system_requirements: None,
            dev: false,
            subdirectory: None,
        };

        // Not installed
        assert!(!is_installed(&pkg, dir.path()));

        // Create dir without DESCRIPTION → not installed
        std::fs::create_dir_all(dir.path().join("jsonlite")).unwrap();
        assert!(!is_installed(&pkg, dir.path()));

        // Create DESCRIPTION with matching version → installed
        std::fs::write(
            dir.path().join("jsonlite").join("DESCRIPTION"),
            "Package: jsonlite\nVersion: 1.8.8\n",
        )
        .unwrap();
        assert!(is_installed(&pkg, dir.path()));

        // Wrong version → not installed
        std::fs::write(
            dir.path().join("jsonlite").join("DESCRIPTION"),
            "Package: jsonlite\nVersion: 1.7.0\n",
        )
        .unwrap();
        assert!(!is_installed(&pkg, dir.path()));

        // Dash version in DESCRIPTION matches normalized lockfile version
        let dash_pkg = LockedPackage {
            name: "scales".into(),
            version: "1.1.3".into(), // normalized
            raw_version: Some("1.1-3".into()),
            source: PackageSource::Cran,
            checksum: None,
            requires: vec![],
            url: None,
            system_requirements: None,
            dev: false,
            subdirectory: None,
        };
        std::fs::create_dir_all(dir.path().join("scales")).unwrap();
        std::fs::write(
            dir.path().join("scales").join("DESCRIPTION"),
            "Package: scales\nVersion: 1.1-3\n",
        )
        .unwrap();
        assert!(is_installed(&dash_pkg, dir.path()));

        // Dash version without raw_version still matches via normalization
        let dash_pkg_no_raw = LockedPackage {
            name: "scales".into(),
            version: "1.1.3".into(),
            raw_version: None,
            source: PackageSource::Cran,
            checksum: None,
            requires: vec![],
            url: None,
            system_requirements: None,
            dev: false,
            subdirectory: None,
        };
        assert!(is_installed(&dash_pkg_no_raw, dir.path()));
    }

    use uvr_core::r_version::downloader::HostTriple;
    use uvr_core::registry::cran::{parse_built, parse_packages_gz, CranRegistry};

    /// DESCRIPTION metadata as `inspect_tarball` reports it; `built` is the
    /// raw `Built:` value, `None` for a line that is absent.
    fn meta(built: Option<&str>, pure_r: bool) -> TarballMeta {
        TarballMeta {
            built: built.and_then(parse_built),
            has_built_field: built.is_some(),
            pure_r,
            ..Default::default()
        }
    }

    const MUSL_BUILT: &str = "R 4.5.0; x86_64-pc-linux-musl; 2025-01-15; unix";
    const GNU_BUILT: &str = "R 4.5.0; x86_64-pc-linux-gnu; 2025-01-15; unix";

    #[test]
    fn classify_binary_url_source_tarball_builds_from_source() {
        // #225: P3M served xml2's source tarball at the binary URL.
        let host = musl_host();
        let src = meta(None, false);
        assert_eq!(
            classify_download(true, Some(&src), &host, "4.5"),
            InstallKind::Source
        );
        let pure = meta(None, true);
        assert_eq!(
            classify_download(true, Some(&pure), &host, "4.5"),
            InstallKind::PureR
        );
    }

    #[test]
    fn classify_binary_url_keeps_binary_unless_built_is_absent() {
        let host = musl_host();
        // Built: for this host, for another host, and one uvr can't parse:
        // none of them proves source, so a binary URL stays binary.
        for built in [MUSL_BUILT, GNU_BUILT, "garbage"] {
            let m = meta(Some(built), true);
            assert_eq!(
                classify_download(true, Some(&m), &host, "4.5"),
                InstallKind::Binary,
                "{built}"
            );
        }
        // No DESCRIPTION found (a Windows zip, an odd layout).
        assert_eq!(
            classify_download(true, None, &host, "4.5"),
            InstallKind::Binary
        );
    }

    #[test]
    fn classify_source_url_sniffs_for_a_host_binary() {
        let host = musl_host();
        let own = meta(Some(MUSL_BUILT), false);
        assert_eq!(
            classify_download(false, Some(&own), &host, "4.5"),
            InstallKind::Binary
        );
        let other = meta(Some(GNU_BUILT), true);
        assert_eq!(
            classify_download(false, Some(&other), &host, "4.5"),
            InstallKind::PureR
        );
        assert_eq!(
            classify_download(false, None, &host, "4.5"),
            InstallKind::Source
        );
    }

    /// A real `<pkg>.tar.gz` laid out the way `R CMD build` does, with
    /// DESCRIPTION not the first entry.
    fn write_pkg_tarball(dir: &std::path::Path, pkg: &str, description: &[u8]) -> PathBuf {
        let path = dir.join(format!("{pkg}.tar.gz"));
        let mut enc = flate2::write::GzEncoder::new(
            std::fs::File::create(&path).unwrap(),
            flate2::Compression::default(),
        );
        {
            let mut builder = tar::Builder::new(&mut enc);
            for (name, body) in [
                (format!("{pkg}/src/init.c"), &b"int x;\n"[..]),
                (format!("{pkg}/DESCRIPTION"), description),
            ] {
                let mut h = tar::Header::new_gnu();
                h.set_path(name).unwrap();
                h.set_size(body.len() as u64);
                h.set_mode(0o644);
                h.set_cksum();
                builder.append(&h, body).unwrap();
            }
            builder.finish().unwrap();
        }
        enc.finish().unwrap();
        path
    }

    #[test]
    fn classify_real_source_tarball_from_binary_url() {
        // End to end through `inspect_tarball`, no `Built:` line.
        let dir = tempfile::TempDir::new().unwrap();
        let path = write_pkg_tarball(
            dir.path(),
            "xml2",
            b"Package: xml2\nVersion: 1.6.0\nNeedsCompilation: yes\n\
              SystemRequirements: libxml2: libxml2-dev (deb)\n",
        );
        let m = inspect_tarball(&path, "xml2").unwrap();
        assert_eq!(
            classify_download(true, Some(&m), &musl_host(), "4.5"),
            InstallKind::Source
        );
        // The sysreqs pre-check reads the same tarball, so the re-routed
        // build is still checked for libxml2.
        assert!(m.system_requirements.unwrap().contains("libxml2"));
    }

    #[test]
    fn classify_real_latin1_tarballs() {
        // A latin1 byte in DESCRIPTION must not hide `Built:` and send a
        // real binary to a source build, nor turn source into binary.
        let dir = tempfile::TempDir::new().unwrap();
        let host = musl_host();
        let bin = write_pkg_tarball(
            dir.path(),
            "bin",
            b"Package: bin\nAuthor: Fran\xe7ois\nNeedsCompilation: yes\n\
              Built: R 4.5.0; x86_64-pc-linux-musl; 2025-01-15; unix\n",
        );
        let m = inspect_tarball(&bin, "bin").unwrap();
        assert!(m.has_built_field);
        assert_eq!(
            classify_download(true, Some(&m), &host, "4.5"),
            InstallKind::Binary
        );
        let src = write_pkg_tarball(
            dir.path(),
            "src",
            b"Package: src\nAuthor: Fran\xe7ois\nNeedsCompilation: yes\n",
        );
        let m = inspect_tarball(&src, "src").unwrap();
        assert_eq!(
            classify_download(true, Some(&m), &host, "4.5"),
            InstallKind::Source
        );
    }

    fn musl_host() -> HostTriple {
        HostTriple {
            arch: "x86_64".into(),
            vendor: "pc".into(),
            os: "linux".into(),
            abi: "musl".into(),
        }
    }

    fn fake_installed_pkg(library: &std::path::Path, name: &str, version: &str) {
        let pkg = library.join(name);
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(
            pkg.join("DESCRIPTION"),
            format!("Package: {name}\nVersion: {version}\n"),
        )
        .unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn present_packages_take_system_requirements_from_the_installed_description() {
        let tmp = tempfile::tempdir().unwrap();
        let units = tmp.path().join("units");
        std::fs::create_dir_all(&units).unwrap();
        // Wrapped across lines like terra's, and Latin-1 elsewhere.
        std::fs::write(
            units.join("DESCRIPTION"),
            b"Package: units\nVersion: 1.0-1\nAuthor: Ren\xe9\nSystemRequirements: udunits-2,\n    libxml2\n",
        )
        .unwrap();
        fake_installed_pkg(tmp.path(), "cli", "3.6.5");

        // A blank lockfile value falls back to the DESCRIPTION.
        let mut units_pkg = locked_pkg("units", "1.0-1", "");
        units_pkg.system_requirements = Some("  ".into());
        let cli_pkg = locked_pkg("cli", "3.6.5", "");
        let mut declared = locked_pkg("xml2", "1.4.0", "");
        declared.system_requirements = Some("libxml2".into());
        let mut bioc = locked_pkg("Rhtslib", "3.4.0", "");
        bioc.source = PackageSource::Bioconductor;

        let queries = present_sysreq_queries(&[&units_pkg, &cli_pkg, &declared, &bioc], tmp.path());
        let by_name = |n: &str| queries.iter().find(|q| q.name == n).unwrap();

        let units_req = by_name("units").system_requirements.as_deref().unwrap();
        assert!(units_req.contains("udunits-2") && units_req.contains("libxml2"));
        assert!(!by_name("units").bioc);
        // The Latin-1 byte does not hide the installed version either.
        assert_eq!(
            installed_version("units", tmp.path()).as_deref(),
            Some("1.0-1")
        );
        // No SystemRequirements field at all.
        assert_eq!(by_name("cli").system_requirements, None);
        // The lockfile value wins; xml2 is not even in the library.
        assert_eq!(
            by_name("xml2").system_requirements.as_deref(),
            Some("libxml2")
        );
        assert!(by_name("Rhtslib").bioc);
        assert_eq!(by_name("Rhtslib").system_requirements, None);
    }

    fn lockfile_with(names: &[&str]) -> Lockfile {
        Lockfile {
            manifest_fingerprint: None,
            r: Default::default(),
            packages: names
                .iter()
                .map(|n| locked_pkg(n, "1.0", "https://example.invalid/x.tar.gz"))
                .collect(),
        }
    }

    fn fake_uvr_installed_pkg(library: &std::path::Path, name: &str, version: &str) {
        fake_installed_pkg(library, name, version);
        install_marker::write_marker(&library.join(name)).unwrap();
    }

    #[test]
    fn prune_removes_only_uvr_installed_packages_absent_from_lockfile() {
        let tmp = tempfile::TempDir::new().unwrap();
        fake_uvr_installed_pkg(tmp.path(), "keepme", "1.0");
        fake_uvr_installed_pkg(tmp.path(), "dropme", "2.0");

        let (removed, kept) = prune_unused_packages(tmp.path(), &lockfile_with(&["keepme"]), false);

        assert_eq!(removed, 1);
        assert!(kept.is_empty());
        assert!(tmp.path().join("keepme").exists());
        assert!(!tmp.path().join("dropme").exists());
    }

    #[test]
    fn prune_keeps_and_reports_packages_uvr_did_not_install() {
        // #255: `install.packages()` in an activated shell, or carrier,
        // installs into the project library without a uvr marker.
        let tmp = tempfile::TempDir::new().unwrap();
        fake_installed_pkg(tmp.path(), "zeta", "1.0");
        fake_installed_pkg(tmp.path(), "carrier", "0.1");
        fake_uvr_installed_pkg(tmp.path(), "dropme", "2.0");

        let (removed, kept) = prune_unused_packages(tmp.path(), &lockfile_with(&[]), false);

        assert_eq!(removed, 1);
        assert_eq!(kept, ["carrier", "zeta"], "listed once, sorted");
        assert!(tmp.path().join("zeta").exists());
        assert!(tmp.path().join("carrier").exists());
        assert!(!tmp.path().join("dropme").exists());
    }

    #[test]
    fn prune_all_removes_packages_uvr_did_not_install() {
        let tmp = tempfile::TempDir::new().unwrap();
        fake_installed_pkg(tmp.path(), "foreign", "1.0");
        fake_uvr_installed_pkg(tmp.path(), "dropme", "2.0");
        fake_installed_pkg(tmp.path(), "keepme", "1.0");

        let (removed, kept) = prune_unused_packages(tmp.path(), &lockfile_with(&["keepme"]), true);

        assert_eq!(removed, 2);
        assert!(kept.is_empty());
        assert!(!tmp.path().join("foreign").exists());
        assert!(!tmp.path().join("dropme").exists());
        assert!(tmp.path().join("keepme").exists());
    }

    #[test]
    fn prune_adopts_locked_packages_installed_before_the_marker() {
        // A library from before #255 has no markers. What uvr.lock lists is
        // uvr's, so sync stamps it even though nothing is reinstalled...
        let tmp = tempfile::TempDir::new().unwrap();
        fake_installed_pkg(tmp.path(), "foo", "1.0");
        fake_installed_pkg(tmp.path(), "bar", "1.0");

        let (removed, _) =
            prune_unused_packages(tmp.path(), &lockfile_with(&["foo", "bar"]), false);
        assert_eq!(removed, 0);
        assert!(install_marker::is_marked(&tmp.path().join("foo")));
        assert!(install_marker::is_marked(&tmp.path().join("bar")));

        // ...so a later `uvr remove foo && uvr sync` does remove it.
        let (removed, kept) = prune_unused_packages(tmp.path(), &lockfile_with(&["bar"]), false);
        assert_eq!(removed, 1);
        assert!(kept.is_empty());
        assert!(!tmp.path().join("foo").exists());
        assert!(tmp.path().join("bar").exists());
    }

    #[test]
    fn prune_spares_companion_sentinel_and_non_packages() {
        let tmp = tempfile::TempDir::new().unwrap();
        // The companion package is uvr-installed (so marked), never
        // lockfile-tracked.
        fake_uvr_installed_pkg(tmp.path(), "uvr", "0.1.4");
        // The sentinel is a flat file; a stray dir without DESCRIPTION is
        // not a package — neither may be touched.
        std::fs::write(tmp.path().join(".uvr-r-version"), "4.5").unwrap();
        std::fs::create_dir(tmp.path().join("not-a-package")).unwrap();

        for prune_all in [false, true] {
            let (removed, kept) = prune_unused_packages(tmp.path(), &lockfile_with(&[]), prune_all);

            assert_eq!(removed, 0);
            assert!(kept.is_empty());
            assert!(tmp.path().join("uvr").exists());
            assert!(tmp.path().join(".uvr-r-version").exists());
            assert!(tmp.path().join("not-a-package").exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn prune_unlinks_symlinked_packages_without_traversing() {
        let tmp = tempfile::TempDir::new().unwrap();
        // Simulate the Linux layout: the library entry is a symlink into
        // the global package cache. Pruning must remove the link and leave
        // the cache target untouched. The marker is read through the link.
        let cache = tmp.path().join("cache-entry");
        fake_uvr_installed_pkg(&tmp.path().join("."), "unused", "1.0");
        std::fs::rename(tmp.path().join("unused"), &cache).unwrap();
        let library = tmp.path().join("library");
        std::fs::create_dir(&library).unwrap();
        std::os::unix::fs::symlink(&cache, library.join("unused")).unwrap();

        let (removed, _) = prune_unused_packages(&library, &lockfile_with(&[]), false);

        assert_eq!(removed, 1);
        assert!(!library.join("unused").exists());
        assert!(
            cache.join("DESCRIPTION").exists(),
            "pruning a symlinked entry must never traverse into the cache"
        );
    }

    #[test]
    fn a_changed_local_package_is_noticed_and_an_unchanged_one_is_not() {
        // #188: sync re-resolves when a path package's DESCRIPTION moved past
        // the lock, instead of installing it against the old resolution.
        let temp = tempfile::TempDir::new().unwrap();
        uvr_core::manifest::Manifest::new("proj", None)
            .write(&temp.path().join("uvr.toml"))
            .unwrap();
        let project = Project::find(temp.path()).unwrap();
        let pkg_dir = temp.path().join("mypkg");
        std::fs::create_dir_all(&pkg_dir).unwrap();
        let describe = |extra: &str| {
            std::fs::write(
                pkg_dir.join("DESCRIPTION"),
                format!("Package: mypkg\nVersion: 0.1.0\n{extra}"),
            )
            .unwrap();
        };
        let mut local = locked_pkg("mypkg", "0.1.0", "");
        local.source = PackageSource::Local {
            path: "mypkg".into(),
        };
        local.url = None;
        local.requires = vec!["rlang".into()];
        let lock = Lockfile {
            manifest_fingerprint: None,
            r: RVersionPin {
                version: "4.5.0".into(),
                bioc_version: None,
                resolved_as_of: None,
            },
            packages: vec![
                local,
                locked_pkg("rlang", "1.1.6", "https://cran.example/rlang.tar.gz"),
            ],
        };
        let changed = || changed_local_packages(&project, &lock, None);

        // Base packages and R itself never count; a locked dependency is fine.
        describe("Depends: R (>= 4.1), methods\nImports: rlang\n");
        assert!(changed().is_empty());

        describe("Imports: rlang, glue\n");
        assert_eq!(changed(), vec!["mypkg".to_string()]);

        std::fs::write(
            pkg_dir.join("DESCRIPTION"),
            "Package: mypkg\nVersion: 0.2.0\nImports: rlang\n",
        )
        .unwrap();
        assert_eq!(changed(), vec!["mypkg".to_string()]);

        // A directory that is gone is the install's to report.
        std::fs::remove_dir_all(&pkg_dir).unwrap();
        assert!(changed().is_empty());
    }

    fn locked_pkg(name: &str, version: &str, url: &str) -> LockedPackage {
        LockedPackage {
            name: name.into(),
            version: version.into(),
            raw_version: None,
            source: PackageSource::Cran,
            checksum: None,
            requires: vec![],
            url: Some(url.into()),
            system_requirements: None,
            dev: false,
            subdirectory: None,
        }
    }

    fn rlang_musl_packages() -> &'static str {
        "Package: rlang
Version: 1.1.6
Built: R 4.5.0; x86_64-pc-linux-musl; 2025-01-15; unix

"
    }

    #[test]
    fn select_plan_uses_first_custom_binary_match() {
        let pkg = locked_pkg(
            "rlang",
            "1.1.6",
            "https://cran.r-project.org/src/contrib/rlang_1.1.6.tar.gz",
        );
        let reg = CranRegistry::for_test(
            parse_packages_gz(rlang_musl_packages()).unwrap(),
            "https://rpkgs.example.com/src/contrib".into(),
        );
        let custom = vec![&reg];
        let plan = select_pkg_plan(&pkg, &custom, None, &musl_host(), "4.5", None);
        assert!(plan.is_binary);
        assert_eq!(
            plan.url,
            "https://rpkgs.example.com/src/contrib/rlang_1.1.6.tar.gz"
        );
        assert_eq!(
            plan.fallback_url.as_deref(),
            Some("https://cran.r-project.org/src/contrib/rlang_1.1.6.tar.gz")
        );
    }

    #[test]
    fn select_plan_falls_through_when_custom_has_no_binary() {
        let pkg = locked_pkg(
            "jsonlite",
            "1.8.8",
            "https://cran.r-project.org/src/contrib/jsonlite_1.8.8.tar.gz",
        );
        // Custom registry has rlang but not jsonlite.
        let reg = CranRegistry::for_test(
            parse_packages_gz(rlang_musl_packages()).unwrap(),
            "https://rpkgs.example.com/src/contrib".into(),
        );
        let custom = vec![&reg];
        let plan = select_pkg_plan(&pkg, &custom, None, &musl_host(), "4.5", None);
        // Falls all the way through to source — P3M is None.
        assert!(!plan.is_binary);
        assert_eq!(
            plan.url,
            "https://cran.r-project.org/src/contrib/jsonlite_1.8.8.tar.gz"
        );
        assert!(plan.fallback_url.is_none());
    }

    #[test]
    fn select_plan_first_custom_wins_over_second() {
        let pkg = locked_pkg(
            "rlang",
            "1.1.6",
            "https://cran.r-project.org/src/contrib/rlang_1.1.6.tar.gz",
        );
        let reg_a = CranRegistry::for_test(
            parse_packages_gz(rlang_musl_packages()).unwrap(),
            "https://first.example.com/src/contrib".into(),
        );
        let reg_b = CranRegistry::for_test(
            parse_packages_gz(rlang_musl_packages()).unwrap(),
            "https://second.example.com/src/contrib".into(),
        );
        let custom = vec![&reg_a, &reg_b];
        let plan = select_pkg_plan(&pkg, &custom, None, &musl_host(), "4.5", None);
        assert!(plan.url.contains("first.example.com"), "got: {}", plan.url);
    }

    #[test]
    fn select_plan_falls_through_to_source_when_nothing_matches() {
        let pkg = locked_pkg(
            "jsonlite",
            "1.8.8",
            "https://cran.r-project.org/src/contrib/jsonlite_1.8.8.tar.gz",
        );
        let custom: Vec<&CranRegistry> = vec![];
        let plan = select_pkg_plan(&pkg, &custom, None, &musl_host(), "4.5", None);
        assert!(!plan.is_binary);
        assert_eq!(
            plan.url,
            "https://cran.r-project.org/src/contrib/jsonlite_1.8.8.tar.gz"
        );
    }

    const NESTED_SHA: &str = "0123456789abcdef0123456789abcdef01234567";
    const NESTED_OTHER_SHA: &str = "89abcdef0123456789abcdef0123456789abcdef";

    fn nested_locked(name: &str, sha: &str, subdirectory: Option<&str>) -> LockedPackage {
        LockedPackage {
            name: name.into(),
            version: "1.1.6".into(),
            raw_version: None,
            source: PackageSource::GitHub,
            checksum: Some(format!("git:{sha}")),
            requires: vec![],
            url: Some(format!("https://api.github.com/repos/o/r/tarball/{sha}")),
            system_requirements: None,
            dev: false,
            subdirectory: subdirectory.map(str::to_string),
        }
    }

    #[test]
    fn select_plan_forces_source_for_a_nested_package() {
        let pkg = nested_locked("rlang", NESTED_SHA, Some("pkgs/rlang"));
        let reg = CranRegistry::for_test(
            parse_packages_gz(rlang_musl_packages()).unwrap(),
            "https://rpkgs.example.com/src/contrib".into(),
        );
        let custom = vec![&reg];
        let plan = select_pkg_plan(&pkg, &custom, None, &musl_host(), "4.5", None);
        assert!(!plan.is_binary);
        assert_eq!(Some(plan.url.as_str()), pkg.url.as_deref());
        assert!(plan.fallback_url.is_none());
    }

    fn url_locked() -> LockedPackage {
        LockedPackage {
            source: PackageSource::Url,
            checksum: Some(format!("sha256:{}", "ab".repeat(32))),
            ..locked_pkg("rlang", "1.1.6", "https://example.org/rlang_1.1.6.tar.gz")
        }
    }

    fn local_locked(name: &str, path: &str) -> LockedPackage {
        LockedPackage {
            source: PackageSource::Local { path: path.into() },
            url: None,
            ..locked_pkg(name, "1.1.6", "")
        }
    }

    #[test]
    fn select_plan_never_swaps_a_path_package_for_a_binary() {
        // The musl registry has an `rlang` 1.1.6 binary; a path package of the
        // same name and version must still build from its own directory.
        let pkg = local_locked("rlang", "../rlang");
        let reg = CranRegistry::for_test(
            parse_packages_gz(rlang_musl_packages()).unwrap(),
            "https://rpkgs.example.com/src/contrib".into(),
        );
        let plan = select_pkg_plan(&pkg, &[&reg], None, &musl_host(), "4.5", None);
        assert!(!plan.is_binary);
        assert_eq!(plan.url, "../rlang");
        assert!(plan.fallback_url.is_none());
    }

    #[test]
    fn path_packages_are_always_reinstalled() {
        let tmp = tempfile::tempdir().unwrap();
        fake_installed_pkg(tmp.path(), "mypkg", "1.1.6");
        assert!(is_installed(&locked_pkg("mypkg", "1.1.6", ""), tmp.path()));
        assert!(!is_installed(
            &local_locked("mypkg", "../mypkg"),
            tmp.path()
        ));
    }

    #[test]
    fn frozen_warning_names_only_path_packages() {
        let mut lockfile = lockfile_with(&["cli", "rlang"]);
        assert_eq!(local_packages_warning(&lockfile), None);
        lockfile.packages.push(local_locked("mypkg", "../mypkg"));
        let warning = local_packages_warning(&lockfile).unwrap();
        assert!(warning.contains("(mypkg)"), "{warning}");
        assert!(
            warning.contains("not reproducible across machines"),
            "{warning}"
        );
    }

    #[test]
    fn select_plan_forces_source_for_a_url_package() {
        // #189: the custom repo (and P3M) have a same-name, same-version
        // binary; the URL package must still install from its own tarball.
        let pkg = url_locked();
        let reg = CranRegistry::for_test(
            parse_packages_gz(rlang_musl_packages()).unwrap(),
            "https://rpkgs.example.com/src/contrib".into(),
        );
        let plan = select_pkg_plan(&pkg, &[&reg], None, &musl_host(), "4.5", None);
        assert!(!plan.is_binary);
        assert_eq!(plan.url, "https://example.org/rlang_1.1.6.tar.gz");
        assert!(plan.fallback_url.is_none());
    }

    #[test]
    fn url_checksum_mismatch_names_the_url_and_the_fix() {
        let pkg = url_locked();
        let plans = [PkgPlan {
            pkg: &pkg,
            url: pkg.url.clone().unwrap(),
            fallback_url: None,
            is_binary: false,
        }];
        let mismatch = |package: &str| uvr_core::error::UvrError::ChecksumMismatch {
            package: package.into(),
            expected: "sha256:old".into(),
            actual: "sha256:new".into(),
        };

        let msg = explain_url_checksum_mismatch(mismatch("rlang"), &plans).to_string();
        for needle in [
            "https://example.org/rlang_1.1.6.tar.gz",
            "sha256:old",
            "sha256:new",
            "run `uvr lock --upgrade` if the change is expected",
        ] {
            assert!(msg.contains(needle), "missing {needle}: {msg}");
        }

        // A registry package keeps the plain error.
        let cran = locked_pkg(
            "cli",
            "3.6.0",
            "https://cran.r-project.org/cli_3.6.0.tar.gz",
        );
        let cran_plans = [PkgPlan {
            pkg: &cran,
            url: cran.url.clone().unwrap(),
            fallback_url: None,
            is_binary: false,
        }];
        let msg = explain_url_checksum_mismatch(mismatch("cli"), &cran_plans).to_string();
        assert!(!msg.contains("uvr lock"), "{msg}");
        assert!(msg.contains("Checksum mismatch for cli"), "{msg}");
    }

    // #190: a `git::` package installs from its commit, even when a
    // binary repository has a package of the same name and version.
    #[test]
    fn select_plan_forces_source_for_a_git_package() {
        let url = "https://git.corp.example/team/rlang.git";
        let pkg = LockedPackage {
            source: PackageSource::Git { url: url.into() },
            url: None,
            ..nested_locked("rlang", NESTED_SHA, None)
        };
        let reg = CranRegistry::for_test(
            parse_packages_gz(rlang_musl_packages()).unwrap(),
            "https://rpkgs.example.com/src/contrib".into(),
        );
        // GitHub also retains its pinned source after #307.
        let github = nested_locked("rlang", NESTED_SHA, None);
        let plan = select_pkg_plan(&github, &[&reg], None, &musl_host(), "4.5", None);
        assert!(!plan.is_binary);
        assert_eq!(Some(plan.url.as_str()), github.url.as_deref());

        let plan = select_pkg_plan(&pkg, &[&reg], None, &musl_host(), "4.5", None);
        assert!(!plan.is_binary);
        assert_eq!(plan.url, url);
        assert!(plan.fallback_url.is_none());
        assert_eq!(source_url(&pkg, None), url);
    }

    #[test]
    fn select_plan_uses_pinned_archive_for_root_git_packages() {
        let reg = CranRegistry::for_test(
            parse_packages_gz(rlang_musl_packages()).unwrap(),
            "https://rpkgs.example.com/src/contrib".into(),
        );
        let meta = uvr_core::installer::binary_install::TarballMeta {
            built: Some(uvr_core::registry::cran::BuiltInfo {
                r_version: "4.5.0".into(),
                platform: "x86_64-pc-linux-musl".into(),
                date: "2025-01-15".into(),
                os_family: "unix".into(),
            }),
            ..Default::default()
        };
        let registry_package = locked_pkg("rlang", "1.1.6", "https://cran.example/rlang.tar.gz");
        assert_eq!(
            install_kind_from_metadata(
                &registry_package,
                false,
                Some(meta.clone()),
                &musl_host(),
                "4.5"
            ),
            InstallKind::Binary
        );
        for source in [
            PackageSource::GitHub,
            PackageSource::Gitlab {
                host: "gitlab.com".into(),
            },
            PackageSource::Forgejo {
                host: "code.example".into(),
            },
            PackageSource::Git {
                url: "https://api.github.com/repos/o/r/tarball/0123456789abcdef0123456789abcdef01234567".into(),
            },
        ] {
            let mut pkg = nested_locked("rlang", NESTED_SHA, None);
            pkg.source = source;
            let plan = select_pkg_plan(&pkg, &[&reg], None, &musl_host(), "4.5", None);
            assert!(!plan.is_binary);
            assert_eq!(Some(plan.url.as_str()), pkg.url.as_deref());
            assert!(plan.fallback_url.is_none());
            assert_eq!(
                install_kind_from_metadata(&pkg, false, Some(meta.clone()), &musl_host(), "4.5"),
                InstallKind::Source
            );
        }
    }

    #[test]
    fn frozen_url_lock_checks_origin_locally_and_requires_legacy_migration() {
        let tmp = tempfile::tempdir().unwrap();
        let a = "https://example.org/a/rlang_1.1.6.tar.gz";
        let b = "https://example.org/b/rlang_1.1.6.tar.gz";
        let manifest: uvr_core::manifest::Manifest =
            format!("[project]\nname = \"test\"\n[dependencies]\nrlang = {{ url = \"{a}\" }}\n")
                .parse()
                .unwrap();
        manifest.write(&tmp.path().join("uvr.toml")).unwrap();
        let mut project = Project::find(tmp.path()).unwrap();
        let mut lock = Lockfile {
            manifest_fingerprint: Some(manifest.lock_fingerprint().unwrap()),
            r: RVersionPin::default(),
            packages: vec![url_locked()],
        };
        lock.packages[0].url = Some(a.into());
        lock.packages[0].checksum = Some(format!("sha256:{}", "a".repeat(64)));
        validate_frozen_lock(&project, &lock).unwrap();
        lock.manifest_fingerprint = None;
        assert!(validate_frozen_lock(&project, &lock).is_err());
        lock.manifest_fingerprint = Some(manifest.lock_fingerprint().unwrap());
        lock.packages[0].url = Some(b.into());
        assert!(validate_frozen_lock(&project, &lock).is_err());
        lock.packages[0].url = Some(a.into());
        if let Some(uvr_core::manifest::DependencySpec::Detailed(d)) =
            project.manifest.dependencies.get_mut("rlang")
        {
            d.url = Some(b.into());
        }
        assert!(validate_frozen_lock(&project, &lock).is_err());
    }

    #[test]
    fn is_installed_distinguishes_nested_identity() {
        let library = tempfile::TempDir::new().unwrap();
        fake_installed_pkg(library.path(), "rlang", "1.1.6");

        let nested = nested_locked("rlang", NESTED_SHA, Some("pkgs/rlang"));
        let root = nested_locked("rlang", NESTED_SHA, None);
        let pkg_dir = library.path().join("rlang");

        assert!(!is_installed(&nested, library.path()));
        assert!(!is_installed(&root, library.path()));

        let root_provenance = NestedProvenance::from_locked(&root).unwrap().unwrap();
        nested_source::write_marker(&pkg_dir, &root_provenance).unwrap();
        assert!(is_installed(&root, library.path()));
        assert!(!is_installed(&nested, library.path()));
        nested_source::clear_marker(&pkg_dir).unwrap();

        let provenance = NestedProvenance::from_locked(&nested).unwrap().unwrap();
        nested_source::write_marker(&pkg_dir, &provenance).unwrap();

        assert!(is_installed(&nested, library.path()));
        assert!(!is_installed(&root, library.path()));
        assert!(!is_installed(
            &nested_locked("rlang", NESTED_OTHER_SHA, Some("pkgs/rlang")),
            library.path()
        ));
        assert!(!is_installed(
            &nested_locked("rlang", NESTED_SHA, Some("other/rlang")),
            library.path()
        ));

        nested_source::clear_marker(&pkg_dir).unwrap();
        assert!(!is_installed(&root, library.path()));

        let mut version_mismatch = nested;
        version_mismatch.version = "1.1.7".into();
        nested_source::write_marker(
            &pkg_dir,
            &NestedProvenance::from_locked(&version_mismatch)
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert!(!is_installed(&version_mismatch, library.path()));
    }

    #[test]
    fn validate_lock_identity_rejects_inconsistent_nested_entries() {
        let make = |pkg: LockedPackage| Lockfile {
            manifest_fingerprint: None,
            r: RVersionPin {
                version: "4.4.2".into(),
                bioc_version: None,
                resolved_as_of: None,
            },
            packages: vec![
                locked_pkg(
                    "jsonlite",
                    "1.8.8",
                    "https://cran.r-project.org/src/contrib/jsonlite_1.8.8.tar.gz",
                ),
                pkg,
            ],
        };
        assert!(validate_lock_identity(&make(nested_locked(
            "rlang",
            NESTED_SHA,
            Some("pkgs/rlang")
        )))
        .is_ok());
        assert!(validate_lock_identity(&make(nested_locked("rlang", NESTED_SHA, None))).is_ok());

        let mut bad_checksum = nested_locked("rlang", NESTED_SHA, Some("pkgs/rlang"));
        bad_checksum.checksum = Some("sha256:abc".into());
        assert!(validate_lock_identity(&make(bad_checksum)).is_err());

        let mut bad_url = nested_locked("rlang", NESTED_SHA, Some("pkgs/rlang"));
        bad_url.url = Some(format!(
            "https://codeload.github.com/o/r/tar.gz/{NESTED_SHA}"
        ));
        assert!(validate_lock_identity(&make(bad_url)).is_err());

        let mut bad_path = nested_locked("rlang", NESTED_SHA, Some("../escape"));
        bad_path.subdirectory = Some("../escape".into());
        assert!(validate_lock_identity(&make(bad_path)).is_err());

        let mut bad_source = nested_locked("rlang", NESTED_SHA, Some("pkgs/rlang"));
        bad_source.source = PackageSource::Cran;
        assert!(validate_lock_identity(&make(bad_source)).is_err());
    }

    #[test]
    fn is_installed_rejects_an_invalid_nested_lock_entry() {
        let library = tempfile::TempDir::new().unwrap();
        fake_installed_pkg(library.path(), "rlang", "1.1.6");
        let mut broken = nested_locked("rlang", NESTED_SHA, Some("pkgs/rlang"));
        broken.checksum = Some("sha256:abc".into());
        assert!(!is_installed(&broken, library.path()));
    }

    #[tokio::test]
    async fn invalid_nested_lock_is_side_effect_free() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        let project = Project {
            root: root.clone(),
            manifest: uvr_core::manifest::Manifest::new("t", None),
            manifest_source: uvr_core::project::ManifestSource::Toml,
        };
        let mut broken = nested_locked("rlang", NESTED_SHA, Some("pkgs/rlang"));
        broken.checksum = Some("sha256:abc".into());
        project
            .save_lockfile(&Lockfile {
                manifest_fingerprint: None,
                r: RVersionPin {
                    version: "4.4.2".into(),
                    bioc_version: None,
                    resolved_as_of: None,
                },
                packages: vec![broken],
            })
            .unwrap();
        let external_library = temp.path().join("external-library");

        let result = run_inner(
            &project,
            false,
            false,
            1,
            Some(&external_library),
            None,
            Ide::None,
            false,
        )
        .await;
        assert!(result.is_err());
        assert!(!external_library.exists());
        assert!(!root.join(".Rprofile").exists());
        assert!(!root.join(".vscode").exists());
        assert!(!root.join(".uvr").exists());
    }
}

#[cfg(test)]
mod build_progress_tests {
    use super::*;

    #[test]
    fn compiler_line_shows_the_source_file() {
        let line = "g++ -std=gnu++17 -I\"/opt/R/4.6.1/lib/R/include\" -DNDEBUG -I. -fpic -O2 \
                    -c icu74/common/ubidi.cpp -o icu74/common/ubidi.o";
        assert_eq!(shorten_build_line(line), "icu74/common/ubidi.cpp");
    }

    #[test]
    fn compiler_line_keeps_the_end_of_a_long_path() {
        let path = format!("{}/ubidi.cpp", "x".repeat(60));
        let short = shorten_build_line(&format!("g++ -c {path} -o ubidi.o"));
        assert_eq!(short.chars().count(), 50);
        assert!(short.ends_with("/ubidi.cpp"), "{short}");
    }

    #[test]
    fn other_lines_keep_their_start() {
        assert_eq!(shorten_build_line("** byte-compile"), "** byte-compile");
        // A link line has `.o` inputs and no `-c`: there is no source file to show.
        let link = format!("g++ -shared -o stringi.so {}", "a.o ".repeat(40));
        assert!(shorten_build_line(&link).starts_with("g++ -shared -o stringi.so"));
        assert_eq!(shorten_build_line(&link).chars().count(), 50);
    }

    #[test]
    fn hint_names_a_repo_only_when_the_index_is_empty() {
        let no_repo = source_build_hint("Alpine", "4.6", 2, false);
        assert!(
            no_repo.contains("No binary repo for Alpine on R 4.6"),
            "{no_repo}"
        );

        let stale = source_build_hint("Ubuntu", "4.6", 1, true);
        assert!(!stale.contains("No binary repo"), "{stale}");
        assert!(
            stale.contains("No binary for the locked version"),
            "{stale}"
        );
        assert!(stale.contains("many minutes"), "{stale}");
    }
}

#[cfg(test)]
mod pinned_source_tests {
    use super::*;
    use uvr_core::lockfile::{PackageSource, RVersionPin};

    fn package() -> LockedPackage {
        LockedPackage {
            name: "demo".into(),
            version: "1.0.0".into(),
            raw_version: None,
            source: PackageSource::Git {
                url: "https://example.org/demo.git".into(),
            },
            url: None,
            checksum: Some(format!("git:{}", "a".repeat(40))),
            subdirectory: None,
            requires: vec![],
            system_requirements: None,
            dev: false,
        }
    }

    #[test]
    fn installed_pinned_source_requires_matching_content_and_origin() {
        let lib = tempfile::tempdir().unwrap();
        let dir = lib.path().join("demo");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("DESCRIPTION"), "Package: demo\nVersion: 1.0.0\n").unwrap();
        let pkg = package();
        assert!(
            !is_installed(&pkg, lib.path()),
            "old unmarked installs must be rebuilt"
        );
        let provenance = NestedProvenance::from_locked(&pkg).unwrap().unwrap();
        nested_source::write_marker(&dir, &provenance).unwrap();
        assert!(
            is_installed(&pkg, lib.path()),
            "unchanged pinned code can be reused"
        );
        let mut other = pkg.clone();
        other.checksum = Some(format!("git:{}", "b".repeat(40)));
        assert!(
            !is_installed(&other, lib.path()),
            "same version, different content"
        );
        other = pkg.clone();
        other.source = PackageSource::Git {
            url: "https://example.org/other.git".into(),
        };
        assert!(
            !is_installed(&other, lib.path()),
            "same bytes, different source"
        );
        other = pkg.clone();
        other.source = PackageSource::Cran;
        assert!(
            !is_installed(&other, lib.path()),
            "switching back to a registry must rebuild"
        );
        std::fs::write(nested_source::marker_path(&dir), "invalid marker").unwrap();
        assert!(!is_installed(&pkg, lib.path()));
    }

    #[test]
    fn frozen_generic_git_checks_inputs_and_keeps_the_locked_commit() {
        let tmp = tempfile::tempdir().unwrap();
        let manifest: uvr_core::manifest::Manifest =
            "[project]\nname = \"test\"\n[dependencies]\ndemo = { git = \"git::https://example.org/demo.git\", rev = \"main\" }\n"
            .parse().unwrap();
        manifest.write(&tmp.path().join("uvr.toml")).unwrap();
        let mut project = Project::find(tmp.path()).unwrap();
        let mut lock = Lockfile {
            manifest_fingerprint: Some(manifest.lock_fingerprint().unwrap()),
            r: RVersionPin::default(),
            packages: vec![package()],
        };
        validate_frozen_lock(&project, &lock).unwrap();
        lock.manifest_fingerprint = None;
        assert!(validate_frozen_lock(&project, &lock).is_err());
        lock.manifest_fingerprint = Some(manifest.lock_fingerprint().unwrap());
        lock.packages[0].source = PackageSource::Git {
            url: "https://example.org/other.git".into(),
        };
        assert!(validate_frozen_lock(&project, &lock).is_err());
        lock.packages[0] = package();
        if let Some(uvr_core::manifest::DependencySpec::Detailed(d)) =
            project.manifest.dependencies.get_mut("demo")
        {
            d.rev = Some("other".into());
        }
        assert!(validate_frozen_lock(&project, &lock).is_err());
    }

    #[test]
    fn malformed_pinned_identity_is_rejected_before_installation() {
        let mut pkg = package();
        for bad in [
            None,
            Some("".into()),
            Some("sha256:short".into()),
            Some("git:short".into()),
        ] {
            pkg.checksum = bad;
            assert!(validate_lock_identity(&Lockfile {
                manifest_fingerprint: None,
                r: RVersionPin::default(),
                packages: vec![pkg.clone()]
            })
            .is_err());
        }
    }

    #[test]
    fn cache_attachment_preserves_pinned_identity() {
        let tmp = tempfile::tempdir().unwrap();
        let cached = tmp.path().join("cached/demo");
        std::fs::create_dir_all(&cached).unwrap();
        std::fs::write(
            cached.join("DESCRIPTION"),
            "Package: demo\nVersion: 1.0.0\n",
        )
        .unwrap();
        let pkg = package();
        let provenance = NestedProvenance::from_locked(&pkg).unwrap().unwrap();
        nested_source::write_marker(&cached, &provenance).unwrap();
        let library = tmp.path().join("library");
        std::fs::create_dir_all(&library).unwrap();
        package_cache::clone_to_library(&cached, &library, "demo").unwrap();
        assert!(is_installed(&pkg, &library));
        let mut changed = pkg;
        changed.source = PackageSource::Git {
            url: "https://example.org/changed.git".into(),
        };
        let different = NestedProvenance::from_locked(&changed).unwrap().unwrap();
        assert_ne!(provenance.cache_identity(), different.cache_identity());
        assert!(!nested_source::provenance_matches(
            &cached,
            Some(&different)
        ));
        assert!(!is_installed(&changed, &library));
    }
}

#[cfg(test)]
mod pinned_url_source_tests {
    use super::*;
    use uvr_core::lockfile::{PackageSource, RVersionPin};

    fn package() -> LockedPackage {
        LockedPackage {
            name: "demo".into(),
            version: "1.0.0".into(),
            raw_version: None,
            source: PackageSource::Url,
            url: Some("https://example.org/demo_1.0.0.tar.gz".into()),
            checksum: Some(format!("sha256:{}", "a".repeat(64))),
            subdirectory: None,
            requires: vec![],
            system_requirements: None,
            dev: false,
        }
    }

    #[test]
    fn installed_pinned_source_requires_matching_content_and_origin() {
        let lib = tempfile::tempdir().unwrap();
        let dir = lib.path().join("demo");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("DESCRIPTION"), "Package: demo\nVersion: 1.0.0\n").unwrap();
        let pkg = package();
        assert!(
            !is_installed(&pkg, lib.path()),
            "old unmarked installs must be rebuilt"
        );
        let provenance = NestedProvenance::from_locked(&pkg).unwrap().unwrap();
        nested_source::write_marker(&dir, &provenance).unwrap();
        assert!(
            is_installed(&pkg, lib.path()),
            "unchanged pinned code can be reused"
        );
        let mut other = pkg.clone();
        other.checksum = Some(format!("sha256:{}", "b".repeat(64)));
        assert!(
            !is_installed(&other, lib.path()),
            "same version, different content"
        );
        other = pkg.clone();
        other.url = Some("https://example.org/other/demo_1.0.0.tar.gz".into());
        assert!(
            !is_installed(&other, lib.path()),
            "same bytes, different source"
        );
        other = pkg.clone();
        other.source = PackageSource::Cran;
        assert!(
            !is_installed(&other, lib.path()),
            "switching back to a registry must rebuild"
        );
        std::fs::write(nested_source::marker_path(&dir), "invalid marker").unwrap();
        assert!(!is_installed(&pkg, lib.path()));
    }

    #[test]
    fn malformed_pinned_identity_is_rejected_before_installation() {
        let mut pkg = package();
        for bad in [
            None,
            Some("".into()),
            Some("sha256:short".into()),
            Some("git:short".into()),
        ] {
            pkg.checksum = bad;
            assert!(validate_lock_identity(&Lockfile {
                manifest_fingerprint: None,
                r: RVersionPin::default(),
                packages: vec![pkg.clone()]
            })
            .is_err());
        }
    }

    #[test]
    fn cache_attachment_preserves_pinned_identity() {
        let tmp = tempfile::tempdir().unwrap();
        let cached = tmp.path().join("cached/demo");
        std::fs::create_dir_all(&cached).unwrap();
        std::fs::write(
            cached.join("DESCRIPTION"),
            "Package: demo\nVersion: 1.0.0\n",
        )
        .unwrap();
        let pkg = package();
        let provenance = NestedProvenance::from_locked(&pkg).unwrap().unwrap();
        nested_source::write_marker(&cached, &provenance).unwrap();
        let library = tmp.path().join("library");
        std::fs::create_dir_all(&library).unwrap();
        package_cache::clone_to_library(&cached, &library, "demo").unwrap();
        assert!(is_installed(&pkg, &library));
        let mut changed = pkg;
        changed.url = Some("https://example.org/other/demo_1.0.0.tar.gz".into());
        let different = NestedProvenance::from_locked(&changed).unwrap().unwrap();
        assert_ne!(provenance.cache_identity(), different.cache_identity());
        assert!(!nested_source::provenance_matches(
            &cached,
            Some(&different)
        ));
        assert!(!is_installed(&changed, &library));
    }
}
