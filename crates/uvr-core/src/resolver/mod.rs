pub mod graph;

use std::collections::{HashMap, HashSet, VecDeque};

use semver::{Version, VersionReq};
use tracing::debug;

use crate::error::{Result, UvrError};
use crate::lockfile::{LockedPackage, Lockfile, PackageSource};
use crate::manifest::{Manifest, ResolutionStrategy};
use crate::registry::{Dep, PackageInfo};

use self::graph::DependencyGraph;

type Resolution = HashMap<String, ResolvedPackage>;

#[derive(Debug, Clone)]
pub struct ResolvedPackage {
    pub name: String,
    pub version: Version,
    pub source: PackageSource,
    pub checksum: Option<String>,
    /// Dependencies with their constraints; the lockfile stores the names.
    pub requires: Vec<Dep>,
    pub url: String,
    pub raw_version: Option<String>,
    pub system_requirements: Option<String>,
    pub subdirectory: Option<String>,
}

/// Trait to abstract over CRAN / Bioconductor / GitHub registries.
pub trait PackageRegistry {
    fn resolve_package(&self, name: &str, constraint: Option<&str>) -> Result<PackageInfo>;

    /// Like `resolve_package`, but picks the oldest satisfying version (#193).
    /// The default suits registries that carry one version per package
    /// (a Bioconductor release), where oldest and newest are the same.
    fn resolve_package_lowest(&self, name: &str, constraint: Option<&str>) -> Result<PackageInfo> {
        self.resolve_package(name, constraint)
    }
}

pub struct Resolver<'a> {
    registry: &'a dyn PackageRegistry,
    /// Base package names reported by the active R, lowercased. They are
    /// skipped in addition to `BASE_PACKAGES`, so a base package that a newer
    /// R adds is not sent to the registry (#169).
    extra_base: HashSet<String>,
    strategy: ResolutionStrategy,
}

impl<'a> Resolver<'a> {
    pub fn new(registry: &'a dyn PackageRegistry) -> Self {
        Resolver {
            registry,
            extra_base: HashSet::new(),
            strategy: ResolutionStrategy::Highest,
        }
    }

    /// Also treat these names as base packages (usually the active R's
    /// `installed.packages(priority = "base")`). The hardcoded list stays the
    /// floor: this set can only add names, so a resolve without R behaves as
    /// before.
    pub fn with_base_packages(mut self, names: impl IntoIterator<Item = String>) -> Self {
        self.extra_base
            .extend(names.into_iter().map(|n| n.to_ascii_lowercase()));
        self
    }

    fn is_base(&self, name: &str) -> bool {
        is_base_package(name) || self.extra_base.contains(&name.to_ascii_lowercase())
    }

    /// Dependencies for the lockfile `requires` field, without base packages.
    /// Registries already drop the hardcoded ones, but not the names that only
    /// the active R knows, and a `requires` entry with no locked package fails
    /// `--frozen` validation.
    fn non_base_deps(&self, deps: &[Dep]) -> Vec<Dep> {
        deps.iter()
            .filter(|d| !self.is_base(&d.name))
            .cloned()
            .collect()
    }

    pub fn with_strategy(mut self, strategy: ResolutionStrategy) -> Self {
        self.strategy = strategy;
        self
    }

    /// Resolve all manifest dependencies into a `Lockfile`.
    ///
    /// Handles diamond dependencies: when a package is encountered again with a
    /// new constraint, we check that the already-resolved version satisfies it
    /// rather than treating it as a conflict.
    ///
    /// `actual_r_version` should be the version string of the currently-active R
    /// binary (e.g. `"4.4.2"`). When provided it is recorded verbatim in the
    /// lockfile so that `uvr sync` can detect R version changes and re-install.
    /// Falls back to the manifest constraint when `None`.
    ///
    /// `bioc_version` is the Bioconductor release the registry chain was built
    /// against (e.g. `"3.19"`), recorded in the lockfile so it is fully
    /// self-describing. Callers used to patch the field in afterwards, so any
    /// path that forgot got `None` and `sync` fell back to the literal
    /// `"release"` URL segment (#153). `None` means no Bioc registry is in play.
    ///
    /// `pre_resolved` contains packages already resolved outside the registry
    /// chain (e.g. GitHub packages resolved via the GitHub API). These are
    /// injected into the resolution and their transitive deps flow through the
    /// normal registry resolution.
    pub fn resolve(
        &self,
        manifest: &Manifest,
        actual_r_version: Option<&str>,
        bioc_version: Option<&str>,
        pre_resolved: HashMap<String, crate::registry::PackageInfo>,
    ) -> Result<Lockfile> {
        let r_version = actual_r_version
            .map(str::to_string)
            .or_else(|| manifest.project.r_version.clone())
            .unwrap_or_else(|| "*".to_string());

        // The registry lookup each package gets under the strategy (#193).
        let lookup = |name: &str, constraint: Option<&str>| {
            let lowest = match self.strategy {
                ResolutionStrategy::Highest => false,
                ResolutionStrategy::Lowest => true,
                ResolutionStrategy::LowestDirect => {
                    manifest.dependencies.contains_key(name)
                        || manifest.dev_dependencies.contains_key(name)
                }
            };
            if lowest {
                self.registry.resolve_package_lowest(name, constraint)
            } else {
                self.registry.resolve_package(name, constraint)
            }
        };

        // #195: an override replaces every requirement on its package, and a
        // constraint is added to them. Lookups and checks see the result.
        let effective = |name: &str, requested: Option<String>| -> Option<String> {
            if let Some(version) = manifest.override_dependencies.get(name) {
                return Some(format!("=={version}"));
            }
            let bound = |c: &str| !c.trim().is_empty() && c.trim() != "*";
            match manifest.constraint_dependencies.get(name) {
                Some(c) if bound(c) => Some(match requested.filter(|r| bound(r)) {
                    Some(r) => format!("{r}, {c}"),
                    None => c.clone(),
                }),
                _ => requested,
            }
        };

        let mut resolution: Resolution = HashMap::new();
        let mut graph = DependencyGraph::default();
        // Track which names we've pushed into the queue to avoid redundant
        // resolve calls (constraint checks for already-resolved still run).
        let mut queued: HashSet<String> = HashSet::new();
        // Track all constraints seen per package for re-resolution on conflict.
        let mut seen_constraints: HashMap<String, Vec<String>> = HashMap::new();

        // Track which root packages come from dev-dependencies only.
        let mut dev_roots: HashSet<String> = HashSet::new();

        // Seed from manifest direct dependencies + dev-dependencies.
        let mut pending: VecDeque<(String, Option<String>)> = manifest
            .dependencies
            .iter()
            .map(|(name, spec)| (name.clone(), spec.version_req().map(str::to_string)))
            .collect();
        // Add dev-dependencies to the queue.
        for (name, spec) in &manifest.dev_dependencies {
            let constraint = spec.version_req().map(str::to_string);
            pending.push_back((name.clone(), constraint));
            // Only mark as dev root if not also in regular dependencies.
            if !manifest.dependencies.contains_key(name) {
                dev_roots.insert(name.clone());
            }
        }
        for (name, constraint) in &pending {
            queued.insert(name.clone());
            if let Some(c) = effective(name, constraint.clone()) {
                if !c.is_empty() && c != "*" {
                    seen_constraints.entry(name.clone()).or_default().push(c);
                }
            }
        }

        while let Some((name, requested)) = pending.pop_front() {
            if self.is_base(&name) {
                continue;
            }
            let constraint = effective(&name, requested);

            // Record the constraint for future re-resolution checks.
            if let Some(c) = &constraint {
                if !c.is_empty() && c != "*" {
                    let constraints = seen_constraints.entry(name.clone()).or_default();
                    if !constraints.contains(c) {
                        constraints.push(c.clone());
                    }
                }
            }

            // If already resolved, validate the new constraint against the
            // existing version — this is the diamond-dependency case.
            if let Some(existing) = resolution.get(&name) {
                if let Some(c) = &constraint {
                    if !c.is_empty() && c != "*" {
                        let req = parse_version_req(c)?;
                        if !version_matches_req(&existing.version, &req) {
                            // A pre-resolved package must never re-resolve
                            // past its pinned version: for selective-update
                            // pins the locked version IS the resolution
                            // (#127), and for git deps swapping to a registry
                            // version would silently change the source. The
                            // first-encounter path already errors on a
                            // constraint mismatch; without this guard, a
                            // second encounter (pinned package that is both a
                            // direct dep and a transitive dep of the target)
                            // would fall through to a live registry lookup
                            // and quietly override the pin.
                            if pre_resolved.contains_key(&name) {
                                return Err(UvrError::VersionConflict {
                                    package: name.clone(),
                                    required: c.clone(),
                                    conflicting: existing.version.to_string(),
                                });
                            }
                            // Try re-resolving with the stricter constraint.
                            if let Ok(new_info) = lookup(&name, Some(c.as_str())) {
                                // Verify the new version satisfies ALL prior constraints.
                                let all_ok = seen_constraints
                                    .get(&name)
                                    .map(|cs| {
                                        cs.iter().all(|prev| {
                                            parse_version_req(prev)
                                                .map(|r| version_matches_req(&new_info.version, &r))
                                                .unwrap_or(false)
                                        })
                                    })
                                    .unwrap_or(true);
                                if all_ok {
                                    // Re-resolve succeeded: update the resolution in place.
                                    resolution.insert(
                                        name.clone(),
                                        ResolvedPackage {
                                            name: name.clone(),
                                            version: new_info.version,
                                            source: new_info.source,
                                            checksum: new_info.checksum,
                                            requires: self.non_base_deps(&new_info.requires),
                                            raw_version: new_info.raw_version,
                                            url: new_info.url,
                                            system_requirements: new_info.system_requirements,
                                            subdirectory: new_info.subdirectory,
                                        },
                                    );
                                    // Rebuild graph edges for the re-resolved package.
                                    graph.add_node(&name);
                                    for dep in &new_info.requires {
                                        if self.is_base(&dep.name) {
                                            continue;
                                        }
                                        graph.add_edge(&name, &dep.name);
                                        if !queued.contains(&dep.name) {
                                            queued.insert(dep.name.clone());
                                            pending.push_back((
                                                dep.name.clone(),
                                                dep.constraint.clone(),
                                            ));
                                        } else if dep.constraint.is_some() {
                                            pending.push_back((
                                                dep.name.clone(),
                                                dep.constraint.clone(),
                                            ));
                                        }
                                    }
                                    continue;
                                }
                            }
                            // Re-resolution failed or new version doesn't satisfy all constraints.
                            return Err(UvrError::VersionConflict {
                                package: name.clone(),
                                required: c.clone(),
                                conflicting: existing.version.to_string(),
                            });
                        }
                    }
                }
                continue;
            }

            // Use pre-resolved info (e.g. GitHub packages) if available,
            // otherwise fall back to the registry chain.
            //
            // The registry path (`resolve_package`) honours the version
            // constraint via its own resolution logic; the pre_resolved
            // path bypasses the registry, so the constraint check has to
            // happen here too — otherwise a `Remotes:`-resolved github
            // version could silently violate a parent's `Imports: foo
            // (>= 1.0.0)` (#84 review).
            let info = if let Some(pi) = pre_resolved.get(&name) {
                // A git package stays at its commit; an override cannot
                // select another version of it (#195).
                if manifest.override_dependencies.contains_key(&name)
                    && !matches!(
                        pi.source,
                        PackageSource::Cran
                            | PackageSource::Bioconductor
                            | PackageSource::Custom { .. }
                    )
                {
                    return Err(UvrError::Other(format!(
                        "[override-dependencies] names '{name}', which comes from {}. \
                         An override applies only to CRAN, Bioconductor, and custom \
                         repository packages; pin a git dependency with its `rev`.",
                        pi.source
                    )));
                }
                if let Some(c) = &constraint {
                    if !c.is_empty() && c != "*" {
                        let req = parse_version_req(c)?;
                        if !version_matches_req(&pi.version, &req) {
                            return Err(UvrError::VersionConflict {
                                package: name.clone(),
                                required: c.clone(),
                                conflicting: pi.version.to_string(),
                            });
                        }
                    }
                }
                pi.clone()
            } else {
                lookup(&name, constraint.as_deref()).map_err(|e| {
                    match (e, manifest.override_dependencies.get(&name)) {
                        (UvrError::NoMatchingVersion { .. }, Some(version)) => {
                            UvrError::Other(format!(
                                "No repository has {name} {version}, which \
                                 [override-dependencies] requires"
                            ))
                        }
                        (e, _) => e,
                    }
                })?
            };

            graph.add_node(&name);
            for dep in &info.requires {
                if self.is_base(&dep.name) {
                    continue;
                }
                graph.add_edge(&name, &dep.name);

                if resolution.contains_key(&dep.name) {
                    // Already resolved: still need to validate the constraint.
                    if dep.constraint.is_some() {
                        pending.push_back((dep.name.clone(), dep.constraint.clone()));
                    }
                } else if !queued.contains(&dep.name) {
                    // Not yet queued: queue it with its constraint.
                    queued.insert(dep.name.clone());
                    pending.push_back((dep.name.clone(), dep.constraint.clone()));
                } else {
                    // Already queued but not resolved: push a constraint-check entry
                    // so it gets validated once resolved.
                    if dep.constraint.is_some() {
                        pending.push_back((dep.name.clone(), dep.constraint.clone()));
                    }
                }
            }

            resolution.insert(
                name.clone(),
                ResolvedPackage {
                    name: name.clone(),
                    version: info.version,
                    source: info.source,
                    checksum: info.checksum,
                    requires: self.non_base_deps(&info.requires),
                    url: info.url,
                    raw_version: info.raw_version,
                    system_requirements: info.system_requirements,
                    subdirectory: info.subdirectory,
                },
            );
        }

        // Validate the graph has no cycles (topo sort will error on cycles).
        graph.topological_sort()?;

        // A low pick is often replaced by a higher one when a stricter
        // constraint arrives later, and the dependencies of the replaced
        // version stay behind. Drop what no selected version requires.
        // Highest resolution keeps its output unchanged.
        if self.strategy != ResolutionStrategy::Highest {
            let roots: HashSet<&str> = manifest
                .dependencies
                .keys()
                .chain(manifest.dev_dependencies.keys())
                .map(String::as_str)
                .collect();
            let orphans: Vec<String> = find_dev_only_packages(&resolution, &roots)
                .into_iter()
                .map(str::to_string)
                .collect();
            for name in orphans {
                resolution.remove(&name);
            }
        }

        for note in override_notes(manifest, &resolution) {
            debug!("{note}");
        }

        // Determine which packages are dev-only: reachable exclusively from
        // dev_roots, not from any regular dependency root.
        let non_dev_roots: HashSet<&str> =
            manifest.dependencies.keys().map(String::as_str).collect();
        let dev_only_pkgs: HashSet<String> = find_dev_only_packages(&resolution, &non_dev_roots)
            .into_iter()
            .map(str::to_string)
            .collect();

        // Build packages sorted alphabetically for the lockfile (diffs).
        let mut packages: Vec<LockedPackage> = resolution
            .into_values()
            .map(|r| {
                let is_dev = dev_only_pkgs.contains(&r.name);
                LockedPackage {
                    name: r.name,
                    version: r.version.to_string(),
                    source: r.source,
                    raw_version: r.raw_version,
                    // Empty url = pinned from a legacy lockfile entry that had
                    // none (locked_to_package_info) — keep it absent rather
                    // than round-tripping `""` into the lockfile.
                    url: (!r.url.is_empty()).then_some(r.url),
                    checksum: r.checksum,
                    subdirectory: r.subdirectory,
                    requires: r.requires.into_iter().map(|d| d.name).collect(),
                    system_requirements: r.system_requirements,
                    dev: is_dev,
                }
            })
            .collect();
        packages.sort_by(|a, b| a.name.cmp(&b.name));

        Ok(Lockfile {
            manifest_fingerprint: Some(manifest.lock_fingerprint()?),
            r: crate::lockfile::RVersionPin {
                version: r_version,
                bioc_version: bioc_version.map(str::to_string),
                resolved_as_of: None,
            },
            packages,
        })
    }
}

/// Convert a locked package back into a `PackageInfo` so it can be injected
/// into resolution as a pin via `pre_resolved` (selective `uvr update`,
/// #127). The resolver constraint-checks `pre_resolved` versions (the #84
/// guard), so a freshly-updated package that needs a newer version of a
/// pinned one fails with an explicit `VersionConflict` instead of producing
/// a self-inconsistent lockfile. The guard covers both the first encounter
/// of a pinned name and later, stricter constraints arriving via the
/// diamond path — a pin is never re-resolved past its version. `requires`
/// carries names only (the lockfile stores no constraints), which is fine
/// for pins: their deps are themselves pinned or resolve fresh with real
/// registry constraints.
pub fn locked_to_package_info(p: &LockedPackage) -> Result<PackageInfo> {
    crate::registry::github::validate_nested_lock_entry(p)?;
    let version = parse_locked_version(&p.version).map_err(|e| {
        UvrError::Other(format!(
            "Locked version {} of {} is not parseable: {e}",
            p.version, p.name
        ))
    })?;
    Ok(PackageInfo {
        name: p.name.clone(),
        version,
        source: p.source.clone(),
        checksum: p.checksum.clone(),
        requires: p
            .requires
            .iter()
            .map(|n| Dep {
                name: n.clone(),
                constraint: None,
            })
            .collect(),
        url: p.url.clone().unwrap_or_default(),
        raw_version: p.raw_version.clone(),
        system_requirements: p.system_requirements.clone(),
        subdirectory: p.subdirectory.clone(),
    })
}

/// What each `[override-dependencies]` entry did (#195): the version it
/// selected, and each requirement in the resolution that the version breaks.
fn override_notes(manifest: &Manifest, resolution: &Resolution) -> Vec<String> {
    let shown = |p: &ResolvedPackage| {
        p.raw_version
            .clone()
            .unwrap_or_else(|| p.version.to_string())
    };
    let mut notes = Vec::new();
    for (name, forced) in &manifest.override_dependencies {
        let Some(pkg) = resolution.get(name) else {
            continue;
        };
        notes.push(format!(
            "override {name} = \"{forced}\" selects {name} {}",
            shown(pkg)
        ));
        let mut requirements: Vec<(String, &str)> = manifest
            .dependencies
            .get(name)
            .into_iter()
            .chain(manifest.dev_dependencies.get(name))
            .filter_map(|spec| Some(("uvr.toml".to_string(), spec.version_req()?)))
            .collect();
        for p in resolution.values() {
            for dep in p.requires.iter().filter(|d| &d.name == name) {
                if let Some(req) = &dep.constraint {
                    requirements.push((format!("{} {}", p.name, shown(p)), req));
                }
            }
        }
        requirements.sort();
        requirements.dedup();
        for (requester, req) in requirements {
            if parse_version_req(req).is_ok_and(|r| !version_matches_req(&pkg.version, &r)) {
                notes.push(format!(
                    "override {name} = \"{forced}\" ignores {requester}'s requirement {name} ({req})"
                ));
            }
        }
    }
    notes
}

/// Walk the resolved dependency graph from non-dev roots using BFS.
/// Any package NOT reached is dev-only.
fn find_dev_only_packages<'a>(
    resolution: &'a Resolution,
    non_dev_roots: &HashSet<&str>,
) -> HashSet<&'a str> {
    // BFS from non-dev roots to find all packages reachable from production deps.
    let mut reachable: HashSet<&str> = HashSet::new();
    let mut queue: VecDeque<&str> = non_dev_roots
        .iter()
        .filter(|name| resolution.contains_key(**name))
        .copied()
        .collect();

    while let Some(name) = queue.pop_front() {
        if !reachable.insert(name) {
            continue;
        }
        if let Some(pkg) = resolution.get(name) {
            for req in &pkg.requires {
                let req = req.name.as_str();
                if !reachable.contains(req) && resolution.contains_key(req) {
                    queue.push_back(req);
                }
            }
        }
    }

    // Any resolved package not reachable from non-dev roots is dev-only.
    resolution
        .keys()
        .filter(|name| !reachable.contains(name.as_str()))
        .map(String::as_str)
        .collect()
}

/// The base packages of R 4.6, plus `R` itself (for `Depends: R (>= …)`).
/// Commands that do not start R use only this list. `uvr lock` adds the names
/// that the active R reports (`Resolver::with_base_packages`).
const BASE_PACKAGES: &[&str] = &[
    "R",
    "base",
    "compiler",
    "datasets",
    "grDevices",
    "graphics",
    "grid",
    "methods",
    "parallel",
    "splines",
    "stats",
    "stats4",
    "tcltk",
    "tools",
    "utils",
];

pub fn is_base_package(name: &str) -> bool {
    BASE_PACKAGES.iter().any(|b| b.eq_ignore_ascii_case(name))
}

/// Check if a version satisfies a requirement, ignoring semver pre-release semantics.
///
/// R's 4-component versions (e.g. `1.18.2.1`) are encoded as semver pre-releases
/// (`1.18.2-4.1`), but semver pre-releases have lower precedence than releases,
/// which breaks constraint matching (e.g. `>=1.13.0` won't match `1.18.2-4.1`).
/// This function strips the pre-release tag before checking the constraint.
/// Compare two normalized versions the way R does.
///
/// [`normalize_version`] encodes R's 4th and later components as a semver
/// pre-release (`1.0.8.3` → `1.0.8-4.3`), and semver sorts a pre-release
/// *below* its release, so plain `Version::cmp` puts 1.0.8.3 before 1.0.8.
/// R puts it after: `1.0.8 < 1.0.8.3 < 1.0.8.3.1 < 1.0.9`. Here a version
/// with extra components sorts above the same version without them, and the
/// extra components compare numerically. R versions are all-numeric, so
/// every pre-release uvr sees is this encoding.
pub fn r_version_cmp(a: &Version, b: &Version) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    (a.major, a.minor, a.patch)
        .cmp(&(b.major, b.minor, b.patch))
        .then_with(|| match (a.pre.is_empty(), b.pre.is_empty()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => a.pre.cmp(&b.pre),
        })
}

/// Whether `version` satisfies `req`, comparing in R's order ([`r_version_cmp`]).
///
/// semver's own `matches` both misorders 4-part versions and refuses
/// pre-releases outside their own `major.minor.patch`, which would hide
/// every 4-part release from a range. `==`, `>`, `>=`, `<` and `<=` with a
/// full version (all R constraints, which [`parse_version_req`] pads) are
/// evaluated with [`r_version_cmp`]. Caret, tilde and partial comparators
/// keep semver's bounds on the `major.minor.patch` part (#130), with the
/// lower bound also enforced in R's order.
pub fn version_matches_req(version: &Version, req: &VersionReq) -> bool {
    req.comparators
        .iter()
        .all(|c| comparator_matches(c, version))
}

fn comparator_matches(c: &semver::Comparator, version: &Version) -> bool {
    use semver::Op;
    use std::cmp::Ordering;
    let full = match (c.minor, c.patch) {
        (Some(minor), Some(patch)) => Some(Version {
            major: c.major,
            minor,
            patch,
            pre: c.pre.clone(),
            build: semver::BuildMetadata::EMPTY,
        }),
        _ => None,
    };
    let ord = full.as_ref().map(|target| r_version_cmp(version, target));
    match (c.op, ord) {
        (Op::Exact, Some(o)) => o == Ordering::Equal,
        (Op::Greater, Some(o)) => o == Ordering::Greater,
        (Op::GreaterEq, Some(o)) => o != Ordering::Less,
        (Op::Less, Some(o)) => o == Ordering::Less,
        (Op::LessEq, Some(o)) => o != Ordering::Greater,
        _ => {
            // Caret, tilde, wildcard or a partial version: semver's range on
            // the release part, so `^1.0.8` admits 1.0.8.3 (#130). Not for a
            // partial `==`: `== 1.0` must not admit 1.0.0.3.
            if ord == Some(Ordering::Less) {
                return false;
            }
            let mut release_only = c.clone();
            release_only.pre = semver::Prerelease::EMPTY;
            let single = VersionReq {
                comparators: vec![release_only],
            };
            let base = Version::new(version.major, version.minor, version.patch);
            if c.op == Op::Exact && !version.pre.is_empty() {
                return single.matches(version);
            }
            single.matches(&base)
        }
    }
}

/// Parse a version constraint string into a `semver::VersionReq`.
///
/// R version constraints may use 1 or 2 components (e.g. `> 2.4`), but semver
/// requires 3. We pad with `.0` so that `> 2.4` becomes `> 2.4.0`.
pub fn parse_version_req(s: &str) -> Result<VersionReq> {
    let s = s.trim();
    if s == "*" || s.is_empty() {
        return Ok(VersionReq::STAR);
    }
    // Normalize and pad each comparator's version to 3 components.
    // The `-` → `.` substitution is applied only to the version component,
    // not the full string, to avoid mangling operator tokens.
    let padded = normalize_version_in_req(s);
    VersionReq::parse(&padded).map_err(UvrError::Semver)
}

/// Normalize and pad version numbers in a requirement string.
///
/// The version component of each comparator goes through [`normalize_version`],
/// so constraints get the same treatment as versions themselves: R's `-` → `.`
/// equivalence, leading-zero stripping (`>= 0.03-11` → `>= 0.3.11`), padding to
/// 3 components (`> 2.4` → `> 2.4.0`), and 4+-component encoding as a semver
/// pre-release (`>= 1.6.9.27` → `>= 1.6.9-4.27`). CRAN DESCRIPTIONs use such
/// constraints routinely (RcppArmadillo, Matrix, h2o…); they used to fail
/// semver parsing and be silently treated as unconstrained (#149 follow-up).
///
/// [`version_matches_req`] compares in R's order, so `1.6.9` does not
/// satisfy `>= 1.6.9-4.27` even though semver alone would say it does.
fn normalize_version_in_req(s: &str) -> String {
    s.split(',')
        .map(|part| {
            let part = part.trim();
            // Find where the version number starts (after operator chars and spaces)
            let ver_start = part
                .find(|c: char| c.is_ascii_digit())
                .unwrap_or(part.len());
            let (prefix, ver) = part.split_at(ver_start);
            if ver.is_empty() {
                return part.to_string();
            }
            // R writes exact-version constraints as `==`; semver spells it `=`.
            let prefix = prefix.replace("==", "=");
            format!("{prefix}{}", normalize_version(ver))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Normalize an R version string to semver.
///
/// - Replaces `-` with `.` (e.g. `"1.1-3"` → `"1.1.3"`)
/// - Strips leading zeros from each component (semver forbids them):
///   `"2026.03.11"` → `"2026.3.11"`
/// - Pads to three components
/// - Preserves 4th+ components as semver pre-release (e.g. `"1.0.12.2"` → `"1.0.12-4.2"`,
///   `"1.2.3.4.5"` → `"1.2.3-4.4.5"`) so that `1.0.12.1` and `1.0.12.2` are
///   distinguishable. Semver sorts these pre-releases *below* `1.0.12`, so
///   compare with [`r_version_cmp`] / [`version_matches_req`], never with
///   `Version::cmp` or `VersionReq::matches`.
///   Note: `raw_version` is always used for URLs, not this normalized form.
pub fn normalize_version(v: &str) -> String {
    let v = v.replace('-', ".");
    let parts: Vec<String> = v
        .split('.')
        .map(|p| {
            // Parse as u64 to strip leading zeros, fall back to raw string.
            p.parse::<u64>()
                .map(|n| n.to_string())
                .unwrap_or_else(|_| p.to_string())
        })
        .collect();
    let base = match parts.len() {
        0 => return "0.0.0".to_string(),
        1 => format!("{}.0.0", parts[0]),
        2 => format!("{}.{}.0", parts[0], parts[1]),
        _ => format!("{}.{}.{}", parts[0], parts[1], parts[2]),
    };
    // R allows 4+-component versions (e.g. Rcpp 1.0.12.2, data.table dev builds).
    // Encode every trailing component as a semver pre-release so versions remain
    // distinguishable and correctly ordered (#130). A 4-component version keeps
    // its historical form (`1.2.3.4` → `1.2.3-4.4`) for lockfile compatibility;
    // 5th+ components append as further dotted pre-release identifiers
    // (`1.2.3.4.5` → `1.2.3-4.4.5`), and semver's numeric identifier ordering
    // keeps `1.2.3-4.4.5 < 1.2.3-4.4.6` and `1.2.3-4.4 < 1.2.3-4.4.5`.
    if parts.len() >= 4 {
        format!("{base}-4.{}", parts[3..].join("."))
    } else {
        base
    }
}

/// Parse a version string from `uvr.lock` (or an exact-version lookup).
///
/// Lockfiles store already-normalized semver strings such as `"1.18.6-4.1"`
/// (from R `"1.18.6.1"`) or `"1.2.3-4.4.5"` (from `"1.2.3.4.5"`). Calling
/// [`normalize_version`] a second time on such a string turns `-4.` into extra
/// numeric components and inserts another `4.` (`"1.18.6-4.4.1"`, #342). Parse
/// valid semver directly unless the pre-release is a single all-digit R
/// 4th-part suffix (e.g. `"14.2.2-1"`), and fall back to [`normalize_version`]
/// for legacy or hand-edited raw R versions (e.g. `"1.1-3"`, `"1.18.6.1"`).
pub fn parse_locked_version(v: &str) -> Result<Version> {
    if let Ok(parsed) = Version::parse(v) {
        if parsed.pre.is_empty() || !looks_like_r_dash_fourth(parsed.pre.as_str()) {
            return Ok(parsed);
        }
    }
    Version::parse(&normalize_version(v)).map_err(UvrError::Semver)
}

/// True for a single all-ASCII-digit pre-release such as `"1"` in R's
/// `"14.2.2-1"` (which [`normalize_version`] encodes as `"14.2.2-4.1"`), false
/// for already-normalized dotted pre-releases such as `"4.1"`, `"4.9000"`, or
/// `"4.4.5"`.
fn looks_like_r_dash_fourth(pre: &str) -> bool {
    !pre.is_empty() && pre.bytes().all(|b| b.is_ascii_digit())
}

/// Sort `packages` into topological install order using their `requires` fields.
/// Packages already installed (not in `all_names`) are treated as satisfied.
pub fn topological_install_order(packages: &[LockedPackage]) -> Result<Vec<&LockedPackage>> {
    let mut graph = DependencyGraph::default();
    let pkg_set: HashSet<&str> = packages.iter().map(|p| p.name.as_str()).collect();

    for pkg in packages {
        graph.add_node(&pkg.name);
        for req in &pkg.requires {
            if pkg_set.contains(req.as_str()) {
                graph.add_edge(&pkg.name, req);
            }
        }
    }

    let order = graph.topological_sort()?;
    let order_index: HashMap<&str, usize> = order
        .iter()
        .enumerate()
        .map(|(i, n)| (n.as_str(), i))
        .collect();

    let mut sorted: Vec<&LockedPackage> = packages.iter().collect();
    sorted.sort_by_key(|p| {
        order_index
            .get(p.name.as_str())
            .copied()
            .unwrap_or(usize::MAX)
    });
    Ok(sorted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::DependencySpec;
    use crate::registry::Dep;

    #[test]
    fn normalize_versions() {
        assert_eq!(normalize_version("3.4.4"), "3.4.4");
        assert_eq!(normalize_version("1.1-3"), "1.1.3");
        assert_eq!(normalize_version("2.0"), "2.0.0");
        assert_eq!(normalize_version("4"), "4.0.0");
        // Date-style versions with leading zeros (e.g. prodlim 2026.03.11)
        assert_eq!(normalize_version("2026.03.11"), "2026.3.11");
        assert_eq!(normalize_version("2023.03.01"), "2023.3.1");
        // 4-component versions (e.g. Rcpp 1.0.12.2) → semver pre-release.
        // This exact format is load-bearing: it's what existing lockfiles
        // contain, so it must never change (#130 kept it byte-identical).
        assert_eq!(normalize_version("1.0.12.2"), "1.0.12-4.2");
        assert_eq!(normalize_version("1.0.12.1"), "1.0.12-4.1");
        assert_eq!(normalize_version("1.2.3.4"), "1.2.3-4.4");
        // 5th+ components are preserved, not dropped (#130)
        assert_eq!(normalize_version("1.2.3.4.5"), "1.2.3-4.4.5");
        assert_eq!(normalize_version("1.2.3.4.6"), "1.2.3-4.4.6");
        assert_ne!(
            normalize_version("1.2.3.4.5"),
            normalize_version("1.2.3.4.6")
        );
        // 4-component versions are distinguishable via semver ordering
        let v1 = Version::parse(&normalize_version("1.0.12.1")).unwrap();
        let v2 = Version::parse(&normalize_version("1.0.12.2")).unwrap();
        assert!(v1 < v2);
        // 5-component ordering: 4.4 < 4.4.5 < 4.4.6 as pre-release identifiers
        let v4 = Version::parse(&normalize_version("1.2.3.4")).unwrap();
        let v5 = Version::parse(&normalize_version("1.2.3.4.5")).unwrap();
        let v6 = Version::parse(&normalize_version("1.2.3.4.6")).unwrap();
        assert!(v4 < v5);
        assert!(v5 < v6);
        // Both satisfy >=1.0.12 (pre-release < release, but >=1.0.12-0 matches)
        // and the raw_version is used for URL construction anyway
    }

    #[test]
    fn parse_constraints() {
        assert!(parse_version_req("*").is_ok());
        assert!(parse_version_req(">=3.0.0").is_ok());
        assert!(parse_version_req(">= 1.0.0").is_ok());
    }

    #[test]
    fn parse_constraints_with_r_style_versions() {
        // Real CRAN constraint shapes that used to fail semver parsing and be
        // silently dropped as unconstrained (#149 follow-up):
        // 4+ components (RcppArmadillo, h2o, airGR)…
        let req = parse_version_req(">= 1.6.9.27").expect("4-component constraint");
        assert!(req.matches(&Version::parse(&normalize_version("1.6.9.30")).unwrap()));
        assert!(!req.matches(&Version::parse(&normalize_version("1.6.9.20")).unwrap()));
        assert!(req.matches(&Version::parse(&normalize_version("1.7.0")).unwrap()));
        // …dash forms with 4 effective components (Matrix >= 1.2-7.1)…
        let req = parse_version_req(">= 1.2-7.1").expect("dash 4-component constraint");
        assert!(req.matches(&Version::parse(&normalize_version("1.3-0")).unwrap()));
        // …and leading zeros (R2jags >= 0.03-11).
        let req = parse_version_req(">= 0.03-11").expect("leading-zero constraint");
        assert!(req.matches(&Version::parse(&normalize_version("0.5.7")).unwrap()));
        assert!(!req.matches(&Version::parse(&normalize_version("0.2.0")).unwrap()));
        // …and R's `==` exact-version operator (semver spells it `=`).
        let req = parse_version_req("== 0.1.0").expect("double-equals constraint");
        assert!(req.matches(&Version::parse("0.1.0").unwrap()));
        assert!(!req.matches(&Version::parse("0.1.1").unwrap()));
    }

    #[test]
    fn parse_constraint_with_alphanumeric_dash_tail() {
        // #151 verification: R versions never carry semver pre-release tags,
        // so `-` is always a component separator. An alphanumeric tail like
        // `2.0.0-rc1` is encoded the same way as any 4th component
        // (`2.0.0-4.rc1`) and must parse rather than error out as corrupted
        // semver.
        let req = parse_version_req("<=2.0.0-rc1").expect("alphanumeric dash tail");
        assert!(req.matches(&Version::parse(&normalize_version("1.9.0")).unwrap()));
        assert!(parse_version_req(">= 1.0.0-rc1").is_ok());
    }

    struct MockRegistry {
        packages: HashMap<String, PackageInfo>,
    }

    impl PackageRegistry for MockRegistry {
        fn resolve_package(&self, name: &str, _constraint: Option<&str>) -> Result<PackageInfo> {
            self.packages
                .get(name)
                .cloned()
                .ok_or_else(|| UvrError::PackageNotFound(name.to_string()))
        }
    }

    fn make_pkg(
        name: &str,
        version: &str,
        requires: Vec<(&str, Option<&str>)>,
    ) -> (String, PackageInfo) {
        (
            name.to_string(),
            PackageInfo {
                name: name.to_string(),
                version: Version::parse(version).unwrap(),
                source: PackageSource::Cran,
                checksum: None,
                requires: requires
                    .into_iter()
                    .map(|(n, c)| Dep {
                        name: n.to_string(),
                        constraint: c.map(str::to_string),
                    })
                    .collect(),
                url: format!("https://cran.r-project.org/{name}_{version}.tar.gz"),
                raw_version: None,
                system_requirements: None,
                subdirectory: None,
            },
        )
    }

    #[test]
    fn resolve_transitive() {
        let mut packages = HashMap::new();
        packages.extend([
            make_pkg("ggplot2", "3.4.4", vec![("dplyr", None), ("scales", None)]),
            make_pkg("dplyr", "1.1.4", vec![("rlang", Some(">=1.0.0"))]),
            make_pkg("scales", "1.3.0", vec![]),
            make_pkg("rlang", "1.1.4", vec![]),
        ]);
        let registry = MockRegistry { packages };
        let resolver = Resolver::new(&registry);

        let mut manifest = Manifest::new("test", None);
        manifest.add_dep("ggplot2".into(), DependencySpec::Version("*".into()), false);

        let lockfile = resolver
            .resolve(&manifest, None, None, HashMap::new())
            .unwrap();
        assert_eq!(lockfile.packages.len(), 4);
        assert!(lockfile.get_package("rlang").is_some());
        // URL is stored
        assert!(lockfile.get_package("ggplot2").unwrap().url.is_some());
    }

    fn newbase_registry() -> MockRegistry {
        // `newbase` stands for a base package that a newer R adds: CRAN
        // packages import it, but no registry serves it.
        let mut packages = HashMap::new();
        packages.extend([
            make_pkg("pkga", "1.0.0", vec![("newbase", None), ("rlang", None)]),
            make_pkg("rlang", "1.1.4", vec![]),
        ]);
        MockRegistry { packages }
    }

    #[test]
    fn unknown_base_package_without_r_goes_to_registry() {
        // #169: without the active R's list, the hardcoded list decides.
        let registry = newbase_registry();
        let mut manifest = Manifest::new("test", None);
        manifest.add_dep("pkga".into(), DependencySpec::Version("*".into()), false);
        let result = Resolver::new(&registry).resolve(&manifest, None, None, HashMap::new());
        assert!(matches!(result, Err(UvrError::PackageNotFound(n)) if n == "newbase"));
    }

    #[test]
    fn base_packages_from_r_are_skipped_and_kept_out_of_requires() {
        let registry = newbase_registry();
        let mut manifest = Manifest::new("test", None);
        manifest.add_dep("pkga".into(), DependencySpec::Version("*".into()), false);
        // Mixed case: R package names compare case-insensitively here, as in
        // `is_base_package`.
        let lockfile = Resolver::new(&registry)
            .with_base_packages(["NewBase".to_string()])
            .resolve(&manifest, None, None, HashMap::new())
            .unwrap();
        assert!(lockfile.get_package("newbase").is_none());
        // A `requires` entry with no locked package would fail `--frozen`.
        assert_eq!(
            lockfile.get_package("pkga").unwrap().requires,
            vec!["rlang"]
        );
    }

    #[test]
    fn base_packages_from_r_keep_hardcoded_floor() {
        // The R list only adds names: one that lacks `stats` must not send
        // `stats` to the registry.
        let mut packages = HashMap::new();
        packages.extend([make_pkg("pkga", "1.0.0", vec![("stats", None)])]);
        let registry = MockRegistry { packages };
        let mut manifest = Manifest::new("test", None);
        manifest.add_dep("pkga".into(), DependencySpec::Version("*".into()), false);
        let lockfile = Resolver::new(&registry)
            .with_base_packages(["base".to_string()])
            .resolve(&manifest, None, None, HashMap::new())
            .unwrap();
        assert_eq!(lockfile.packages.len(), 1);
    }

    #[test]
    fn resolve_records_bioc_version() {
        // #153: the Bioc release must land in the lockfile from resolve()
        // itself, not depend on every caller remembering to patch it in
        // afterwards — a forgotten patch made `sync` fall back to the
        // literal "release" URL segment.
        let registry = MockRegistry {
            packages: HashMap::from([make_pkg("limma", "3.58.1", vec![])]),
        };
        let resolver = Resolver::new(&registry);
        let mut manifest = Manifest::new("test", None);
        manifest.add_dep("limma".into(), DependencySpec::Version("*".into()), false);

        let lockfile = resolver
            .resolve(&manifest, None, Some("3.19"), HashMap::new())
            .unwrap();
        assert_eq!(lockfile.r.bioc_version.as_deref(), Some("3.19"));

        // No Bioc registry in play → no release recorded.
        let lockfile = resolver
            .resolve(&manifest, None, None, HashMap::new())
            .unwrap();
        assert_eq!(lockfile.r.bioc_version, None);
    }

    #[test]
    fn diamond_dependency_resolved_correctly() {
        // Both ggplot2 and tidyr need rlang, with different minimum versions.
        // The resolver should pick rlang 1.1.4 (satisfies both) without erroring.
        let mut packages = HashMap::new();
        packages.extend([
            make_pkg("ggplot2", "3.4.4", vec![("rlang", Some(">=1.0.0"))]),
            make_pkg("tidyr", "1.3.0", vec![("rlang", Some(">=1.1.0"))]),
            make_pkg("rlang", "1.1.4", vec![]),
        ]);
        let registry = MockRegistry { packages };
        let resolver = Resolver::new(&registry);

        let mut manifest = Manifest::new("test", None);
        manifest.add_dep("ggplot2".into(), DependencySpec::Version("*".into()), false);
        manifest.add_dep("tidyr".into(), DependencySpec::Version("*".into()), false);

        let lockfile = resolver
            .resolve(&manifest, None, None, HashMap::new())
            .unwrap();
        assert_eq!(lockfile.packages.len(), 3);
        assert_eq!(lockfile.get_package("rlang").unwrap().version, "1.1.4");
    }

    #[test]
    fn genuine_conflict_errors() {
        // ggplot2 needs rlang >= 2.0.0, but only 1.1.4 exists.
        let mut packages = HashMap::new();
        packages.extend([
            make_pkg("ggplot2", "3.4.4", vec![("rlang", Some(">=2.0.0"))]),
            make_pkg("rlang", "1.1.4", vec![]),
        ]);

        struct ConstraintRespectingRegistry {
            packages: HashMap<String, PackageInfo>,
        }
        impl PackageRegistry for ConstraintRespectingRegistry {
            fn resolve_package(&self, name: &str, constraint: Option<&str>) -> Result<PackageInfo> {
                let info = self
                    .packages
                    .get(name)
                    .cloned()
                    .ok_or_else(|| UvrError::PackageNotFound(name.to_string()))?;
                if let Some(c) = constraint {
                    if c != "*" && !c.is_empty() {
                        let req = parse_version_req(c)?;
                        if !version_matches_req(&info.version, &req) {
                            return Err(UvrError::NoMatchingVersion {
                                package: name.to_string(),
                                constraint: c.to_string(),
                            });
                        }
                    }
                }
                Ok(info)
            }
        }

        let registry = ConstraintRespectingRegistry { packages };
        let resolver = Resolver::new(&registry);
        let mut manifest = Manifest::new("test", None);
        manifest.add_dep("ggplot2".into(), DependencySpec::Version("*".into()), false);

        let result = resolver.resolve(&manifest, None, None, HashMap::new());
        assert!(result.is_err());
    }

    #[test]
    fn selective_update_pin_conflict_errors() {
        // #127: `uvr update shiny` holds rlang at its locked 1.1.4 via a
        // pin, but the fresh shiny requires rlang >= 2.0.0. The old
        // merge-after-resolve approach silently wrote the inconsistent pair;
        // pinned resolution must surface an explicit conflict instead.
        let registry = MockRegistry {
            packages: HashMap::from([make_pkg("shiny", "2.0.0", vec![("rlang", Some(">=2.0.0"))])]),
        };
        let resolver = Resolver::new(&registry);
        let mut manifest = Manifest::new("test", None);
        manifest.add_dep("shiny".into(), DependencySpec::Version("*".into()), false);

        let locked = LockedPackage {
            name: "rlang".into(),
            version: "1.1.4".into(),
            source: PackageSource::Cran,
            raw_version: None,
            url: Some("https://cran.r-project.org/rlang_1.1.4.tar.gz".into()),
            checksum: None,
            requires: vec![],
            system_requirements: None,
            dev: false,
            subdirectory: None,
        };
        let pins = HashMap::from([(
            "rlang".to_string(),
            locked_to_package_info(&locked).unwrap(),
        )]);

        let result = resolver.resolve(&manifest, None, None, pins);
        assert!(matches!(
            result,
            Err(UvrError::VersionConflict { ref package, .. }) if package == "rlang"
        ));
    }

    const NESTED_SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    fn nested_locked_package() -> LockedPackage {
        LockedPackage {
            name: "nested".into(),
            version: "0.1.0".into(),
            source: PackageSource::GitHub,
            raw_version: None,
            url: Some(format!(
                "https://api.github.com/repos/owner/repo/tarball/{NESTED_SHA}"
            )),
            checksum: Some(format!("git:{NESTED_SHA}")),
            requires: vec![],
            system_requirements: None,
            dev: false,
            subdirectory: Some("pkgs/nested".into()),
        }
    }

    #[test]
    fn pre_resolved_subdirectory_reaches_the_lockfile() {
        let registry = MockRegistry {
            packages: HashMap::new(),
        };
        let resolver = Resolver::new(&registry);
        let mut manifest = Manifest::new("test", None);
        manifest.add_dep(
            "nested".into(),
            DependencySpec::Detailed(crate::manifest::DetailedDep {
                git: Some("owner/repo".into()),
                subdirectory: Some("pkgs/nested".into()),
                ..Default::default()
            }),
            false,
        );
        let pre_resolved = HashMap::from([(
            "nested".to_string(),
            locked_to_package_info(&nested_locked_package()).unwrap(),
        )]);

        let lockfile = resolver
            .resolve(&manifest, None, None, pre_resolved)
            .unwrap();
        let pkg = lockfile.get_package("nested").unwrap();
        assert_eq!(pkg.subdirectory.as_deref(), Some("pkgs/nested"));
        assert_eq!(pkg.source, PackageSource::GitHub);
        assert_eq!(
            pkg.checksum.as_deref(),
            Some(format!("git:{NESTED_SHA}").as_str())
        );
        assert_eq!(
            pkg.url.as_deref(),
            Some(format!("https://api.github.com/repos/owner/repo/tarball/{NESTED_SHA}").as_str())
        );
    }

    #[test]
    fn locked_to_package_info_carries_subdirectory() {
        let info = locked_to_package_info(&nested_locked_package()).unwrap();
        assert_eq!(info.subdirectory.as_deref(), Some("pkgs/nested"));
    }

    #[test]
    fn locked_to_package_info_rejects_inconsistent_nested_entry() {
        let mut bad_url = nested_locked_package();
        bad_url.url = Some("https://example.com/nested.tar.gz".into());
        assert!(locked_to_package_info(&bad_url).is_err());

        let mut bad_path = nested_locked_package();
        bad_path.subdirectory = Some("../escape".into());
        assert!(locked_to_package_info(&bad_path).is_err());

        let mut short_sha = nested_locked_package();
        short_sha.checksum = Some(format!("git:{}", &NESTED_SHA[..7]));
        assert!(locked_to_package_info(&short_sha).is_err());
    }

    #[test]
    fn selective_update_pin_survives_diamond_reresolution() {
        // #127 review blocker: when the pinned package is BOTH a direct
        // manifest dep and a transitive dep of the updated target — the
        // common real-world shape (`Imports: shiny, rlang` where shiny also
        // needs rlang) — it resolves from the pin on first encounter
        // ("rlang" sorts before "shiny" in the manifest BTreeMap), and
        // shiny's stricter constraint then arrives via the diamond path.
        // That path used to consult the registry directly, silently
        // overriding the pin with a fresh version. It must conflict instead.
        let registry = MockRegistry {
            packages: HashMap::from([
                make_pkg("shiny", "2.0.0", vec![("rlang", Some(">=2.0.0"))]),
                make_pkg("rlang", "2.5.0", vec![]), // registry has a satisfying version
            ]),
        };
        let resolver = Resolver::new(&registry);
        let mut manifest = Manifest::new("test", None);
        manifest.add_dep("rlang".into(), DependencySpec::Version("*".into()), false);
        manifest.add_dep("shiny".into(), DependencySpec::Version("*".into()), false);

        let locked = LockedPackage {
            name: "rlang".into(),
            version: "1.1.4".into(),
            source: PackageSource::Cran,
            raw_version: None,
            url: None,
            checksum: None,
            requires: vec![],
            system_requirements: None,
            dev: false,
            subdirectory: None,
        };
        let pins = HashMap::from([(
            "rlang".to_string(),
            locked_to_package_info(&locked).unwrap(),
        )]);

        let result = resolver.resolve(&manifest, None, None, pins);
        assert!(
            matches!(
                result,
                Err(UvrError::VersionConflict { ref package, .. }) if package == "rlang"
            ),
            "pin must surface a conflict, not silently drift: {result:?}"
        );
    }

    #[test]
    fn selective_update_pin_holds_version() {
        // #127 companion: when the updated package is satisfied by the
        // pinned version, resolution keeps the pin even though the registry
        // has a newer release.
        let registry = MockRegistry {
            packages: HashMap::from([
                make_pkg("shiny", "2.0.0", vec![("rlang", Some(">=1.0.0"))]),
                make_pkg("rlang", "2.5.0", vec![]), // newer version available
            ]),
        };
        let resolver = Resolver::new(&registry);
        let mut manifest = Manifest::new("test", None);
        manifest.add_dep("shiny".into(), DependencySpec::Version("*".into()), false);

        let locked = LockedPackage {
            name: "rlang".into(),
            version: "1.1-4".into(), // R dash form must normalize, not error
            source: PackageSource::Cran,
            raw_version: Some("1.1-4".into()),
            url: None, // legacy entry without url
            checksum: None,
            requires: vec![],
            system_requirements: None,
            dev: false,
            subdirectory: None,
        };
        let pins = HashMap::from([(
            "rlang".to_string(),
            locked_to_package_info(&locked).unwrap(),
        )]);

        let lockfile = resolver.resolve(&manifest, None, None, pins).unwrap();
        assert_eq!(lockfile.get_package("rlang").unwrap().version, "1.1.4");
        assert_eq!(lockfile.get_package("shiny").unwrap().version, "2.0.0");
        // A pin without a url must not round-trip `Some("")` into the lockfile.
        assert_eq!(lockfile.get_package("rlang").unwrap().url, None);
    }

    #[test]
    fn pre_resolved_constraint_violation_errors() {
        // #84 review: a Remotes-resolved github package must still satisfy
        // the parent's `Imports:` constraint. Without the pre_resolved
        // constraint check, a github `handyr 0.0.0` would silently install
        // even when the parent declares `Imports: handyr (>= 1.0.0)`.
        let registry = MockRegistry {
            packages: HashMap::from([make_pkg(
                "airquality",
                "0.1.0",
                vec![("handyr", Some(">=1.0.0"))],
            )]),
        };
        let resolver = Resolver::new(&registry);

        let mut manifest = Manifest::new("test", None);
        manifest.add_dep(
            "airquality".into(),
            DependencySpec::Version("*".into()),
            false,
        );

        // Pre-resolved handyr is too old.
        let mut pre_resolved = HashMap::new();
        pre_resolved.insert(
            "handyr".to_string(),
            PackageInfo {
                name: "handyr".to_string(),
                version: Version::parse("0.0.0").unwrap(),
                source: PackageSource::GitHub,
                checksum: None,
                requires: vec![],
                url: "https://api.github.com/...".to_string(),
                raw_version: None,
                system_requirements: None,
                subdirectory: None,
            },
        );

        let result = resolver.resolve(&manifest, None, None, pre_resolved);
        match result {
            Err(UvrError::VersionConflict {
                package,
                required,
                conflicting,
            }) => {
                assert_eq!(package, "handyr");
                assert_eq!(required, ">=1.0.0");
                assert_eq!(conflicting, "0.0.0");
            }
            other => panic!("expected VersionConflict, got {other:?}"),
        }
    }

    #[test]
    fn pre_resolved_constraint_satisfied_succeeds() {
        // Same setup as above but pre_resolved handyr satisfies the
        // constraint — resolve should succeed and use the github source.
        let registry = MockRegistry {
            packages: HashMap::from([make_pkg(
                "airquality",
                "0.1.0",
                vec![("handyr", Some(">=1.0.0"))],
            )]),
        };
        let resolver = Resolver::new(&registry);

        let mut manifest = Manifest::new("test", None);
        manifest.add_dep(
            "airquality".into(),
            DependencySpec::Version("*".into()),
            false,
        );

        let mut pre_resolved = HashMap::new();
        pre_resolved.insert(
            "handyr".to_string(),
            PackageInfo {
                name: "handyr".to_string(),
                version: Version::parse("1.5.0").unwrap(),
                source: PackageSource::GitHub,
                checksum: None,
                requires: vec![],
                url: "https://api.github.com/...".to_string(),
                raw_version: None,
                system_requirements: None,
                subdirectory: None,
            },
        );

        let lockfile = resolver
            .resolve(&manifest, None, None, pre_resolved)
            .expect("resolve should succeed when pre_resolved version satisfies");
        let handyr = lockfile.get_package("handyr").unwrap();
        assert_eq!(handyr.version, "1.5.0");
        assert_eq!(handyr.source, PackageSource::GitHub);
    }

    #[test]
    fn diamond_dep_re_resolves_with_stricter_constraint() {
        // A requires dep >= 1.0.0 (resolves to 1.5.0)
        // B requires dep >= 2.0.0 (1.5.0 doesn't satisfy, but 2.1.0 exists and satisfies both)
        // The resolver should re-resolve dep to 2.1.0 instead of erroring.
        struct MultiVersionRegistry;
        impl PackageRegistry for MultiVersionRegistry {
            fn resolve_package(&self, name: &str, constraint: Option<&str>) -> Result<PackageInfo> {
                match name {
                    "pkgA" => Ok(PackageInfo {
                        name: "pkgA".into(),
                        version: Version::parse("1.0.0").unwrap(),
                        source: PackageSource::Cran,
                        checksum: None,
                        requires: vec![Dep {
                            name: "shared".into(),
                            constraint: Some(">=1.0.0".into()),
                        }],
                        url: "https://example.com/pkgA.tar.gz".into(),
                        raw_version: None,
                        system_requirements: None,
                        subdirectory: None,
                    }),
                    "pkgB" => Ok(PackageInfo {
                        name: "pkgB".into(),
                        version: Version::parse("1.0.0").unwrap(),
                        source: PackageSource::Cran,
                        checksum: None,
                        requires: vec![Dep {
                            name: "shared".into(),
                            constraint: Some(">=2.0.0".into()),
                        }],
                        url: "https://example.com/pkgB.tar.gz".into(),
                        raw_version: None,
                        system_requirements: None,
                        subdirectory: None,
                    }),
                    "shared" => {
                        // Return the best version that satisfies the constraint
                        let versions =
                            vec![("2.1.0", ">=2.0.0"), ("2.1.0", ">=1.0.0"), ("1.5.0", "*")];
                        if let Some(c) = constraint {
                            if !c.is_empty() && c != "*" {
                                let req = parse_version_req(c).unwrap();
                                for (ver, _) in &versions {
                                    let v = Version::parse(ver).unwrap();
                                    if version_matches_req(&v, &req) {
                                        return Ok(PackageInfo {
                                            name: "shared".into(),
                                            version: v,
                                            source: PackageSource::Cran,
                                            checksum: None,
                                            requires: vec![],
                                            url: format!("https://example.com/shared_{ver}.tar.gz"),
                                            raw_version: None,
                                            system_requirements: None,
                                            subdirectory: None,
                                        });
                                    }
                                }
                            }
                        }
                        // No constraint or wildcard: return lowest
                        Ok(PackageInfo {
                            name: "shared".into(),
                            version: Version::parse("1.5.0").unwrap(),
                            source: PackageSource::Cran,
                            checksum: None,
                            requires: vec![],
                            url: "https://example.com/shared_1.5.0.tar.gz".into(),
                            raw_version: None,
                            system_requirements: None,
                            subdirectory: None,
                        })
                    }
                    _ => Err(UvrError::PackageNotFound(name.to_string())),
                }
            }
        }

        let registry = MultiVersionRegistry;
        let resolver = Resolver::new(&registry);
        let mut manifest = Manifest::new("test", None);
        manifest.add_dep("pkgA".into(), DependencySpec::Version("*".into()), false);
        manifest.add_dep("pkgB".into(), DependencySpec::Version("*".into()), false);

        let lockfile = resolver
            .resolve(&manifest, None, None, HashMap::new())
            .unwrap();
        // shared should be resolved to 2.1.0, not 1.5.0
        let shared = lockfile
            .packages
            .iter()
            .find(|p| p.name == "shared")
            .unwrap();
        assert_eq!(shared.version, "2.1.0");
    }

    #[test]
    fn topological_order_puts_deps_first() {
        use crate::lockfile::LockedPackage;
        let packages = vec![
            LockedPackage {
                name: "ggplot2".into(),
                version: "3.4.4".into(),
                source: PackageSource::Cran,
                raw_version: None,
                url: None,
                checksum: None,
                requires: vec!["dplyr".into(), "rlang".into()],
                system_requirements: None,
                dev: false,
                subdirectory: None,
            },
            LockedPackage {
                name: "dplyr".into(),
                version: "1.1.4".into(),
                source: PackageSource::Cran,
                raw_version: None,
                url: None,
                checksum: None,
                requires: vec!["rlang".into()],
                system_requirements: None,
                dev: false,
                subdirectory: None,
            },
            LockedPackage {
                name: "rlang".into(),
                version: "1.1.4".into(),
                source: PackageSource::Cran,
                raw_version: None,
                url: None,
                checksum: None,
                requires: vec![],
                system_requirements: None,
                dev: false,
                subdirectory: None,
            },
        ];

        let ordered = topological_install_order(&packages).unwrap();
        let pos = |name: &str| ordered.iter().position(|p| p.name == name).unwrap();
        assert!(pos("rlang") < pos("dplyr"));
        assert!(pos("dplyr") < pos("ggplot2"));
    }

    #[test]
    fn strict_greater_than_constraint() {
        // rbibutils 2.4.1 must satisfy > 2.4
        let v = Version::parse(&normalize_version("2.4.1")).unwrap();
        let req = parse_version_req("> 2.4").unwrap();
        assert!(version_matches_req(&v, &req));

        // 2-component: >= 3 should match 3.0.0
        let v2 = Version::parse("3.0.0").unwrap();
        let req2 = parse_version_req(">= 3").unwrap();
        assert!(version_matches_req(&v2, &req2));

        // Already 3-component should still work
        let req3 = parse_version_req(">= 1.0.0").unwrap();
        assert!(version_matches_req(&v, &req3));
    }

    #[test]
    fn four_component_version_matches_constraint() {
        // Regression: data.table 1.18.2.1 → semver 1.18.2-4.1
        // >=1.13.0 must match despite the pre-release tag
        let normalized = normalize_version("1.18.2.1");
        assert_eq!(normalized, "1.18.2-4.1");

        let v = Version::parse(&normalized).unwrap();
        let req = parse_version_req(">=1.13.0").unwrap();
        assert!(version_matches_req(&v, &req));
    }

    #[test]
    fn dev_dependencies_resolved_and_tagged() {
        // ggplot2 is a regular dep, testthat is dev-only.
        // Both should be resolved, but testthat and its exclusive deps should be dev=true.
        let mut packages = HashMap::new();
        packages.extend([
            make_pkg("ggplot2", "3.4.4", vec![("rlang", None)]),
            make_pkg("rlang", "1.1.4", vec![]),
            make_pkg("testthat", "3.2.0", vec![("praise", None)]),
            make_pkg("praise", "1.0.0", vec![]),
        ]);
        let registry = MockRegistry { packages };
        let resolver = Resolver::new(&registry);

        let mut manifest = Manifest::new("test", None);
        manifest.add_dep("ggplot2".into(), DependencySpec::Version("*".into()), false);
        manifest.add_dep("testthat".into(), DependencySpec::Version("*".into()), true); // dev dep

        let lockfile = resolver
            .resolve(&manifest, None, None, HashMap::new())
            .unwrap();
        assert_eq!(lockfile.packages.len(), 4);

        // ggplot2 and rlang are production deps
        assert!(!lockfile.get_package("ggplot2").unwrap().dev);
        assert!(!lockfile.get_package("rlang").unwrap().dev);

        // testthat and praise are dev-only
        assert!(lockfile.get_package("testthat").unwrap().dev);
        assert!(lockfile.get_package("praise").unwrap().dev);
    }

    #[test]
    fn shared_dep_between_dev_and_prod_is_not_dev() {
        // Both ggplot2 (prod) and testthat (dev) depend on rlang.
        // rlang should NOT be marked as dev since it's reachable from prod.
        let mut packages = HashMap::new();
        packages.extend([
            make_pkg("ggplot2", "3.4.4", vec![("rlang", None)]),
            make_pkg("testthat", "3.2.0", vec![("rlang", None)]),
            make_pkg("rlang", "1.1.4", vec![]),
        ]);
        let registry = MockRegistry { packages };
        let resolver = Resolver::new(&registry);

        let mut manifest = Manifest::new("test", None);
        manifest.add_dep("ggplot2".into(), DependencySpec::Version("*".into()), false);
        manifest.add_dep("testthat".into(), DependencySpec::Version("*".into()), true);

        let lockfile = resolver
            .resolve(&manifest, None, None, HashMap::new())
            .unwrap();
        assert_eq!(lockfile.packages.len(), 3);

        assert!(!lockfile.get_package("rlang").unwrap().dev);
        assert!(lockfile.get_package("testthat").unwrap().dev);
    }

    // ── resolution strategy (#193) ──────────────────────────────────

    /// Several versions per package; honours constraints and picks from
    /// either end, as the CRAN index does.
    struct VersionedRegistry {
        packages: Vec<PackageInfo>,
    }

    impl VersionedRegistry {
        fn new(packages: Vec<(String, PackageInfo)>) -> Self {
            VersionedRegistry {
                packages: packages.into_iter().map(|(_, p)| p).collect(),
            }
        }

        fn pick(&self, name: &str, constraint: Option<&str>, lowest: bool) -> Result<PackageInfo> {
            let req = parse_version_req(constraint.unwrap_or("*"))?;
            let mut named: Vec<&PackageInfo> =
                self.packages.iter().filter(|p| p.name == name).collect();
            if named.is_empty() {
                return Err(UvrError::PackageNotFound(name.to_string()));
            }
            named.retain(|p| version_matches_req(&p.version, &req));
            named.sort_by(|a, b| r_version_cmp(&a.version, &b.version));
            let pick = if lowest { named.first() } else { named.last() };
            pick.map(|p| (*p).clone())
                .ok_or_else(|| UvrError::NoMatchingVersion {
                    package: name.to_string(),
                    constraint: constraint.unwrap_or("*").to_string(),
                })
        }
    }

    impl PackageRegistry for VersionedRegistry {
        fn resolve_package(&self, name: &str, constraint: Option<&str>) -> Result<PackageInfo> {
            self.pick(name, constraint, false)
        }
        fn resolve_package_lowest(
            &self,
            name: &str,
            constraint: Option<&str>,
        ) -> Result<PackageInfo> {
            self.pick(name, constraint, true)
        }
    }

    fn versions(lockfile: &Lockfile) -> Vec<(String, String)> {
        lockfile
            .packages
            .iter()
            .map(|p| (p.name.clone(), p.version.clone()))
            .collect()
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(n, v)| (n.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn default_strategy_reproduces_the_fixture_lockfile() {
        let manifest: Manifest = include_str!("../../../../tests/fixtures/sample_project/uvr.toml")
            .parse()
            .unwrap();
        let fixture: Lockfile = include_str!("../../../../tests/fixtures/sample_project/uvr.lock")
            .parse()
            .unwrap();

        // The locked versions are the newest the registry has; older ones
        // (with other dependencies) sit beside them.
        let mut packages: Vec<(String, PackageInfo)> = fixture
            .packages
            .iter()
            .map(|p| (p.name.clone(), locked_to_package_info(p).unwrap()))
            .collect();
        packages.extend([
            make_pkg(
                "ggplot2",
                "3.0.0",
                vec![("dplyr", None), ("scales", None), ("plyr", None)],
            ),
            make_pkg("dplyr", "1.0.0", vec![("rlang", None)]),
            make_pkg("rlang", "0.4.0", vec![]),
            make_pkg("scales", "1.0.0", vec![]),
            make_pkg("plyr", "1.8.0", vec![]),
        ]);
        let registry = VersionedRegistry::new(packages);

        let resolve = |resolver: Resolver| {
            resolver
                .resolve(&manifest, Some("4.3.2"), None, HashMap::new())
                .unwrap()
        };
        let mut default = resolve(Resolver::new(&registry));
        // The hand-written fixture has no manifest fingerprint.
        default.manifest_fingerprint = fixture.manifest_fingerprint.clone();
        assert_eq!(default, fixture);
        // The fixture is hand-written with inline arrays; uvr writes the
        // same lockfile in its own layout, so compare against that.
        let expected = fixture.to_toml_string().unwrap();
        assert_eq!(default.to_toml_string().unwrap(), expected);
        let mut highest =
            resolve(Resolver::new(&registry).with_strategy(ResolutionStrategy::Highest));
        highest.manifest_fingerprint = fixture.manifest_fingerprint.clone();
        assert_eq!(highest.to_toml_string().unwrap(), expected);

        // The same inputs resolve to the floors under `lowest`.
        let lowest = resolve(Resolver::new(&registry).with_strategy(ResolutionStrategy::Lowest));
        assert_eq!(
            versions(&lowest),
            pairs(&[
                ("dplyr", "1.0.0"),
                ("ggplot2", "3.0.0"),
                ("plyr", "1.8.0"),
                ("rlang", "0.4.0"),
                ("scales", "1.0.0"),
            ])
        );
    }

    fn floors_registry() -> VersionedRegistry {
        VersionedRegistry::new(vec![
            make_pkg("app", "1.0.0", vec![("helper", None)]),
            make_pkg("app", "2.0.0", vec![("helper", Some(">=0.5.0"))]),
            make_pkg("helper", "0.1.0", vec![]),
            make_pkg("helper", "0.5.0", vec![]),
            make_pkg("helper", "0.9.0", vec![]),
        ])
    }

    fn resolve_app(
        registry: &dyn PackageRegistry,
        strategy: ResolutionStrategy,
    ) -> Result<Lockfile> {
        let mut manifest = Manifest::new("test", None);
        manifest.add_dep("app".into(), DependencySpec::Version(">=1.0".into()), false);
        Resolver::new(registry).with_strategy(strategy).resolve(
            &manifest,
            None,
            None,
            HashMap::new(),
        )
    }

    #[test]
    fn each_strategy_picks_its_end_of_the_range() {
        let registry = floors_registry();
        let lock = |s| versions(&resolve_app(&registry, s).unwrap());
        assert_eq!(
            lock(ResolutionStrategy::Highest),
            pairs(&[("app", "2.0.0"), ("helper", "0.9.0")])
        );
        // lowest: every package at its floor, the unconstrained helper at
        // its first release.
        assert_eq!(
            lock(ResolutionStrategy::Lowest),
            pairs(&[("app", "1.0.0"), ("helper", "0.1.0")])
        );
        // lowest-direct: only the manifest's own dependency is lowered.
        assert_eq!(
            lock(ResolutionStrategy::LowestDirect),
            pairs(&[("app", "1.0.0"), ("helper", "0.9.0")])
        );
    }

    #[test]
    fn lowest_reaches_registries_behind_a_chain() {
        // `uvr lock` resolves through a chain whenever Bioconductor or a
        // custom source is configured; the strategy must pass through it.
        let empty = MockRegistry {
            packages: HashMap::new(),
        };
        let versioned = floors_registry();
        let chain = crate::registry::RegistryChain::new(vec![&empty, &versioned]);
        let lock = resolve_app(&chain, ResolutionStrategy::Lowest).unwrap();
        assert_eq!(
            versions(&lock),
            pairs(&[("app", "1.0.0"), ("helper", "0.1.0")])
        );
    }

    #[test]
    fn lowest_without_a_satisfying_version_is_the_standard_error() {
        let registry = floors_registry();
        let mut manifest = Manifest::new("test", None);
        manifest.add_dep("app".into(), DependencySpec::Version(">=3.0".into()), false);
        for strategy in [ResolutionStrategy::Lowest, ResolutionStrategy::LowestDirect] {
            let err = Resolver::new(&registry)
                .with_strategy(strategy)
                .resolve(&manifest, None, None, HashMap::new())
                .unwrap_err();
            assert_eq!(
                err.to_string(),
                "No version of 'app' satisfies constraint '>=3.0'"
            );
        }

        // A transitive bound is reported the same way.
        let registry = VersionedRegistry::new(vec![
            make_pkg("app", "1.0.0", vec![("helper", Some(">=2.0.0"))]),
            make_pkg("helper", "1.0.0", vec![]),
        ]);
        let err = resolve_app(&registry, ResolutionStrategy::Lowest).unwrap_err();
        assert!(matches!(
            err,
            UvrError::NoMatchingVersion { ref package, ref constraint }
                if package == "helper" && constraint == ">=2.0.0"
        ));
    }

    #[test]
    fn lowest_drops_dependencies_of_replaced_versions() {
        // app asks for shared unconstrained, so lowest picks shared 1.0,
        // whose `oldhelper` is queued. tool then needs shared >= 2.0, which
        // replaces it; oldhelper must not stay in the lockfile.
        let registry = VersionedRegistry::new(vec![
            make_pkg("app", "1.0.0", vec![("shared", None)]),
            make_pkg("tool", "1.0.0", vec![("shared", Some(">=2.0.0"))]),
            make_pkg("shared", "1.0.0", vec![("oldhelper", None)]),
            make_pkg("shared", "2.0.0", vec![]),
            make_pkg("oldhelper", "1.0.0", vec![]),
        ]);
        let mut manifest = Manifest::new("test", None);
        manifest.add_dep("app".into(), DependencySpec::Version("*".into()), false);
        manifest.add_dep("tool".into(), DependencySpec::Version("*".into()), true);
        let lock = Resolver::new(&registry)
            .with_strategy(ResolutionStrategy::Lowest)
            .resolve(&manifest, None, None, HashMap::new())
            .unwrap();
        assert_eq!(
            versions(&lock),
            pairs(&[("app", "1.0.0"), ("shared", "2.0.0"), ("tool", "1.0.0")])
        );
        // Pruning keeps dev tagging intact.
        assert!(lock.get_package("tool").unwrap().dev);
        assert!(!lock.get_package("shared").unwrap().dev);
    }

    // ── overrides and constraints (#195) ───────────────────────────

    /// `app >= 1.0` (as `resolve_app`) with the given tables.
    fn resolve_app_with(
        registry: &dyn PackageRegistry,
        strategy: ResolutionStrategy,
        overrides: &[(&str, &str)],
        constraints: &[(&str, &str)],
    ) -> Result<Lockfile> {
        let mut manifest = Manifest::new("test", None);
        manifest.add_dep("app".into(), DependencySpec::Version(">=1.0".into()), false);
        for (name, version) in overrides {
            manifest
                .override_dependencies
                .insert(name.to_string(), version.to_string());
        }
        for (name, range) in constraints {
            manifest
                .constraint_dependencies
                .insert(name.to_string(), range.to_string());
        }
        Resolver::new(registry).with_strategy(strategy).resolve(
            &manifest,
            None,
            None,
            HashMap::new(),
        )
    }

    #[test]
    fn override_forces_a_version_a_dependency_rejects() {
        let registry = floors_registry();
        let lock = |s, version| {
            versions(&resolve_app_with(&registry, s, &[("helper", version)], &[]).unwrap())
        };
        // app 2.0 requires helper >= 0.5; the override wins.
        assert_eq!(
            lock(ResolutionStrategy::Highest, "0.1.0"),
            pairs(&[("app", "2.0.0"), ("helper", "0.1.0")])
        );
        // Lowest would pick helper 0.1.0; the override raises it.
        for s in [ResolutionStrategy::Lowest, ResolutionStrategy::LowestDirect] {
            assert_eq!(
                lock(s, "0.9.0"),
                pairs(&[("app", "1.0.0"), ("helper", "0.9.0")])
            );
        }
    }

    #[test]
    fn override_wins_over_the_manifest_own_requirement() {
        let registry = floors_registry();
        let mut manifest = Manifest::new("test", None);
        manifest.add_dep(
            "helper".into(),
            DependencySpec::Version(">=0.5".into()),
            false,
        );
        manifest
            .override_dependencies
            .insert("helper".into(), "0.1.0".into());
        for s in [ResolutionStrategy::Highest, ResolutionStrategy::Lowest] {
            let lock = Resolver::new(&registry)
                .with_strategy(s)
                .resolve(&manifest, None, None, HashMap::new())
                .unwrap();
            assert_eq!(versions(&lock), pairs(&[("helper", "0.1.0")]));
        }
    }

    #[test]
    fn override_notes_name_each_broken_requirement() {
        let mut manifest = Manifest::new("test", None);
        manifest.add_dep("app".into(), DependencySpec::Version("*".into()), false);
        manifest.add_dep(
            "helper".into(),
            DependencySpec::Version(">=0.5".into()),
            true,
        );
        manifest
            .override_dependencies
            .insert("helper".into(), "0.1-0".into());
        manifest
            .override_dependencies
            .insert("ghost".into(), "1.0".into());
        let resolution: Resolution = [
            make_pkg("app", "2.0.0", vec![("helper", Some(">=0.5.0"))]),
            make_pkg("other", "1.0.0", vec![("helper", Some(">=0.0.1"))]),
            make_pkg("helper", "0.1.0", vec![]),
        ]
        .into_iter()
        .map(|(name, p)| {
            let resolved = ResolvedPackage {
                name: name.clone(),
                version: p.version,
                source: p.source,
                checksum: None,
                requires: p.requires,
                url: p.url,
                raw_version: (name == "helper").then(|| "0.1-0".to_string()),
                system_requirements: None,
                subdirectory: None,
            };
            (name, resolved)
        })
        .collect();
        // `other` is satisfied and `ghost` is not in the resolution: no note.
        assert_eq!(
            override_notes(&manifest, &resolution),
            [
                "override helper = \"0.1-0\" selects helper 0.1-0",
                "override helper = \"0.1-0\" ignores app 2.0.0's requirement helper (>=0.5.0)",
                "override helper = \"0.1-0\" ignores uvr.toml's requirement helper (>=0.5)",
            ]
        );
    }

    #[test]
    fn r_version_cmp_orders_four_part_versions_like_r() {
        use std::cmp::Ordering::*;
        let v = |s: &str| Version::parse(&normalize_version(s)).unwrap();
        let ordered = [
            "1.0.7",
            "1.0.8",
            "1.0.8.2",
            "1.0.8.3",
            "1.0.8.3.1",
            "1.0.8.10",
            "1.0.9",
        ];
        for pair in ordered.windows(2) {
            assert_eq!(
                r_version_cmp(&v(pair[0]), &v(pair[1])),
                Less,
                "{} < {}",
                pair[0],
                pair[1]
            );
            assert_eq!(r_version_cmp(&v(pair[1]), &v(pair[0])), Greater);
        }
        assert_eq!(r_version_cmp(&v("1.0.8.3"), &v("1.0.8.3")), Equal);
    }

    #[test]
    fn ranges_compare_four_part_versions_like_r() {
        let v = |s: &str| Version::parse(&normalize_version(s)).unwrap();
        let m =
            |ver: &str, req: &str| version_matches_req(&v(ver), &parse_version_req(req).unwrap());
        // 1.0.8 < 1.0.8.3 < 1.0.9 at every comparator.
        assert!(m("1.0.8.3", ">1.0.8"));
        assert!(m("1.0.8.3", ">=1.0.8"));
        assert!(!m("1.0.8.3", "<=1.0.8"));
        assert!(!m("1.0.8.3", "<1.0.8"));
        assert!(m("1.0.8.3", "<1.0.9"));
        assert!(m("1.0.8.3", "<=1.0.8.3"));
        assert!(!m("1.0.8.3", "<1.0.8.3"));
        // A four-part floor is enforced in full (was the accepted asymmetry
        // in `normalize_version_in_req`).
        assert!(!m("1.6.9", ">=1.6.9.27"));
        assert!(!m("1.6.9.20", ">=1.6.9.27"));
        assert!(m("1.6.9.30", ">=1.6.9.27"));
        assert!(m("1.7.0", ">=1.6.9.27"));
        // Combined ranges, `*`, and caret/tilde keep working (#130).
        assert!(m("1.0.8.3", ">=1.0.0, <2.0.0"));
        assert!(m("1.0.8.3", "*"));
        assert!(m("1.0.8.3", "^1.0.8"));
        assert!(m("1.0.8.3", "~1.0"));
        assert!(!m("1.0.8", "^1.0.8.3"));
    }

    #[test]
    fn override_is_exact_for_four_component_versions() {
        // R orders 1.0.8 < 1.0.8.3; `== 1.0.8` must not select 1.0.8.3.
        let v = |s: &str| Version::parse(&normalize_version(s)).unwrap();
        let req = parse_version_req("==1.0.8").unwrap();
        assert!(version_matches_req(&v("1.0.8"), &req));
        assert!(!version_matches_req(&v("1.0.8.3"), &req));
        assert!(version_matches_req(
            &v("1.0.8.3"),
            &parse_version_req("==1.0.8.3").unwrap()
        ));
        // Ranges keep matching 4-component versions (#130).
        assert!(version_matches_req(
            &v("1.0.8.3"),
            &parse_version_req(">=1.0.8").unwrap()
        ));

        let registry = VersionedRegistry::new(vec![
            make_pkg("app", "1.0.0", vec![("Rcpp", Some(">=1.0.0"))]),
            make_pkg("Rcpp", &normalize_version("1.0.8.3"), vec![]),
            make_pkg("Rcpp", "1.0.8", vec![]),
        ]);
        for s in [ResolutionStrategy::Highest, ResolutionStrategy::Lowest] {
            let lock = resolve_app_with(&registry, s, &[("Rcpp", "1.0.8")], &[]).unwrap();
            assert_eq!(lock.get_package("Rcpp").unwrap().version, "1.0.8");
        }
    }

    #[test]
    fn constraint_bounds_a_transitive_dependency() {
        let registry = floors_registry();
        let lock = |s, range| {
            versions(&resolve_app_with(&registry, s, &[], &[("helper", range)]).unwrap())
        };
        // An upper bound joins app 2.0's `helper >= 0.5`.
        assert_eq!(
            lock(ResolutionStrategy::Highest, "<0.9"),
            pairs(&[("app", "2.0.0"), ("helper", "0.5.0")])
        );
        // A floor lifts lowest's pick of an unconstrained helper.
        assert_eq!(
            lock(ResolutionStrategy::Lowest, ">=0.5"),
            pairs(&[("app", "1.0.0"), ("helper", "0.5.0")])
        );
        assert_eq!(
            lock(ResolutionStrategy::Lowest, "<0.9"),
            pairs(&[("app", "1.0.0"), ("helper", "0.1.0")])
        );
    }

    #[test]
    fn unsatisfiable_constraint_names_the_combined_bound() {
        let registry = floors_registry();
        let err = resolve_app_with(
            &registry,
            ResolutionStrategy::Highest,
            &[],
            &[("helper", ">=1.0")],
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "No version of 'helper' satisfies constraint '>=0.5.0, >=1.0'"
        );
    }

    #[test]
    fn tables_for_packages_nothing_pulls_in_are_inert() {
        // Also the regression for #195: the fixture resolves byte for byte
        // as before, with and without entries that do not apply.
        let mut manifest: Manifest =
            include_str!("../../../../tests/fixtures/sample_project/uvr.toml")
                .parse()
                .unwrap();
        let fixture: Lockfile = include_str!("../../../../tests/fixtures/sample_project/uvr.lock")
            .parse()
            .unwrap();
        let registry = VersionedRegistry::new(
            fixture
                .packages
                .iter()
                .map(|p| (p.name.clone(), locked_to_package_info(p).unwrap()))
                .chain([make_pkg("ghost", "1.0.0", vec![])])
                .collect(),
        );
        let expected = fixture.to_toml_string().unwrap();
        let lock = |manifest: &Manifest| {
            let mut lock = Resolver::new(&registry)
                .resolve(manifest, Some("4.3.2"), None, HashMap::new())
                .unwrap();
            // The hand-written fixture has no manifest fingerprint.
            lock.manifest_fingerprint = None;
            lock.to_toml_string().unwrap()
        };
        assert_eq!(lock(&manifest), expected);

        manifest
            .constraint_dependencies
            .insert("ghost".into(), ">=1.0".into());
        manifest
            .override_dependencies
            .insert("phantom".into(), "1.0.0".into());
        assert_eq!(lock(&manifest), expected);
    }

    #[test]
    fn override_of_a_git_package_is_an_error() {
        let registry = MockRegistry {
            packages: HashMap::new(),
        };
        let mut manifest = Manifest::new("test", None);
        manifest.add_dep(
            "nested".into(),
            DependencySpec::Detailed(crate::manifest::DetailedDep {
                git: Some("owner/repo".into()),
                subdirectory: Some("pkgs/nested".into()),
                ..Default::default()
            }),
            false,
        );
        manifest
            .override_dependencies
            .insert("nested".into(), "0.1.0".into());
        let pre_resolved = || {
            HashMap::from([(
                "nested".to_string(),
                locked_to_package_info(&nested_locked_package()).unwrap(),
            )])
        };
        let err = Resolver::new(&registry)
            .resolve(&manifest, None, None, pre_resolved())
            .unwrap_err();
        assert!(
            err.to_string()
                .starts_with("[override-dependencies] names 'nested', which comes from github."),
            "{err}"
        );

        // A constraint on a git package is checked like any requirement.
        manifest.override_dependencies.clear();
        manifest
            .constraint_dependencies
            .insert("nested".into(), ">=1.0".into());
        let err = Resolver::new(&registry)
            .resolve(&manifest, None, None, pre_resolved())
            .unwrap_err();
        assert!(
            matches!(err, UvrError::VersionConflict { ref package, .. } if package == "nested")
        );
    }

    #[test]
    fn override_holds_with_selective_update_pins() {
        // `uvr update app` pins the rest at their locked versions; a pin
        // at the override's version passes.
        let registry = floors_registry();
        let mut manifest = Manifest::new("test", None);
        manifest.add_dep("app".into(), DependencySpec::Version("*".into()), false);
        manifest
            .override_dependencies
            .insert("helper".into(), "0.1.0".into());
        let (_, pin) = make_pkg("helper", "0.1.0", vec![]);
        let lock = Resolver::new(&registry)
            .resolve(
                &manifest,
                None,
                None,
                HashMap::from([("helper".to_string(), pin)]),
            )
            .unwrap();
        assert_eq!(
            versions(&lock),
            pairs(&[("app", "2.0.0"), ("helper", "0.1.0")])
        );
    }

    #[test]
    fn parse_locked_version_is_idempotent_for_four_and_five_part_versions() {
        for (raw, expected) in [
            ("3.4.4", "3.4.4"),
            ("1.1-3", "1.1.3"),
            ("2.0", "2.0.0"),
            ("2026.03.11", "2026.3.11"),
            ("1.18.6.1", "1.18.6-4.1"),
            ("2.2.0.9000", "2.2.0-4.9000"),
            ("1.7.3.1", "1.7.3-4.1"),
            ("14.2.2-1", "14.2.2-4.1"),
            ("1.2.3.4.5", "1.2.3-4.4.5"),
        ] {
            let from_raw = parse_locked_version(raw).expect(raw);
            assert_eq!(from_raw.to_string(), expected, "from raw {raw}");
            // Feeding the already-normalized lockfile string back must not add another `4.` (#342).
            let from_locked = parse_locked_version(expected).expect(expected);
            assert_eq!(from_locked.to_string(), expected, "from locked {expected}");
        }
    }

    #[test]
    fn locked_to_package_info_preserves_four_part_versions() {
        for (name, ver, raw) in [
            ("data.table", "1.18.6-4.1", Some("1.18.6.1")),
            ("traits.build", "2.2.0-4.9000", None),
            ("fivepart", "1.2.3-4.4.5", Some("1.2.3.4.5")),
        ] {
            let locked = LockedPackage {
                name: name.into(),
                version: ver.into(),
                raw_version: raw.map(str::to_string),
                source: PackageSource::Cran,
                checksum: None,
                url: Some(format!(
                    "https://cran.r-project.org/src/contrib/{name}.tar.gz"
                )),
                requires: vec![],
                system_requirements: None,
                subdirectory: None,
                dev: false,
            };
            let info = locked_to_package_info(&locked).unwrap();
            assert_eq!(info.version.to_string(), ver, "{name} version drifted");
        }
    }
}
