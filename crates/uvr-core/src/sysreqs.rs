use std::collections::{HashMap, HashSet};

use serde::Deserialize;
use tracing::{debug, warn};

use crate::sysreqs_rules;

/// A resolved system dependency with its apt/rpm package name.
#[derive(Debug, Clone)]
pub struct SysReq {
    /// The system package name, e.g. `"libxml2-dev"`.
    pub package: String,
}

/// A host package manager uvr knows how to name a command for.
///
/// Detection probes `PATH` rather than reading `/etc/os-release`: what
/// matters here is which binary the user can actually run, and containers
/// routinely disagree with their own os-release (a minimal RPM image may
/// have `microdnf` and no `dnf`). uvr previously probed only `apk` and
/// `dnf` and *guessed* `apt-get` otherwise, which told every zypper,
/// pacman and yum-only host to run a command that isn't installed (#226).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageManager {
    Apk,
    Dnf,
    Microdnf,
    Yum,
    Zypper,
    Pacman,
    AptGet,
}

impl PackageManager {
    /// Probe `PATH` for a known package manager.
    ///
    /// Order matters where several can coexist: `dnf` outranks `yum`
    /// because Fedora/RHEL 8+ ship `yum` as a compatibility symlink onto
    /// `dnf`, and `dnf` outranks `microdnf` because a full `dnf` is
    /// preferable when an image carries both. `None` means uvr genuinely
    /// does not know — callers must say so rather than guess.
    pub fn detect() -> Option<Self> {
        const CANDIDATES: &[(&str, PackageManager)] = &[
            ("apk", PackageManager::Apk),
            ("dnf", PackageManager::Dnf),
            ("microdnf", PackageManager::Microdnf),
            ("yum", PackageManager::Yum),
            ("zypper", PackageManager::Zypper),
            ("pacman", PackageManager::Pacman),
            ("apt-get", PackageManager::AptGet),
        ];
        CANDIDATES
            .iter()
            .find(|(bin, _)| which::which(bin).is_ok())
            .map(|(_, pm)| *pm)
    }

    /// The executable name.
    pub fn program(&self) -> &'static str {
        match self {
            Self::Apk => "apk",
            Self::Dnf => "dnf",
            Self::Microdnf => "microdnf",
            Self::Yum => "yum",
            Self::Zypper => "zypper",
            Self::Pacman => "pacman",
            Self::AptGet => "apt-get",
        }
    }

    /// Arguments that install the packages appended after them,
    /// non-interactively. Mirrors `ci/distro-suite.sh`'s `pm_install`,
    /// including zypper's `--gpg-auto-import-keys` — without it a
    /// `--non-interactive` zypper *declines* an unimported repo signing key
    /// rather than proceeding, a routine state on fresh openSUSE images.
    pub fn install_args(&self) -> Vec<&'static str> {
        match self {
            Self::Apk => vec!["add"],
            Self::Dnf | Self::Microdnf | Self::Yum => vec!["install", "-y"],
            Self::Zypper => vec![
                "--non-interactive",
                "--gpg-auto-import-keys",
                "install",
                "-y",
            ],
            Self::Pacman => vec!["-S", "--noconfirm", "--needed"],
            Self::AptGet => vec!["install", "-y"],
        }
    }

    /// Arguments that refresh the package index, for managers that will
    /// otherwise report "package not found" on a fresh container that has
    /// never synced its metadata (openSUSE and Arch base images ship none
    /// at all). `None` for managers that refresh implicitly on install.
    pub fn refresh_args(&self) -> Option<Vec<&'static str>> {
        match self {
            Self::AptGet => Some(vec!["update"]),
            Self::Zypper => Some(vec![
                "--non-interactive",
                "--gpg-auto-import-keys",
                "refresh",
            ]),
            Self::Pacman => Some(vec!["-Sy"]),
            Self::Apk => Some(vec!["update"]),
            // dnf/microdnf/yum refresh expired metadata automatically.
            Self::Dnf | Self::Microdnf | Self::Yum => None,
        }
    }

    /// Environment variables the install command needs to be genuinely
    /// non-interactive. `-y` answers apt's own prompts but not a maintainer
    /// script's debconf prompts.
    pub fn install_env(&self) -> Vec<(&'static str, &'static str)> {
        match self {
            Self::AptGet => vec![("DEBIAN_FRONTEND", "noninteractive")],
            _ => vec![],
        }
    }

    /// The package providing a C/C++ toolchain, for the `uvr doctor` hint.
    /// `build-essential` is Debian-only; naming it on openSUSE made both
    /// halves of that sentence wrong (#226).
    pub fn build_toolchain_package(&self) -> &'static str {
        match self {
            Self::Apk => "build-base",
            Self::Dnf | Self::Microdnf | Self::Yum => "gcc gcc-c++ make",
            Self::Zypper => "gcc gcc-c++ make",
            Self::Pacman => "base-devel",
            Self::AptGet => "build-essential",
        }
    }

    /// A ready-to-paste install command for `packages`.
    pub fn install_command(&self, packages: &[&str]) -> String {
        format!(
            "{} {} {}",
            self.program(),
            self.install_args().join(" "),
            packages.join(" ")
        )
    }
}

/// Detect the Linux distribution from `/etc/os-release`, normalized onto the
/// vocabulary the sysreqs catalogs use. Returns `id-version` like
/// `"ubuntu-22.04"` or `"redhat-8"`.
pub fn detect_linux_distro() -> Option<String> {
    let os = crate::os_release::detect()?;
    // Both halves are required here, unlike P3M slug detection: the sysreqs
    // API and the vendored rules are keyed by `id-version`, and there is no
    // sensible query for a distro that publishes no version at all — the
    // caller skips the check, the safe direction to fail, since a wrong
    // answer only produces a wrong hint. Note this is a narrower net than it
    // looks: rolling releases do not necessarily land here. `archlinux`
    // containers report a snapshot `VERSION_ID` (e.g. `20260726.0.562117`)
    // and so reach the catalogs as `arch`/<snapshot>, which simply matches
    // nothing (reported by @gdevenyi on #209).
    if os.id.is_empty() || os.version_id.is_empty() {
        return None;
    }
    let (distribution, release) = normalize_distro(&os.id, &os.version_id);
    Some(format!("{distribution}-{release}"))
}

/// Map an `/etc/os-release` `(ID, VERSION_ID)` pair onto the names Posit's
/// sysreqs API and the vendored `r-system-requirements` rules are written in.
///
/// Both catalogs speak the Posit vocabulary, not the os-release one, and both
/// reject the raw values RHEL reports (#209):
///
/// ```text
/// ?distribution=rhel&release=8.10  -> {"code":14,"error":"Unsupported system"}
/// ?distribution=redhat&release=8   -> {"requirements":[{"name":"xml2", ...}]}
/// ```
///
/// The vendored rules agree — every RHEL entry is written as `redhat` with
/// `versions: ["8"]`, so a `rhel` / `8.10` host matched no rule either and the
/// local fallback had nothing to offer once the API had bowed out. RHEL hosts
/// therefore got no system dependencies from either source.
///
/// Only the RHEL family is truncated to its major: Ubuntu is keyed `22.04`,
/// openSUSE `15.6` and SLE `12.3` in both catalogs.
///
/// Mapping onto a name a catalog knows is not the same as full API coverage —
/// the two catalogs disagree about which distros they serve, and the local
/// rules remain the backstop (measurements by @gdevenyi on #209):
///
/// - `rockylinux` is served by the API for 9 and 10 but not 8, so Rocky/Alma 8
///   still resolves via the local rules and still prints the degraded-check
///   warning. That is the pre-existing behaviour, not a regression from this
///   mapping.
/// - `fedora` and `alpine` are rejected by the API at every release; they are
///   local-rules-only by design.
pub(crate) fn normalize_distro(id: &str, version_id: &str) -> (String, String) {
    let distribution = match id {
        // Oracle Linux is a straight RHEL rebuild and reports `ID="ol"`, which
        // neither catalog knows (#209). Note this only routes its *sysreqs*;
        // P3M binary selection keys off a separate slug in `downloader.rs`.
        "rhel" | "ol" => "redhat",
        // The RHEL rebuilds share Rocky's entries — same repos (crb /
        // powertools), same package names.
        "rocky" | "almalinux" => "rockylinux",
        "sles" => "sle",
        "opensuse-leap" | "opensuse-tumbleweed" => "opensuse",
        other => other,
    };
    let release = match distribution {
        "redhat" | "rockylinux" | "centos" | "fedora" => {
            version_id.split('.').next().unwrap_or(version_id)
        }
        _ => version_id,
    };
    (distribution.to_string(), release.to_string())
}

/// Ask a Posit catalog under a name it actually publishes.
///
/// Both of Posit's catalogs — the sysreqs API and the platform list at
/// `/__api__/status` that P3M binary selection reads — are keyed by the same
/// `(distribution, release)` vocabulary, and both have the same holes in it,
/// so both need this. The two sysreqs sources do not cover the same ground. Verified against
/// `/__api__/status`, which lists every platform Posit serves: the API has
/// `rockylinux` 9 and 10 but no 8, and `centos` 7 and 8 but no Stream 9 or
/// 10. The vendored rules cover all four, so those hosts were already getting
/// correct answers — they were just getting them from the fallback, with a
/// "check degraded" warning, for distros Posit knows perfectly well under
/// their RHEL name.
///
/// Applied only when querying a catalog. The vendored local rules
/// deliberately keep the unaliased pair, because the two are *not*
/// interchangeable there:
/// `rockylinux` 8 resolves `leptonica-devel` where `redhat` 8 resolves
/// nothing, and `centos` 8 says `libarchive-devel` where `redhat` 8 says
/// `libarchive`. Aliasing the local lookup too would trade a spurious warning
/// for wrong package names.
pub(crate) fn catalog_alias<'a>(distribution: &'a str, release: &'a str) -> (&'a str, &'a str) {
    match (distribution, release) {
        // Rocky/Alma 8. Posit publishes rockylinux from 9 on.
        ("rockylinux", "8") => ("redhat", "8"),
        // CentOS Stream. Posit's `centos` stops at 8; Stream tracks the
        // RHEL major of the same number.
        ("centos", r) if r.parse::<u32>().is_ok_and(|n| n >= 9) => ("redhat", r),
        _ => (distribution, release),
    }
}

/// Response from the Posit Package Manager sysreqs API.
#[derive(Debug, Deserialize)]
struct PpmSysreqsResponse {
    #[serde(default)]
    requirements: Vec<PpmRequirement>,
}

#[derive(Debug, Deserialize)]
struct PpmRequirement {
    #[serde(default)]
    name: String,
    #[serde(default)]
    requirements: PpmRequirementDetail,
}

#[derive(Debug, Default, Deserialize)]
struct PpmCommand {
    #[serde(default)]
    command: String,
}

#[derive(Debug, Default, Deserialize)]
struct PpmRequirementDetail {
    #[serde(default)]
    packages: Vec<String>,
    #[serde(default)]
    pre_install: Vec<PpmCommand>,
    #[serde(default)]
    post_install: Vec<PpmCommand>,
}

/// One package's entry in the batched sysreqs index: its distro packages
/// plus any setup commands the API attaches to them (e.g. enabling EPEL
/// before a `dnf install`, or `R CMD javareconf` after one).
#[derive(Debug, Default)]
struct SysReqIndexEntry {
    packages: Vec<SysReq>,
    pre_install: Vec<String>,
    post_install: Vec<String>,
}

/// Where a setup command uvr is about to run as root came from.
///
/// The two provenances have genuinely different trust stories, and until
/// now `SysReqsCheck` funnelled both into the same `Vec<String>` so the
/// consent block could not tell a user which was which:
///
/// - `Vendored` is a compile-time constant out of the
///   `vendor/r-system-requirements` snapshot in this repo. It changes only
///   when someone bumps the snapshot in a reviewed commit.
/// - `PositApi` was fetched over the network during *this* sync. On any
///   API-covered distro — Ubuntu and the RHEL family, i.e. most users —
///   that is where a meaningful share of what runs as root comes from.
///
/// `Both` is the common case in practice rather than a curiosity: the API
/// and the snapshot are two views of the same upstream rule set, so a
/// command usually appears identically in both. That makes the label a
/// drift detector — a command tagged with only one source is one the other
/// source does not carry, which is exactly the state worth noticing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandSource {
    /// From the audited `vendor/r-system-requirements` snapshot.
    Vendored,
    /// From the Posit sysreqs API response fetched during this sync.
    PositApi,
    /// Carried identically by both.
    Both,
}

impl CommandSource {
    /// Fold a second sighting of the same command into this one.
    fn merge(self, other: Self) -> Self {
        if self == other {
            self
        } else {
            Self::Both
        }
    }

    /// Human-readable provenance for the consent block.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Vendored => "uvr's vendored rules",
            Self::PositApi => "Posit's sysreqs API, fetched this sync",
            Self::Both => "uvr's vendored rules and Posit's sysreqs API",
        }
    }
}

/// What a setup command does that a user approving root execution should
/// see stated outright, rather than having to read the shell string for.
///
/// This is a *behaviour* axis, deliberately independent of
/// [`CommandSource`]. The two answer different questions, and only this one
/// is what the user is really consenting to: `curl … https://sh.rustup.rs |
/// sh` and `dnf install -y --nogpgcheck https://mirrors.rpmfusion.org/…`
/// are both vendored, and "vendored" means a human reviewed the *rule* —
/// not that they vouched for what the rule does at runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandEffect {
    /// Downloads code from the network and executes it (`curl … | sh`).
    RemoteScript,
    /// Installs a package straight from a URL rather than from a
    /// configured, signed repository.
    RemotePackage,
    /// Installs with package signature verification switched off.
    NoGpgCheck,
    /// Adds or enables a repository, changing what every later install on
    /// this machine — not just this one — will trust.
    AddsRepository,
}

impl CommandEffect {
    /// Phrasing for the consent block, as a verb phrase about the command.
    pub fn label(&self) -> &'static str {
        match self {
            Self::RemoteScript => "downloads and executes a script from the network",
            Self::RemotePackage => "installs a package directly from a URL",
            Self::NoGpgCheck => "disables package signature verification",
            Self::AddsRepository => "adds a third-party repository to this system",
        }
    }
}

/// A setup command, with everything the consent block needs to describe it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupCommand {
    /// The shell string, verbatim, exactly as it will be passed to `sh -c`.
    pub command: String,
    /// Which catalog(s) it came from.
    pub source: CommandSource,
}

impl SetupCommand {
    pub fn new(command: impl Into<String>, source: CommandSource) -> Self {
        Self {
            command: command.into(),
            source,
        }
    }

    /// Classify what this command does, for the consent block.
    ///
    /// Substring matching over the shell string, and knowingly so: these
    /// are 34 hand-written commands from one upstream catalog, not
    /// arbitrary input, and the alternative (parsing shell) buys precision
    /// this does not need. It is biased toward over-reporting — a
    /// false-positive note costs a user one line of reading, a
    /// false-negative costs them the disclosure they were owed.
    ///
    /// The corollary is the reason `run_rule_commands` prints the raw
    /// command too, and the reason the block says so: an *unannotated*
    /// command is one uvr recognised no pattern in, which is not the same
    /// as one that is safe. Do not let this list grow into something the
    /// UI presents as exhaustive.
    pub fn effects(&self) -> Vec<CommandEffect> {
        let cmd = &self.command;
        let mut effects = Vec::new();
        let fetches_remote = cmd.contains("http://") || cmd.contains("https://");

        // `curl`/`wget` whose output reaches a shell, whether by pipe
        // (`curl … | sh`) or by substitution (`sh -c "$(curl …)"`).
        if fetches_remote
            && (cmd.contains("curl") || cmd.contains("wget"))
            && (cmd.contains("| sh") || cmd.contains("|sh") || cmd.contains("| bash"))
        {
            effects.push(CommandEffect::RemoteScript);
        }
        // A URL as the argument of an install, rather than a package name
        // resolved out of a configured repo. `add-apt-repository` and
        // `zypper addrepo` also carry URLs but are repo additions, covered
        // below; excluding them keeps each command's notes to what it does.
        if fetches_remote
            && !effects.contains(&CommandEffect::RemoteScript)
            && (cmd.contains("install") || cmd.contains(" -o "))
            && !cmd.contains("add-apt-repository")
            && !cmd.contains("addrepo")
        {
            effects.push(CommandEffect::RemotePackage);
        }
        if cmd.contains("--nogpgcheck")
            || cmd.contains("--allow-unauthenticated")
            || cmd.contains("--allow-untrusted")
        {
            effects.push(CommandEffect::NoGpgCheck);
        }
        // Repository additions, including the ones that arrive as a
        // `*-release` package (`epel-release`, `rpmfusion-*-release`) —
        // installing one of those is how EPEL gets enabled, so calling it
        // only a package install would understate it.
        if cmd.contains("add-apt-repository")
            || cmd.contains("addrepo")
            || cmd.contains("config-manager")
            || cmd.contains("subscription-manager")
            || cmd.contains("-release")
            || cmd.contains("--repository=")
        {
            effects.push(CommandEffect::AddsRepository);
        }
        effects
    }
}

/// Append `command` to `list`, deduplicated, merging provenance when the
/// same command arrives from both catalogs.
///
/// Dedup is by command string alone: two identical strings are one
/// execution, so collapsing them and widening the source to `Both` is the
/// accurate description. Keeping them separate would run EPEL enablement
/// twice and claim two different provenances for one action.
fn push_setup_command(list: &mut Vec<SetupCommand>, command: &str, source: CommandSource) {
    if let Some(existing) = list.iter_mut().find(|c| c.command == command) {
        existing.source = existing.source.merge(source);
        return;
    }
    list.push(SetupCommand::new(command, source));
}

/// Index a batched (`all=true`) sysreqs response by R package name.
///
/// Packages absent from the map declare no system requirements — the API
/// only lists those that do.
///
/// Fallible on purpose: an infallible version that swallowed the parse error
/// into an empty map would make a malformed 200 response look identical to
/// "no package on this distro needs anything", silently and on every distro.
/// The per-package path this replaces mapped a parse failure to
/// `LookupFailed`; keep that.
fn parse_sysreqs_index(
    body: &str,
) -> std::result::Result<HashMap<String, SysReqIndexEntry>, serde_json::Error> {
    let mut index: HashMap<String, SysReqIndexEntry> = HashMap::new();
    let response: PpmSysreqsResponse = serde_json::from_str(body)?;
    for req in response.requirements {
        if req.name.is_empty() {
            continue;
        }
        let entry = index.entry(req.name).or_default();
        for pkg in req.requirements.packages {
            if !pkg.is_empty() {
                entry.packages.push(SysReq { package: pkg });
            }
        }
        for c in req.requirements.pre_install {
            if !c.command.is_empty() && !entry.pre_install.contains(&c.command) {
                entry.pre_install.push(c.command);
            }
        }
        for c in req.requirements.post_install {
            if !c.command.is_empty() && !entry.post_install.contains(&c.command) {
                entry.post_install.push(c.command);
            }
        }
    }
    Ok(index)
}

/// Detects the Posit PPM "Unsupported system" error body.
///
/// Response shape: `{"code":14,"error":"Unsupported system"}`. Match on the
/// error text rather than the status code, since we've only observed this on
/// non-success responses but don't want to couple to a specific HTTP code.
fn is_unsupported_system_body(body: &str) -> bool {
    body.contains("Unsupported system")
}

/// Outcome of the one-per-sync batched sysreqs fetch.
enum SysReqIndex {
    Supported(HashMap<String, SysReqIndexEntry>),
    UnsupportedDistro,
    LookupFailed,
}

/// Fetch every package's system requirements for `distro` in one request.
///
/// Replaces the per-package `all=false&pkgname=` loop: a 68-package sync
/// made 68 requests, where `all=true` answers in one (~150 KB, ~1125
/// entries for ubuntu 22.04).
async fn fetch_sysreqs_index(client: &reqwest::Client, distro: &str) -> SysReqIndex {
    let (distribution, release) = distro.split_once('-').unwrap_or((distro, ""));
    // #214: the batched endpoint speaks the same catalog vocabulary as the
    // per-package one it replaced — alias RHEL-family identities the API
    // doesn't serve onto the ones it does before asking.
    let (distribution, release) = catalog_alias(distribution, release);
    let url = "https://packagemanager.posit.co/__api__/repos/1/sysreqs";

    debug!("Fetching Posit sysreqs index (distro={distribution}, release={release})");

    let resp = client
        .get(url)
        .query(&[
            ("all", "true"),
            ("distribution", distribution),
            ("release", release),
        ])
        .send()
        .await;

    let resp = match resp {
        Ok(r) => r,
        Err(e) => {
            warn!("Posit sysreqs API request failed: {e}");
            return SysReqIndex::LookupFailed;
        }
    };

    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();

    if !status.is_success() {
        if is_unsupported_system_body(&body) {
            debug!("Posit sysreqs API reports {distribution} is unsupported");
            return SysReqIndex::UnsupportedDistro;
        }
        warn!("Posit sysreqs API returned {status} for the {distribution} index");
        return SysReqIndex::LookupFailed;
    }

    match parse_sysreqs_index(&body) {
        Ok(index) => SysReqIndex::Supported(index),
        Err(e) => {
            warn!("Failed to parse Posit sysreqs index: {e}");
            SysReqIndex::LookupFailed
        }
    }
}

fn package_query() -> Option<(&'static str, &'static [&'static str])> {
    if which::which("dpkg").is_ok() {
        Some(("dpkg", &["-s"]))
    } else if which::which("rpm").is_ok() {
        Some(("rpm", &["-q", "--whatprovides"]))
    } else if which::which("apk").is_ok() {
        Some(("apk", &["info", "-e"]))
    } else {
        None
    }
}

fn is_valid_package_name(package: &str) -> bool {
    // Names come from a remote catalog; one starting with `-` would reach
    // dpkg/rpm/apk as an option. No real package name does.
    !package.is_empty() && !package.starts_with('-')
}

fn dpkg_status_is_installed(status: &str) -> bool {
    // Debian Status is `<desired> <error> <state>` (e.g. `install ok installed`
    // or `hold ok installed`). Packages in `config-files` or `unpacked` state
    // are not usable as installed system dependencies.
    let mut parts = status.split_whitespace();
    let _desired = parts.next();
    matches!(
        (parts.next(), parts.next(), parts.next()),
        (Some("ok"), Some("installed"), None)
    )
}

/// Parse `dpkg-query -W -f='${Status}\t${Package}\t${Provides}\n'` output into
/// the set of installed package names and their declared virtual `Provides:`
/// targets (#323).
fn parse_dpkg_installed(output: &str) -> HashSet<String> {
    let mut installed = HashSet::new();
    for line in output.lines() {
        let mut fields = line.split('\t');
        let Some(status) = fields.next() else {
            continue;
        };
        if !dpkg_status_is_installed(status) {
            continue;
        }
        let Some(pkg) = fields.next() else {
            continue;
        };
        let pkg = pkg.trim();
        if !pkg.is_empty() {
            installed.insert(pkg.to_string());
        }
        if let Some(provides) = fields.next() {
            for item in provides.split(',') {
                // Provides entries may carry version clauses and architecture
                // qualifiers, e.g. `libfreetype6-dev (= 2.13.2+dfsg-1build3)`
                // or `python3-minimal:any (= 3.12)`.
                let token = item.split('(').next().unwrap_or("").trim();
                if token.is_empty() {
                    continue;
                }
                installed.insert(token.to_string());
                if let Some((base, _arch)) = token.split_once(':') {
                    if !base.is_empty() {
                        installed.insert(base.to_string());
                    }
                }
            }
        }
    }
    installed
}

fn query_dpkg_installed() -> Option<HashSet<String>> {
    let output = std::process::Command::new("dpkg-query")
        .args(["-W", r"-f=${Status}\t${Package}\t${Provides}\n"])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Some(parse_dpkg_installed(&stdout))
}

fn query_installed(cmd: &str, args: &[&str], package: &str) -> Option<bool> {
    if !is_valid_package_name(package) {
        return None;
    }
    std::process::Command::new(cmd)
        .args(args)
        .arg(package)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .ok()
        .map(|status| status.success())
}

pub(crate) fn has_installed_package(package: &str) -> bool {
    if !is_valid_package_name(package) {
        return false;
    }
    if which::which("dpkg-query").is_ok() {
        return query_dpkg_installed().is_some_and(|installed| installed.contains(package));
    }
    package_query().is_some_and(|(cmd, args)| query_installed(cmd, args, package) == Some(true))
}

/// Check which packages are missing on the system.
/// Both Debian (`dpkg-query`) and RPM (`rpm -q --whatprovides`) queries include
/// declared virtual providers (`Provides:`), not just exact package names.
/// If no supported package database is found, skip the check.
pub fn filter_missing(packages: &[SysReq]) -> Vec<&SysReq> {
    if packages.is_empty() {
        return vec![];
    }
    if which::which("dpkg-query").is_ok() {
        let Some(installed) = query_dpkg_installed() else {
            return vec![];
        };
        return packages
            .iter()
            .filter(|req| is_valid_package_name(&req.package) && !installed.contains(&req.package))
            .collect();
    }
    let Some((cmd, args)) = package_query() else {
        debug!("No supported package manager (dpkg/rpm/apk) found, skipping sysreqs check");
        return vec![];
    };
    packages
        .iter()
        .filter(|req| query_installed(cmd, args, &req.package) == Some(false))
        .collect()
}

fn filter_with_overrides<'a>(
    out: &mut SysReqsCheck,
    packages: &'a [SysReq],
    distro: &str,
    overrides: &crate::sysreqs_overrides::Overrides,
) -> Vec<&'a SysReq> {
    filter_missing(packages)
        .into_iter()
        .filter(|req| {
            if let Some(description) = overrides.satisfied_by(distro, &req.package) {
                if !out.overrides_applied.contains(&description) {
                    out.overrides_applied.push(description);
                }
                false
            } else {
                true
            }
        })
        .collect()
}

/// Aggregate result of a sysreqs check across many packages.
#[derive(Debug, Default)]
pub struct SysReqsCheck {
    /// Explicit installed-provider overrides applied during this check.
    pub overrides_applied: Vec<String>,
    /// Missing system packages keyed by R package name.
    pub missing: HashMap<String, Vec<SysReq>>,
    /// Every system package a rule resolved, keyed by R package name —
    /// whether or not it is already installed. `missing` is a subset.
    ///
    /// Populated for `uvr sysdeps --all` (#256), which answers "what does
    /// this project need" rather than "what is absent here". A Dockerfile
    /// wants the whole list: the image being built has none of it yet, so
    /// filtering against the *current* host is exactly the wrong question.
    pub resolved: HashMap<String, Vec<SysReq>>,
    /// Set when the Posit API reported the distro as unsupported.
    /// When true, the API contributed nothing — but the vendored local
    /// rules still ran, so `missing` may well be authoritative. Read this
    /// together with `local_resolved` before claiming the check was skipped.
    pub unsupported_distro: bool,
    /// Set when the single batched index fetch failed outright
    /// (network/HTTP/parse, #148). Every package was checked against the
    /// vendored local rules instead.
    pub lookup_failed: bool,
    /// Number of packages the vendored local rules resolved to at least one
    /// system package. Distinguishes "the fallback ran and found nothing
    /// missing" from "the fallback had nothing to say" — conflating those is
    /// what made a successful Alpine check report itself as skipped.
    pub local_resolved: usize,
    /// Number of packages that declared `SystemRequirements` but which the
    /// vendored local rules could not resolve to any system package.
    ///
    /// Needed because `unsupported_distro` and `lookup_failed` only describe
    /// the *index fetch*, and a package can take the local route while that
    /// fetch succeeds — Bioconductor packages always do (#202), since the
    /// Posit API is CRAN-only. Without this counter a CRAN+Bioc sync whose
    /// index fetch worked reported nothing at all for an unresolved Bioc
    /// requirement: not missing, not degraded, not skipped. Silence there is
    /// precisely the false confidence this subsystem exists to prevent.
    pub local_unresolved: usize,
    /// Deduplicated setup commands for the rules that produced `missing`,
    /// each tagged with the catalog it came from so the consent block can
    /// disclose which half of the plan was fetched over the network.
    pub pre_install: Vec<SetupCommand>,
    /// Deduplicated commands to run after the package install, tagged the
    /// same way.
    pub post_install: Vec<SetupCommand>,
}

/// R package to check sysreqs for.
#[derive(Debug, Clone)]
pub struct PackageSysReqQuery {
    /// Canonical R package name (e.g. `"xml2"`).
    pub name: String,
    /// Raw `SystemRequirements` field from DESCRIPTION, if any. Used only
    /// when the Posit API rejects the distribution and we fall back to
    /// the vendored `r-system-requirements` rules locally.
    pub system_requirements: Option<String>,
    /// True for Bioconductor-sourced packages. The Posit sysreqs API only
    /// covers CRAN and returns HTTP 500 for Bioc names, so looking one up in
    /// the fetched index would be a guaranteed non-match with zero
    /// information (#202) — Bioc packages go straight to the vendored local
    /// rules instead.
    pub bioc: bool,
}

/// Resolve and check system dependencies for a set of packages.
///
/// Flow:
/// 1. Fetch the whole distro's sysreqs index in a single batched request
///    (see `fetch_sysreqs_index`).
/// 2. If PPM reports `UnsupportedDistro` (e.g. Alpine) or the fetch failed
///    outright, fall back to the vendored `r-system-requirements` rules for
///    every package. The fallback matches each package's
///    `SystemRequirements` string against the local rule table. This is the
///    path that addresses issue #30 end-to-end.
/// 3. Bioc packages always go straight to the local rules, regardless of
///    the index outcome — the Posit API is CRAN-only and 500s for Bioc
///    names (#202).
/// 4. Filter the resolved deps through the installed package manager
///    (`dpkg`/`rpm`/`apk`) to surface only the ones that are actually
///    missing.
///
/// Returns both the missing-deps map and flags indicating whether PPM
/// rejected the distribution or the fetch failed (set true even when the
/// local fallback fills in results, so callers can mention the provenance if
/// they want).
pub async fn check_system_deps(
    client: &reqwest::Client,
    packages: &[PackageSysReqQuery],
    distro: &str,
) -> crate::error::Result<SysReqsCheck> {
    let overrides = crate::sysreqs_overrides::Overrides::load()?;
    let mut out = SysReqsCheck::default();

    // Skip the fetch entirely when every package in the sync is Bioc-sourced:
    // the index would never be consulted (see the loop below), so fetching
    // it would just be a wasted round trip that could also spuriously flag
    // `lookup_failed` on a network hiccup, even though nothing in this sync
    // actually depended on reaching the API (#202).
    let needs_index = packages.iter().any(|pkg| !pkg.bioc);

    // One request for the whole sync, not one per package.
    let index = if needs_index {
        match fetch_sysreqs_index(client, distro).await {
            SysReqIndex::Supported(idx) => Some(idx),
            SysReqIndex::UnsupportedDistro => {
                out.unsupported_distro = true;
                None
            }
            SysReqIndex::LookupFailed => {
                out.lookup_failed = true;
                None
            }
        }
    } else {
        None
    };

    apply_index(&mut out, packages, index.as_ref(), distro, &overrides);

    Ok(out)
}

/// Decide, per package, whether to use the fetched index or the vendored
/// local rules, and record the outcome.
///
/// Synchronous and free of I/O beyond `filter_missing`'s package-manager
/// queries, so it can be exercised directly with a hand-built `index`
/// instead of requiring network access — that is the whole reason this is
/// split out of `check_system_deps`.
fn apply_index(
    out: &mut SysReqsCheck,
    packages: &[PackageSysReqQuery],
    index: Option<&HashMap<String, SysReqIndexEntry>>,
    distro: &str,
    overrides: &crate::sysreqs_overrides::Overrides,
) {
    for pkg in packages {
        // The Posit API is CRAN-only; Bioc names are absent from its index,
        // so check them against the vendored local rules directly (#202).
        let Some(index) = index.filter(|_| !pkg.bioc) else {
            check_pkg_local(out, pkg, distro, overrides);
            continue;
        };
        let Some(entry) = index.get(&pkg.name) else {
            // Absent from the index means the package declares no system
            // requirements, which is the common case.
            continue;
        };
        if !entry.packages.is_empty() {
            merge_reqs(&mut out.resolved, &pkg.name, entry.packages.iter().cloned());
        }
        let missing = filter_with_overrides(out, &entry.packages, distro, overrides);
        if !missing.is_empty() {
            // Same rule as the local path: setup commands only matter when
            // something is actually missing — otherwise every sync on a
            // Rocky box would re-enable EPEL.
            //
            // Dedup keeps the first occurrence across packages, which assumes
            // rule commands are order-independent across rules — see the
            // ordering note on `sysreqs_rules::resolve_local` for the one
            // known (EOL-Ubuntu-only) case where that assumption bites.
            for cmd in &entry.pre_install {
                push_setup_command(&mut out.pre_install, cmd, CommandSource::PositApi);
            }
            for cmd in &entry.post_install {
                push_setup_command(&mut out.post_install, cmd, CommandSource::PositApi);
            }
            merge_reqs(&mut out.missing, &pkg.name, missing.into_iter().cloned());
        }
    }
}

/// Add `reqs` to `name`'s entry in `map`, skipping packages already listed.
/// Two queries can share a name, such as the project's own query and a
/// locked package of the same name, and the second must not replace the
/// first.
fn merge_reqs(
    map: &mut HashMap<String, Vec<SysReq>>,
    name: &str,
    reqs: impl IntoIterator<Item = SysReq>,
) {
    let entry = map.entry(name.to_string()).or_default();
    for req in reqs {
        if !entry.iter().any(|r| r.package == req.package) {
            entry.push(req);
        }
    }
}

/// Check one package's `SystemRequirements` against the vendored
/// `r-system-requirements` rules and record any missing system packages.
/// Shared by the unsupported-distro / lookup-failed fallback in
/// `apply_index` and the direct Bioc bypass in the same function.
fn check_pkg_local(
    out: &mut SysReqsCheck,
    pkg: &PackageSysReqQuery,
    distro: &str,
    overrides: &crate::sysreqs_overrides::Overrides,
) {
    let (distribution, version) = distro.split_once('-').unwrap_or((distro, ""));
    let Some(sys_req_text) = pkg.system_requirements.as_deref() else {
        return;
    };
    let local = sysreqs_rules::resolve_local(sys_req_text, distribution, version);
    let resolved: Vec<SysReq> = local
        .packages
        .into_iter()
        .map(|package| SysReq { package })
        .collect();
    if resolved.is_empty() {
        // Declared requirements that no vendored rule matched. The caller
        // must be able to say so even when the index fetch succeeded, or a
        // Bioc package's unresolved requirements pass in total silence.
        if !sys_req_text.trim().is_empty() {
            out.local_unresolved += 1;
        }
        return;
    }
    // Past this point the local rules produced a real answer for this
    // package, whether or not anything turns out to be missing.
    out.local_resolved += 1;
    merge_reqs(&mut out.resolved, &pkg.name, resolved.iter().cloned());
    let missing = filter_with_overrides(out, &resolved, distro, overrides);
    if !missing.is_empty() {
        // Setup commands only matter when something is actually missing —
        // otherwise every sync on a Rocky box would re-enable EPEL.
        for cmd in &local.pre_install {
            push_setup_command(&mut out.pre_install, cmd, CommandSource::Vendored);
        }
        for cmd in &local.post_install {
            push_setup_command(&mut out.post_install, cmd, CommandSource::Vendored);
        }
        merge_reqs(&mut out.missing, &pkg.name, missing.into_iter().cloned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn api_overrides_are_deduplicated_and_drop_unneeded_setup_commands() {
        if !with_fake_rpm(
            "api_overrides_are_deduplicated_and_drop_unneeded_setup_commands",
            "#!/bin/sh\n[ \"$*\" = '-q --whatprovides bash' ]\n",
        ) {
            return;
        }
        assert!(has_installed_package("bash"));
        let overrides = crate::sysreqs_overrides::Overrides::parse(
            "[[overrides]]\ndistro = 'redhat-9'\npackage = 'uvr-test-legacy-devel'\ninstalled = 'bash'",
        )
        .unwrap();
        // Use the actual API entry type so this also tests the API path when
        // both packages share a single overridden requirement.
        let mut index = HashMap::new();
        for name in ["first", "second"] {
            index.insert(
                name.to_string(),
                SysReqIndexEntry {
                    packages: vec![SysReq {
                        package: "uvr-test-legacy-devel".into(),
                    }],
                    pre_install: vec!["echo setup".into()],
                    post_install: vec!["echo done".into()],
                },
            );
        }
        let packages: Vec<_> = ["first", "second"]
            .into_iter()
            .map(|name| PackageSysReqQuery {
                name: name.into(),
                system_requirements: None,
                bioc: false,
            })
            .collect();
        let mut out = SysReqsCheck::default();
        apply_index(&mut out, &packages, Some(&index), "redhat-9", &overrides);
        assert!(out.missing.is_empty());
        assert_eq!(out.overrides_applied.len(), 1);
        assert!(out.pre_install.is_empty());
        assert!(out.post_install.is_empty());

        let mut unmatched = SysReqsCheck::default();
        apply_index(
            &mut unmatched,
            &packages,
            Some(&index),
            "redhat-10",
            &overrides,
        );
        assert_eq!(unmatched.missing.len(), 2);
        assert!(unmatched.overrides_applied.is_empty());
        assert_eq!(unmatched.pre_install.len(), 1);
        assert_eq!(unmatched.post_install.len(), 1);
    }

    // Each test runs itself in a child with an isolated PATH, including on
    // hosts such as Arch that have none of the supported package databases.
    #[cfg(unix)]
    fn with_fake_pm(test: &str, bin_name: &str, script: &str) -> bool {
        use std::os::unix::fs::PermissionsExt;
        // Other unit tests change loader variables; inherit a stable snapshot.
        let _env = crate::env_vars::env_lock();
        if std::env::var("UVR_TEST_SYSREQS_CHILD").as_deref() == Ok(test) {
            return true;
        }
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join(bin_name);
        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("sysreqs::tests::{test}"), "--nocapture"])
            .env("PATH", dir.path())
            .env("UVR_TEST_SYSREQS_CHILD", test)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("test result: ok. 1 passed"),
            "child did not run sysreqs::tests::{test}"
        );
        false
    }

    #[cfg(unix)]
    fn with_fake_rpm(test: &str, script: &str) -> bool {
        with_fake_pm(test, "rpm", script)
    }

    #[test]
    fn parse_dpkg_installed_includes_virtual_provides_and_ignores_uninstalled() {
        // Real Ubuntu 24.04 (noble) case from #323: libfreetype6-dev is only a
        // virtual Provides: of libfreetype-dev, not a standalone package.
        let sample = "\
install ok installed\tlibfreetype-dev\tlibfreetype6-dev (= 2.13.2+dfsg-1build3)\n\
hold ok installed\tlibssl-dev\t\n\
install ok installed\tpython3-dev\tpython3-dev:any (= 3.12.3-0ubuntu2), libpython3-all-dev\n\
deinstall ok config-files\toldpkg\tvirtual-old\n\
install ok unpacked\thalfpkg\tvirtual-half\n\
install reinstreq installed\tbrokenpkg\tvirtual-broken\n";
        let installed = parse_dpkg_installed(sample);

        assert!(installed.contains("libfreetype-dev"));
        assert!(installed.contains("libfreetype6-dev"));
        assert!(installed.contains("libssl-dev"));
        assert!(installed.contains("python3-dev"));
        assert!(installed.contains("python3-dev:any"));
        assert!(installed.contains("libpython3-all-dev"));

        assert!(!installed.contains("oldpkg"));
        assert!(!installed.contains("virtual-old"));
        assert!(!installed.contains("halfpkg"));
        assert!(!installed.contains("virtual-half"));
        assert!(!installed.contains("brokenpkg"));
        assert!(!installed.contains("virtual-broken"));
    }

    #[cfg(unix)]
    #[test]
    fn dpkg_query_recognizes_virtual_provides_end_to_end() {
        let script = "#!/bin/sh\n\
printf 'install ok installed\\tlibfreetype-dev\\tlibfreetype6-dev (= 2.13.2+dfsg-1build3)\\n'\n\
printf 'deinstall ok config-files\\tremoved-pkg\\tvirtual-removed\\n'\n";
        if !with_fake_pm(
            "dpkg_query_recognizes_virtual_provides_end_to_end",
            "dpkg-query",
            script,
        ) {
            return;
        }
        assert!(has_installed_package("libfreetype-dev"));
        assert!(has_installed_package("libfreetype6-dev"));
        assert!(!has_installed_package("removed-pkg"));
        assert!(!has_installed_package("virtual-removed"));
        assert!(!has_installed_package("--bad-flag"));

        let reqs = [
            SysReq {
                package: "libfreetype6-dev".into(),
            },
            SysReq {
                package: "libpng-dev".into(),
            },
            SysReq {
                package: "removed-pkg".into(),
            },
        ];
        let missing: Vec<&str> = filter_missing(&reqs)
            .into_iter()
            .map(|r| r.package.as_str())
            .collect();
        assert_eq!(missing, vec!["libpng-dev", "removed-pkg"]);
    }

    #[cfg(unix)]
    #[test]
    fn dpkg_query_failure_is_neither_missing_nor_installed() {
        if !with_fake_pm(
            "dpkg_query_failure_is_neither_missing_nor_installed",
            "dpkg-query",
            "#!/bin/sh\nexit 1\n",
        ) {
            return;
        }
        assert!(!has_installed_package("libfreetype6-dev"));
        let reqs = [SysReq {
            package: "libfreetype6-dev".into(),
        }];
        assert!(filter_missing(&reqs).is_empty());
    }

    #[test]
    fn a_name_that_looks_like_an_option_is_never_probed() {
        // `true` would report "installed" for anything it is given.
        for name in ["--root=/x", "-q", ""] {
            assert_eq!(query_installed("true", &[], name), None, "{name:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn probe_spawn_failure_is_neither_missing_nor_an_installed_alternative() {
        // which finds the executable, but exec cannot find its interpreter.
        if !with_fake_rpm(
            "probe_spawn_failure_is_neither_missing_nor_an_installed_alternative",
            "#!/uvr-nonexistent-interpreter\n",
        ) {
            return;
        }
        assert!(package_query().is_some());
        assert_eq!(
            query_installed("rpm", &["-q", "--whatprovides"], "sdk"),
            None
        );
        assert!(!has_installed_package("sdk"));
        let reqs = [SysReq {
            package: "sdk".into(),
        }];
        assert!(filter_missing(&reqs).is_empty());
        let overrides = crate::sysreqs_overrides::Overrides::parse(
            "[[overrides]]\ndistro = 'redhat-9'\npackage = 'legacy'\ninstalled = 'sdk'",
        )
        .unwrap();
        assert!(overrides.satisfied_by("redhat-9", "legacy").is_none());
    }

    #[test]
    fn every_package_manager_names_a_runnable_install_command() {
        // #226: uvr named `apt-get` on hosts that have no apt-get. Every
        // variant must produce a command whose program is its own binary
        // and which ends in the packages — no cross-distro guessing.
        for pm in [
            PackageManager::Apk,
            PackageManager::Dnf,
            PackageManager::Microdnf,
            PackageManager::Yum,
            PackageManager::Zypper,
            PackageManager::Pacman,
            PackageManager::AptGet,
        ] {
            let cmd = pm.install_command(&["libxml2-devel", "gdal-devel"]);
            assert!(
                cmd.starts_with(pm.program()),
                "{cmd} should invoke {}",
                pm.program()
            );
            assert!(cmd.ends_with("libxml2-devel gdal-devel"), "{cmd}");
            assert!(
                !pm.install_args().is_empty(),
                "{} has no verb",
                pm.program()
            );
            assert!(!pm.build_toolchain_package().is_empty());
        }
    }

    #[test]
    fn zypper_and_pacman_are_never_told_to_run_apt_get() {
        // The exact bug: the correct package name paired with a command
        // that isn't installed on the host.
        assert_eq!(
            PackageManager::Zypper.install_command(&["libxml2-devel"]),
            "zypper --non-interactive --gpg-auto-import-keys install -y libxml2-devel"
        );
        assert_eq!(
            PackageManager::Pacman.install_command(&["libxml2"]),
            "pacman -S --noconfirm --needed libxml2"
        );
        assert_eq!(
            PackageManager::Yum.install_command(&["libxml2-devel"]),
            "yum install -y libxml2-devel"
        );
        // And the toolchain hint stops naming a Debian package everywhere.
        assert_eq!(
            PackageManager::Zypper.build_toolchain_package(),
            "gcc gcc-c++ make"
        );
        assert_eq!(
            PackageManager::Pacman.build_toolchain_package(),
            "base-devel"
        );
        assert_eq!(PackageManager::Apk.build_toolchain_package(), "build-base");
        assert_eq!(
            PackageManager::AptGet.build_toolchain_package(),
            "build-essential"
        );
    }

    #[test]
    fn detect_returns_something_runnable_or_nothing() {
        // Whatever this host has, detection must not claim a manager whose
        // binary isn't actually on PATH — that was the whole defect.
        if let Some(pm) = PackageManager::detect() {
            assert!(
                which::which(pm.program()).is_ok(),
                "detect() returned {} but it is not on PATH",
                pm.program()
            );
        }
    }

    #[test]
    fn bioc_packages_skip_the_posit_api_entirely() {
        let _env = crate::env_vars::env_lock();
        // #202: the Posit sysreqs API 500s for every Bioc name. Bioc-flagged
        // queries must go straight to local rules: no request is made, so
        // neither lookup_failed (API contact failed) nor unsupported_distro
        // can be set — on any machine, online or offline. If this test hangs
        // or flags lookup_failed, the API skip regressed.
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_millis(200))
            .build()
            .unwrap();
        let queries = vec![
            PackageSysReqQuery {
                name: "SummarizedExperiment".into(),
                system_requirements: None,
                bioc: true,
            },
            PackageSysReqQuery {
                name: "Rhtslib".into(),
                system_requirements: Some("libbz2 & liblzma & GNU make".into()),
                bioc: true,
            },
        ];
        let check = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(check_system_deps(&client, &queries, "ubuntu-22.04"))
            .unwrap();
        assert!(!check.lookup_failed, "no API contact → no failed lookups");
        assert!(!check.unsupported_distro);
    }

    #[test]
    fn rhel_normalizes_to_the_posit_vocabulary() {
        // #209: UBI/RHEL report ID="rhel", VERSION_ID="8.10". Posit's API
        // answers only for redhat/8, and every vendored rule is written as
        // `redhat` with versions ["8"] — so the raw pair matched neither.
        assert_eq!(
            normalize_distro("rhel", "8.10"),
            ("redhat".to_string(), "8".to_string())
        );
        assert_eq!(
            normalize_distro("rocky", "9.3"),
            ("rockylinux".to_string(), "9".to_string())
        );
        assert_eq!(
            normalize_distro("almalinux", "10.0"),
            ("rockylinux".to_string(), "10".to_string())
        );
        assert_eq!(
            normalize_distro("sles", "12.3"),
            ("sle".to_string(), "12.3".to_string())
        );
    }

    #[test]
    fn oracle_linux_is_treated_as_a_rhel_rebuild() {
        // #209, from @gdevenyi's image sweep: `oraclelinux:8` reports
        // ID="ol", VERSION_ID="8.10" — unknown to both catalogs, so OL
        // resolved nothing at all.
        assert_eq!(
            normalize_distro("ol", "8.10"),
            ("redhat".to_string(), "8".to_string())
        );
        let (distribution, release) = normalize_distro("ol", "8.10");
        let pkgs = sysreqs_rules::resolve_local("libxml2 (>= 2.6.3)", &distribution, &release);
        assert!(
            pkgs.packages.iter().any(|p| p == "libxml2-devel"),
            "expected libxml2-devel for ol-8.10, got {pkgs:?}"
        );
    }

    #[test]
    fn centos_keeps_its_own_identity() {
        // CentOS has its own rule entries (epel / powertools pre-installs) and
        // the API rejects it at every release, so it stays local-rules-only
        // rather than being folded into `redhat` here. Mapping Stream >= 9 to
        // `redhat` would upgrade it to API answers, but that is a behaviour
        // change with a 7/8 boundary to argue, not part of this fix.
        assert_eq!(
            normalize_distro("centos", "9"),
            ("centos".to_string(), "9".to_string())
        );
        let pkgs = sysreqs_rules::resolve_local("libxml2 (>= 2.6.3)", "centos", "9");
        assert!(
            pkgs.packages.iter().any(|p| p == "libxml2-devel"),
            "expected the version-less centos rules to still resolve, got {pkgs:?}"
        );
    }

    #[test]
    fn non_rhel_distros_keep_their_full_version() {
        // Ubuntu is keyed "22.04" and openSUSE "15.6" in both catalogs;
        // truncating either to a major would match nothing.
        assert_eq!(
            normalize_distro("ubuntu", "22.04"),
            ("ubuntu".to_string(), "22.04".to_string())
        );
        assert_eq!(
            normalize_distro("opensuse-leap", "15.6"),
            ("opensuse".to_string(), "15.6".to_string())
        );
        assert_eq!(
            normalize_distro("debian", "12"),
            ("debian".to_string(), "12".to_string())
        );
        // Alpine keeps its patch version; `resolve_local` truncates it to
        // major.minor when matching rules (#30).
        assert_eq!(
            normalize_distro("alpine", "3.24.1"),
            ("alpine".to_string(), "3.24.1".to_string())
        );
    }

    #[test]
    fn normalized_rhel_resolves_against_the_local_rules() {
        // The other half of #209: with the normalized pair the vendored rules
        // finally match, so the local fallback works even when the API can't
        // be reached.
        let (distribution, release) = normalize_distro("rhel", "8.10");
        let pkgs = sysreqs_rules::resolve_local("libxml2 (>= 2.6.3)", &distribution, &release);
        assert!(
            pkgs.packages.iter().any(|p| p == "libxml2-devel"),
            "expected libxml2-devel for rhel-8.10, got {pkgs:?}"
        );
        let gdal = sysreqs_rules::resolve_local("GDAL (>= 2.2.3)", &distribution, &release);
        assert!(
            gdal.packages.iter().any(|p| p == "gdal-devel"),
            "expected gdal-devel for rhel-8.10, got {gdal:?}"
        );
    }

    #[test]
    fn catalogs_are_asked_under_a_name_they_publish() {
        // Posit serves rockylinux from 9 on, and centos only through 8
        // (verified against /__api__/status). Asking under the RHEL name is
        // what turns a degraded-check warning back into a real answer.
        assert_eq!(catalog_alias("rockylinux", "8"), ("redhat", "8"));
        assert_eq!(catalog_alias("centos", "9"), ("redhat", "9"));
        assert_eq!(catalog_alias("centos", "10"), ("redhat", "10"));

        // Everything Posit does publish is left alone.
        assert_eq!(catalog_alias("rockylinux", "9"), ("rockylinux", "9"));
        assert_eq!(catalog_alias("rockylinux", "10"), ("rockylinux", "10"));
        assert_eq!(catalog_alias("centos", "7"), ("centos", "7"));
        assert_eq!(catalog_alias("centos", "8"), ("centos", "8"));
        assert_eq!(catalog_alias("redhat", "8"), ("redhat", "8"));
        assert_eq!(catalog_alias("ubuntu", "22.04"), ("ubuntu", "22.04"));
        // Not a release number: must not be mistaken for a Stream major.
        assert_eq!(catalog_alias("centos", "stream"), ("centos", "stream"));
    }

    #[test]
    fn the_local_rules_are_not_aliased() {
        // The alias exists for the API only. These pairs resolve *differently*
        // in the vendored rules, so aliasing the local lookup as well would
        // trade a spurious warning for wrong package names.
        assert!(
            sysreqs_rules::resolve_local("leptonica", "rockylinux", "8")
                .packages
                .iter()
                .any(|p| p == "leptonica-devel"),
            "rockylinux 8 carries leptonica-devel"
        );
        assert!(
            sysreqs_rules::resolve_local("leptonica", "redhat", "8")
                .packages
                .is_empty(),
            "redhat 8 does not — aliasing the local lookup would lose it"
        );
        // Both halves of the libarchive divergence, so the test actually
        // guards the claim: aliasing the local lookup would swap a headers
        // package for a runtime one, and a source build would fail at
        // configure with nothing pointing at the cause.
        assert!(
            sysreqs_rules::resolve_local("libarchive", "centos", "8")
                .packages
                .iter()
                .any(|p| p == "libarchive-devel"),
            "centos 8 wants the -devel package"
        );
        assert_eq!(
            sysreqs_rules::resolve_local("libarchive", "redhat", "8").packages,
            vec!["libarchive".to_string()],
            "redhat 8 names the runtime package, not the headers"
        );
    }

    #[test]
    fn oracle_linux_also_gets_rhel_binaries() {
        // The sysreqs half of this alias landed with #209; the binary half did
        // not, so OL hosts resolved their system deps correctly and then
        // compiled every package because `ol-8.10` maps to no PPM codename.
        // Both axes have to agree or the alias is only half applied.
        assert_eq!(
            crate::r_version::downloader::detect_posit_distro_slug_from_os_release(Some(
                "ID=ol\nVERSION_ID=8.10\n"
            )),
            "rhel-8"
        );
        assert_eq!(
            crate::registry::p3m::ppm_linux_codename("rhel-8"),
            Some("centos8")
        );
    }

    #[test]
    fn detect_distro_format() {
        // This test only makes assertions on Linux
        if cfg!(target_os = "linux") {
            if let Some(distro) = detect_linux_distro() {
                assert!(
                    distro.contains('-'),
                    "expected format 'id-version', got: {distro}"
                );
            }
        }
    }

    #[test]
    fn filter_missing_with_nonexistent_package() {
        if !cfg!(target_os = "linux") {
            return;
        }
        // `filter_missing` documents itself as a no-op without dpkg/rpm/apk,
        // so asserting it reports something requires one of them to exist.
        // The test used to assume every Linux has one and failed on Arch,
        // NixOS, Gentoo and friends — a false alarm for anyone developing
        // uvr there.
        if which::which("dpkg").is_err()
            && which::which("rpm").is_err()
            && which::which("apk").is_err()
        {
            eprintln!("skipping: no dpkg/rpm/apk on this system");
            return;
        }
        let reqs = vec![SysReq {
            package: "uvr-nonexistent-pkg-12345".to_string(),
        }];
        let missing = filter_missing(&reqs);
        assert_eq!(missing.len(), 1);
    }

    #[test]
    fn filter_missing_is_a_no_op_without_a_package_manager() {
        // The other half of the contract: with no supported package manager
        // we report nothing missing rather than guessing. Callers must treat
        // that as "unverified", not "verified clean" — see `check_system_deps`.
        if which::which("dpkg").is_ok()
            || which::which("rpm").is_ok()
            || which::which("apk").is_ok()
        {
            eprintln!("skipping: a supported package manager is present");
            return;
        }
        let reqs = vec![SysReq {
            package: "uvr-nonexistent-pkg-12345".to_string(),
        }];
        assert!(filter_missing(&reqs).is_empty());
    }

    #[test]
    fn detects_ppm_unsupported_system_body() {
        // Observed on Alpine across 3.15–3.21 (issue #30).
        assert!(is_unsupported_system_body(
            r#"{"code":14,"error":"Unsupported system"}"#
        ));
        assert!(!is_unsupported_system_body(r#"{"requirements":[]}"#));
        assert!(!is_unsupported_system_body(""));
    }

    #[test]
    fn local_fallback_resolves_alpine_xml2_requirements() {
        // Direct smoke test of the fallback path: given an Alpine-targeted
        // SystemRequirements string, the vendored rules should produce the
        // apk-compatible package name. This is the invariant issue #30 needs.
        let pkgs = sysreqs_rules::resolve_local("libxml2 (>= 2.9.0)", "alpine", "3.21");
        assert!(
            pkgs.packages.iter().any(|p| p == "libxml2-dev"),
            "expected libxml2-dev in fallback output, got {pkgs:?}"
        );
    }

    #[test]
    fn local_resolution_is_recorded_even_when_nothing_is_missing() {
        // The Alpine bug: the vendored rules DO resolve `libxml2` on
        // alpine-3.23.5, so a run where every resolved package is already
        // installed is a *successful* check, not a skipped one. The counter
        // is incremented before `filter_missing` runs, so this assertion is
        // independent of what is installed on the test host.
        let mut out = SysReqsCheck::default();
        let pkg = PackageSysReqQuery {
            name: "xml2".to_string(),
            system_requirements: Some(
                "libxml2: libxml2-dev (deb), libxml2-devel (rpm)".to_string(),
            ),
            bioc: false,
        };
        check_pkg_local(
            &mut out,
            &pkg,
            "alpine-3.23.5",
            &crate::sysreqs_overrides::Overrides::default(),
        );
        assert_eq!(
            out.local_resolved, 1,
            "libxml2 resolves to libxml2-dev on alpine; that is a real answer"
        );
    }

    #[test]
    fn no_sysreqs_field_does_not_count_as_a_local_resolution() {
        let mut out = SysReqsCheck::default();
        let pkg = PackageSysReqQuery {
            name: "jsonlite".to_string(),
            system_requirements: None,
            bioc: false,
        };
        check_pkg_local(
            &mut out,
            &pkg,
            "alpine-3.23.5",
            &crate::sysreqs_overrides::Overrides::default(),
        );
        assert_eq!(out.local_resolved, 0);
    }

    #[test]
    fn unmatched_sysreqs_text_does_not_count_as_a_local_resolution() {
        // A non-empty SystemRequirements string that matches no vendored rule
        // is the genuine "we could not check this" case and must stay
        // distinguishable from the two above.
        let mut out = SysReqsCheck::default();
        let pkg = PackageSysReqQuery {
            name: "madeup".to_string(),
            system_requirements: Some("a-library-no-rule-mentions-xyzzy".to_string()),
            bioc: false,
        };
        check_pkg_local(
            &mut out,
            &pkg,
            "alpine-3.23.5",
            &crate::sysreqs_overrides::Overrides::default(),
        );
        assert_eq!(out.local_resolved, 0);
    }

    #[test]
    fn no_index_falls_back_to_local_rules_for_every_package() {
        // The unsupported-distro / lookup-failed case: `apply_index` gets
        // `index = None` and must run every package through the vendored
        // local rules rather than skipping them. Assert on `local_resolved`,
        // not `missing` — the counter is incremented before `filter_missing`
        // runs, so it holds regardless of what is installed on the test
        // host (the Alpine bug this whole check exists to catch).
        let mut out = SysReqsCheck::default();
        let packages = vec![PackageSysReqQuery {
            name: "xml2".to_string(),
            system_requirements: Some(
                "libxml2: libxml2-dev (deb), libxml2-devel (rpm)".to_string(),
            ),
            bioc: false,
        }];
        apply_index(
            &mut out,
            &packages,
            None,
            "alpine-3.23.5",
            &crate::sysreqs_overrides::Overrides::default(),
        );
        assert_eq!(
            out.local_resolved, 1,
            "with no index, xml2 must be resolved via the local rules"
        );
    }

    #[test]
    fn a_package_present_in_the_index_is_not_also_checked_locally() {
        // The common, covered-distro case: when the index has an entry, it
        // is authoritative and the local rules must NOT run — even though
        // `system_requirements` here would resolve locally too, proving the
        // index path was actually taken instead of the fallback.
        let mut index = HashMap::new();
        index.insert(
            "curl".to_string(),
            SysReqIndexEntry {
                packages: vec![SysReq {
                    package: "libcurl4-openssl-dev".to_string(),
                }],
                ..Default::default()
            },
        );
        let mut out = SysReqsCheck::default();
        let packages = vec![PackageSysReqQuery {
            name: "curl".to_string(),
            system_requirements: Some("libxml2 (>= 2.6.3)".to_string()),
            bioc: false,
        }];
        apply_index(
            &mut out,
            &packages,
            Some(&index),
            "ubuntu-22.04",
            &crate::sysreqs_overrides::Overrides::default(),
        );
        assert_eq!(
            out.local_resolved, 0,
            "curl is in the index, so the local rules must be bypassed entirely"
        );
    }

    #[test]
    fn resolved_records_index_deps_regardless_of_what_is_installed() {
        // #256: `uvr sysdeps --all` asks "what does this project need",
        // not "what is absent from this host". A Dockerfile needs the
        // former — the image being built has none of it yet — so `resolved`
        // is populated before `filter_missing` runs and is independent of
        // whether dpkg/rpm/apk exist here at all.
        let mut index = HashMap::new();
        index.insert(
            "xml2".to_string(),
            SysReqIndexEntry {
                packages: vec![SysReq {
                    package: "libxml2-dev".to_string(),
                }],
                ..Default::default()
            },
        );
        let mut out = SysReqsCheck::default();
        let packages = vec![PackageSysReqQuery {
            name: "xml2".to_string(),
            system_requirements: None,
            bioc: false,
        }];
        apply_index(
            &mut out,
            &packages,
            Some(&index),
            "ubuntu-22.04",
            &crate::sysreqs_overrides::Overrides::default(),
        );

        let deps = out.resolved.get("xml2").expect("xml2 must be recorded");
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0].package, "libxml2-dev");
    }

    #[test]
    fn resolved_records_local_rule_deps_too() {
        // The vendored-rules path must populate `resolved` as well, or
        // `--all` would go quiet on exactly the distros that depend on the
        // fallback (Alpine, Fedora) while still reporting missing deps.
        let mut out = SysReqsCheck::default();
        let packages = vec![PackageSysReqQuery {
            name: "curl".to_string(),
            system_requirements: Some("libcurl".to_string()),
            bioc: false,
        }];
        apply_index(
            &mut out,
            &packages,
            None,
            "ubuntu-22.04",
            &crate::sysreqs_overrides::Overrides::default(),
        );

        assert_eq!(out.local_resolved, 1, "the local rules must have matched");
        assert!(
            out.resolved.contains_key("curl"),
            "resolved: {:?}",
            out.resolved
        );
    }

    #[test]
    fn a_package_absent_from_the_index_is_skipped_not_faulted() {
        // Absence from the index means "declares no system requirements",
        // per `parse_sysreqs_index`'s own contract — not an error, and not
        // a reason to fall back to local rules for that package.
        //
        // `system_requirements` is deliberately set to a string that WOULD
        // resolve locally (the same trigger already verified elsewhere in
        // this file to resolve on ubuntu-22.04) so this test can actually
        // tell "skipped" apart from "silently fell back to local rules" —
        // with `None` here, both behaviours produce identical output
        // (`check_pkg_local` no-ops on `None` regardless), making the
        // assertions vacuous.
        let mut index = HashMap::new();
        index.insert(
            "curl".to_string(),
            SysReqIndexEntry {
                packages: vec![SysReq {
                    package: "libcurl4-openssl-dev".to_string(),
                }],
                ..Default::default()
            },
        );
        let mut out = SysReqsCheck::default();
        let packages = vec![PackageSysReqQuery {
            name: "jsonlite".to_string(),
            system_requirements: Some("libxml2 (>= 2.6.3)".to_string()),
            bioc: false,
        }];
        apply_index(
            &mut out,
            &packages,
            Some(&index),
            "ubuntu-22.04",
            &crate::sysreqs_overrides::Overrides::default(),
        );
        assert!(
            out.missing.is_empty(),
            "a package absent from the index must not produce a missing entry"
        );
        assert_eq!(
            out.local_resolved, 0,
            "a package absent from the index must not fall back to local rules"
        );
    }

    #[test]
    fn queries_sharing_a_name_combine_their_requirements() {
        // The project's own query is named after the project, which can
        // match a locked package. Both requirement sets must survive.
        let mut out = SysReqsCheck::default();
        let packages = vec![
            PackageSysReqQuery {
                name: "units".to_string(),
                system_requirements: Some("udunits-2".to_string()),
                bioc: true,
            },
            PackageSysReqQuery {
                name: "units".to_string(),
                system_requirements: Some("libxml2".to_string()),
                bioc: true,
            },
        ];
        apply_index(
            &mut out,
            &packages,
            None,
            "ubuntu-22.04",
            &crate::sysreqs_overrides::Overrides::default(),
        );
        let mut names: Vec<&str> = out.resolved["units"]
            .iter()
            .map(|r| r.package.as_str())
            .collect();
        names.sort_unstable();
        assert_eq!(names, ["libudunits2-dev", "libxml2-dev"]);
    }

    #[test]
    fn mixed_bioc_and_cran_packages_split_between_index_and_local_rules() {
        // The subtle case the `.filter(|_| !pkg.bioc)` line encodes: in a
        // single sync with a fetched index, the Bioc package must still go
        // to the local rules while the CRAN package alongside it uses the
        // index, even though both apply_index calls share the same `Some`
        // index.
        let mut index = HashMap::new();
        index.insert(
            "curl".to_string(),
            SysReqIndexEntry {
                packages: vec![SysReq {
                    package: "libcurl4-openssl-dev".to_string(),
                }],
                ..Default::default()
            },
        );
        let mut out = SysReqsCheck::default();
        let packages = vec![
            PackageSysReqQuery {
                name: "Rhtslib".to_string(),
                system_requirements: Some("libxml2 (>= 2.6.3)".to_string()),
                bioc: true,
            },
            PackageSysReqQuery {
                name: "curl".to_string(),
                system_requirements: Some("libxml2 (>= 2.6.3)".to_string()),
                bioc: false,
            },
        ];
        apply_index(
            &mut out,
            &packages,
            Some(&index),
            "ubuntu-22.04",
            &crate::sysreqs_overrides::Overrides::default(),
        );
        assert_eq!(
            out.local_resolved, 1,
            "only the Bioc package (Rhtslib) should have gone through the local rules"
        );
    }

    #[test]
    fn an_unresolved_bioc_requirement_is_counted_even_when_the_index_succeeded() {
        // The silent-hole case: the index fetch works (so neither
        // lookup_failed nor unsupported_distro is set), a Bioc package
        // takes the local route as it always must, and no vendored rule
        // matches its declared requirements. Nothing lands in `missing`,
        // nothing increments `local_resolved` — so without this counter the
        // caller has no signal at all and reports a check that never
        // happened as one that passed.
        let mut index = HashMap::new();
        index.insert(
            "curl".to_string(),
            SysReqIndexEntry {
                packages: vec![SysReq {
                    package: "libcurl4-openssl-dev".to_string(),
                }],
                ..Default::default()
            },
        );
        let mut out = SysReqsCheck::default();
        let packages = vec![
            PackageSysReqQuery {
                name: "SomeBiocPkg".to_string(),
                // Deliberately unmatchable by any vendored rule.
                system_requirements: Some("Frobnicator Toolkit (>= 9.9)".to_string()),
                bioc: true,
            },
            PackageSysReqQuery {
                name: "curl".to_string(),
                system_requirements: None,
                bioc: false,
            },
        ];
        apply_index(
            &mut out,
            &packages,
            Some(&index),
            "ubuntu-22.04",
            &crate::sysreqs_overrides::Overrides::default(),
        );
        assert_eq!(out.local_resolved, 0);
        assert_eq!(
            out.local_unresolved, 1,
            "an unmatched declared requirement must be counted, not silently dropped"
        );
        assert!(!out.lookup_failed, "the index fetch itself was fine");
        assert!(!out.unsupported_distro);
    }

    #[test]
    fn packages_declaring_nothing_are_not_counted_as_unresolved() {
        // The counter must mean "we couldn't answer a question that was
        // asked", not "no question was asked" — otherwise every ordinary
        // pure-R Bioc package would trip the warning.
        let mut out = SysReqsCheck::default();
        let packages = vec![
            PackageSysReqQuery {
                name: "PureBiocPkg".to_string(),
                system_requirements: None,
                bioc: true,
            },
            PackageSysReqQuery {
                name: "BlankReqs".to_string(),
                system_requirements: Some("   ".to_string()),
                bioc: true,
            },
        ];
        apply_index(
            &mut out,
            &packages,
            None,
            "ubuntu-22.04",
            &crate::sysreqs_overrides::Overrides::default(),
        );
        assert_eq!(out.local_unresolved, 0);
        assert_eq!(out.local_resolved, 0);
    }

    #[test]
    fn batched_index_is_keyed_by_package_name() {
        // Shape of `?all=true&distribution=ubuntu&release=22.04`, which
        // returns every package that declares sysreqs for that distro
        // (~1125 entries, ~150 KB) in a single response.
        let body = r#"{"requirements":[
            {"name":"ABC.RAP","requirements":{"packages":["make"]}},
            {"name":"curl","requirements":{"packages":["libcurl4-openssl-dev","libssl-dev"]}}
        ]}"#;
        let index = parse_sysreqs_index(body).unwrap();
        assert_eq!(index.len(), 2);
        let curl: Vec<&str> = index["curl"]
            .packages
            .iter()
            .map(|r| r.package.as_str())
            .collect();
        assert_eq!(curl, vec!["libcurl4-openssl-dev", "libssl-dev"]);
    }

    #[test]
    fn packages_absent_from_the_index_have_no_sysreqs() {
        // The API only lists packages that declare sysreqs, so absence is
        // "needs nothing", not an error.
        let body =
            r#"{"requirements":[{"name":"curl","requirements":{"packages":["libssl-dev"]}}]}"#;
        let index = parse_sysreqs_index(body).unwrap();
        assert!(!index.contains_key("jsonlite"));
    }

    #[test]
    fn empty_package_names_are_skipped() {
        let body =
            r#"{"requirements":[{"name":"x","requirements":{"packages":["","libssl-dev"]}}]}"#;
        let index = parse_sysreqs_index(body).unwrap();
        let x: Vec<&str> = index["x"]
            .packages
            .iter()
            .map(|r| r.package.as_str())
            .collect();
        assert_eq!(x, vec!["libssl-dev"]);
    }

    #[test]
    fn batched_index_carries_setup_commands() {
        // Shape returned by the API for `sf` on rockylinux 9.
        let body = r#"{"requirements":[
            {"name":"sf","requirements":{
                "packages":["gdal3.4-devel"],
                "pre_install":[{"command":"dnf install -y epel-release"}]
            }},
            {"name":"rJava","requirements":{
                "packages":["default-jdk"],
                "post_install":[{"command":"R CMD javareconf"}]
            }}
        ]}"#;
        let index = parse_sysreqs_index(body).unwrap();
        assert_eq!(index["sf"].pre_install, vec!["dnf install -y epel-release"]);
        assert_eq!(index["rJava"].post_install, vec!["R CMD javareconf"]);
        assert!(index["sf"].post_install.is_empty());
    }

    #[test]
    fn api_setup_commands_are_collected_only_when_something_is_missing() {
        // Mirrors the local-path rule: an index entry with pre_install
        // commands must not leak them into `out.pre_install` unless
        // `filter_missing` actually reports something missing for that
        // package — otherwise every sync on a covered distro would
        // re-enable EPEL regardless of what's already installed.
        let mut index = HashMap::new();
        index.insert(
            "sf".to_string(),
            SysReqIndexEntry {
                packages: vec![],
                pre_install: vec!["dnf install -y epel-release".to_string()],
                post_install: vec![],
            },
        );
        let mut out = SysReqsCheck::default();
        let packages = vec![PackageSysReqQuery {
            name: "sf".to_string(),
            system_requirements: None,
            bioc: false,
        }];
        apply_index(
            &mut out,
            &packages,
            Some(&index),
            "rockylinux-9",
            &crate::sysreqs_overrides::Overrides::default(),
        );
        assert!(
            out.pre_install.is_empty(),
            "sf has no packages, so nothing can be missing, so no setup command should be collected"
        );
    }

    #[test]
    fn api_setup_commands_are_deduplicated_across_packages() {
        // The real rockylinux-9 shape: every geospatial package's index entry
        // repeats `dnf install -y epel-release`. `apply_index` merges the
        // entries of all packages in one sync, so without its `contains`
        // guard the user would be shown — and asked to consent to — the same
        // root command once per package, and uvr would run it N times.
        //
        // Both packages must genuinely be missing something, since setup
        // commands are only collected when `filter_missing` reports a gap.
        if which::which("dpkg").is_err()
            && which::which("rpm").is_err()
            && which::which("apk").is_err()
        {
            // Without dpkg/rpm/apk (macOS/Windows dev boxes) `filter_missing`
            // reports nothing missing, so the collection path under test
            // never runs and the assertions below would be vacuous.
            return;
        }
        let entry = |pkg: &str| SysReqIndexEntry {
            packages: vec![SysReq {
                package: pkg.to_string(),
            }],
            pre_install: vec!["dnf install -y epel-release".to_string()],
            post_install: vec!["R CMD javareconf".to_string()],
        };
        let mut index = HashMap::new();
        index.insert(
            "sf".to_string(),
            entry("uvr-test-absent-gdal-devel-4e1d9f2a"),
        );
        index.insert(
            "terra".to_string(),
            entry("uvr-test-absent-geos-devel-4e1d9f2a"),
        );
        let mut out = SysReqsCheck::default();
        let packages = vec![
            PackageSysReqQuery {
                name: "sf".to_string(),
                system_requirements: None,
                bioc: false,
            },
            PackageSysReqQuery {
                name: "terra".to_string(),
                system_requirements: None,
                bioc: false,
            },
        ];
        apply_index(
            &mut out,
            &packages,
            Some(&index),
            "rockylinux-9",
            &crate::sysreqs_overrides::Overrides::default(),
        );
        assert_eq!(
            out.missing.len(),
            2,
            "precondition: both packages must report a missing system package, \
             otherwise no setup command is collected at all"
        );
        assert_eq!(
            out.pre_install,
            vec![SetupCommand::new(
                "dnf install -y epel-release",
                CommandSource::PositApi
            )],
            "the shared pre_install command must appear exactly once"
        );
        assert_eq!(
            out.post_install,
            vec![SetupCommand::new(
                "R CMD javareconf",
                CommandSource::PositApi
            )],
            "the shared post_install command must appear exactly once"
        );
    }

    #[test]
    fn a_command_carried_by_both_catalogs_is_labelled_as_such() {
        // The provenance tag has to survive dedup, or the label is worse
        // than none: the two catalogs are two views of the same upstream
        // rules and usually agree, so keeping only whichever source was
        // seen first would tell most users "vendored" about commands the
        // API also sent — reassurance that is not true of the second half.
        //
        // Reached the way a real sync reaches it: `apply_index` sends a
        // Bioc package to the vendored rules (#202) and a CRAN one to the
        // index, so a mixed sync collects from both catalogs at once.
        if which::which("dpkg").is_err()
            && which::which("rpm").is_err()
            && which::which("apk").is_err()
        {
            // No package manager: `filter_missing` reports nothing missing,
            // so no setup command is collected and this would pass vacuously.
            return;
        }
        let mut index = HashMap::new();
        index.insert(
            "sf".to_string(),
            SysReqIndexEntry {
                packages: vec![SysReq {
                    package: "uvr-test-absent-gdal-devel-7c3b1e50".to_string(),
                }],
                // The command the rockylinux-9 GDAL rule also carries.
                pre_install: vec!["dnf install -y dnf-plugins-core".to_string()],
                post_install: vec![],
            },
        );
        let mut out = SysReqsCheck::default();
        let packages = vec![
            PackageSysReqQuery {
                name: "sf".to_string(),
                system_requirements: None,
                bioc: false,
            },
            PackageSysReqQuery {
                name: "SomeBiocPkg".to_string(),
                system_requirements: Some("GDAL (>= 2.0.1)".to_string()),
                bioc: true,
            },
        ];
        apply_index(
            &mut out,
            &packages,
            Some(&index),
            "rockylinux-9",
            &crate::sysreqs_overrides::Overrides::default(),
        );
        let shared = out
            .pre_install
            .iter()
            .find(|c| c.command == "dnf install -y dnf-plugins-core")
            .expect("both catalogs carry this command");
        assert_eq!(
            shared.source,
            CommandSource::Both,
            "a command both catalogs carry must not be attributed to only one"
        );
        assert_eq!(
            out.pre_install
                .iter()
                .filter(|c| c.command == "dnf install -y dnf-plugins-core")
                .count(),
            1,
            "merging provenance must not duplicate the command itself"
        );
        // The vendored rule's other command has no API counterpart here, so
        // it stays single-sourced — that asymmetry is the drift signal the
        // label exists to make visible.
        assert_eq!(
            out.pre_install
                .iter()
                .find(|c| c.command == "dnf config-manager --set-enabled crb")
                .map(|c| c.source),
            Some(CommandSource::Vendored)
        );
    }

    #[test]
    fn the_riskiest_vendored_commands_are_annotated() {
        // @gdevenyi's point on #221: provenance alone points at the wrong
        // axis. Every command below is *vendored* — a human reviewed the
        // rule, which says nothing about what the rule does at runtime — so
        // labelling them only "from uvr's vendored rules" would read as
        // reassurance about the four things most worth seeing before
        // approving root execution. All four are live in the snapshot on
        // main today; this PR is what starts running them.
        let vendored = |cmd: &str| SetupCommand::new(cmd, CommandSource::Vendored);

        // rust.json: fetches a script over the network and pipes it to a
        // root shell.
        let effects = vendored(
            "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- --no-modify-path -y",
        )
        .effects();
        assert!(
            effects.contains(&CommandEffect::RemoteScript),
            "{effects:?}"
        );

        // chrome.json: downloads a vendor package, then installs the file.
        assert!(
            vendored(
                "[ $(which google-chrome) ] || curl -fsSL -o /tmp/google-chrome.deb https://dl.google.com/linux/direct/google-chrome-stable_current_amd64.deb"
            )
            .effects()
            .contains(&CommandEffect::RemotePackage)
        );

        // libavfilter.json: installs with signature checking off, from a URL.
        let effects = vendored(
            "dnf install -y --nogpgcheck https://mirrors.rpmfusion.org/free/el/rpmfusion-free-release-$(rpm -E %rhel).noarch.rpm",
        )
        .effects();
        assert!(effects.contains(&CommandEffect::NoGpgCheck), "{effects:?}");
        assert!(
            effects.contains(&CommandEffect::RemotePackage),
            "both notes apply and both are worth printing: {effects:?}"
        );

        // gdal.json and friends: changes what this machine trusts from here
        // on, not just for this install.
        assert!(vendored("add-apt-repository -y ppa:ubuntugis/ppa")
            .effects()
            .contains(&CommandEffect::AddsRepository));
        // Enabling EPEL arrives as a `*-release` package install; calling
        // that a plain package install would understate what it does.
        assert!(vendored("dnf install -y epel-release")
            .effects()
            .contains(&CommandEffect::AddsRepository));
        assert!(vendored("dnf config-manager --set-enabled crb")
            .effects()
            .contains(&CommandEffect::AddsRepository));
    }

    #[test]
    fn an_ordinary_command_gets_no_note() {
        // The notes must stay a signal. If `R CMD javareconf` or a plain
        // index refresh picked one up, the annotated lines would stop
        // standing out — and the block's closing line is what covers the
        // other direction, that an unannotated command is one uvr matched
        // no pattern in rather than one it vetted.
        for cmd in [
            "R CMD javareconf",
            "apt-get update",
            "apt-get install -y software-properties-common",
            "yum install -y which",
        ] {
            assert!(
                SetupCommand::new(cmd, CommandSource::Vendored)
                    .effects()
                    .is_empty(),
                "{cmd} should not be annotated"
            );
        }
    }

    #[test]
    fn every_vendored_setup_command_is_classifiable_without_panicking() {
        // Blanket sweep over the whole snapshot: `effects` is substring
        // matching over shell strings, and the point of running it across
        // every rule the table carries is to catch the day a snapshot bump
        // introduces a command shape that trips it. Also pins the
        // over-reporting bias — any command touching a URL must say
        // *something*, since a network fetch as root is never a detail to
        // leave to the user to spot in the shell string.
        for rule in sysreqs_rules::RULES {
            for dep in rule.dependencies.iter() {
                for cmd in dep.pre_install.iter().chain(dep.post_install.iter()) {
                    let effects = SetupCommand::new(*cmd, CommandSource::Vendored).effects();
                    if cmd.contains("http://") || cmd.contains("https://") {
                        assert!(
                            !effects.is_empty(),
                            "a command that reaches the network as root must carry a note: {cmd}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn malformed_index_body_is_an_error_not_an_empty_map() {
        // A malformed or truncated 200 response must not be silently treated
        // as "no package on this distro needs anything" — that would be
        // indistinguishable from a genuinely empty, well-formed index. This
        // is what routes `fetch_sysreqs_index` to `LookupFailed` instead of
        // `Supported(HashMap::new())` on a broken body.
        assert!(parse_sysreqs_index("{not json").is_err());
    }
}
