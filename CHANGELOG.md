# Changelog

User-facing notes, latest first. For per-commit detail see `git log` or the
release page on GitHub. Issue numbers reference https://github.com/nbafrank/uvr/issues/.

## Unreleased

Pure tracking section — fixes and small features land here between tags.

- **`uvr lock` finds a Bioconductor package that a CRAN dependency imports.**
  Before, the Bioconductor index loaded only when `uvr.toml` marked a
  dependency `bioc = true`, so a CRAN package such as ClassComparison, which
  imports Biobase, failed the lock with "Package not found". uvr now loads
  the index when a package is missing from CRAN and resolves it from there,
  and `uvr sync --frozen` accepts the resulting lockfile. `uvr add` writes
  `bioc = true` for a package it locks from Bioconductor.

- **`uvr lock` accepts a dependency constraint with a 4-component version.**
  A constraint such as `cluster (>= 2.1.8.2)` or `coda (>= 0.19-4.1)` was
  normalized twice, read as 2.1.8.4.2, and rejected every available version,
  so packages such as wilson and DynNom failed the lock. The constraint now
  keeps R's form until it is compared.

## v0.4.9 (2026-12-10)

Bioconductor packages install as binaries on Linux, from Posit Package
Manager's Bioconductor mirror. `uvr sysdeps` reports a project's system
dependencies without syncing, and `uvr sync --install-system-deps` now also
covers packages already in the library and the project's own
`[project] system_requirements`. `uvr add ../mypkg` depends on a package you
develop next to the project, `uvr cache dir/size/prune` and `uvr r dir/find`
manage the cache and R installs, and Linux attaches cached packages with
hardlinks. The README is now a short overview; the full guide lives in
`docs/guide.md`.

Three reviews ran before this tag. They found that `Rscript` failed inside an
R that uvr installed, which also broke source builds whose configure script
calls it; that the execute-bit fix did not reach packages already in the
cache; that `uvr sysdeps` gave a clean result on distros Posit's API does not
serve; and that `uvr cache prune` could delete a user's own `.sha256` files.
All are fixed here.

Changes that may need action:
- **A `uvr.lock` written by v0.4.8's `uvr lock -P` with four-part versions**
  can hold a damaged version such as `1.18.6-4.4.1` (#342). Run `uvr lock`
  once to repair it.
- **Binary packages download once more on macOS and Linux** after upgrading,
  because the package cache key changed. `uvr cache clean` frees the old
  entries.
- **With `--install-system-deps`**, a sync with nothing to install now still
  checks, and may install, system libraries for packages already in the
  library.

- **`uvr sync --install-system-deps` also covers packages already in the
  library.** The check looked only at packages being installed, so a library
  shared between containers (or restored from a cache) kept its R packages
  while a fresh container lacked the system libraries they load, and e.g.
  units failed without libudunits2. With the flag (or
  `UVR_INSTALL_SYSREQS=1`), locked packages already installed and package
  cache hits are checked too, reading `SystemRequirements` from their
  installed DESCRIPTION, and only the missing libraries are installed.
  Without the flag nothing changes.
- **`[project] system_requirements` declares the project's own system
  libraries.** A package checkout synced to build or develop it got its
  dependencies' system libraries but never its own, so e.g. terra failed at
  configure without GDAL. The key takes the free-text format of a
  DESCRIPTION `SystemRequirements` field and is matched against the vendored
  rules by `uvr sync` and `uvr sysdeps`; with `--install-system-deps`, sync
  installs what is missing even when every package is already installed.
  `uvr init` imports it from DESCRIPTION, and a project without `uvr.toml`
  reads it from DESCRIPTION directly. It does not affect resolution, so a
  frozen lock stays valid when it changes.
- **Binary installs keep the execute bit on files that ship it** (#323).
  Extraction created every file with the default mode, so processx's
  `bin/px`, `bin/sock` and `bin/supervisor` landed `-rw-r--r--` and callr,
  chromote/webshot2 and pak failed with "Permission denied". The archive
  entry's execute bits are now applied (within the umask) for `.tgz` and
  `.zip` binaries; if a filesystem refuses the mode change, uvr warns instead
  of failing the install. Already-installed packages need a reinstall, e.g.
  `uvr sync --ignore-cache`.
- **`uvr add` works in a fresh clone.** `.uvr/` is gitignored, so a clone
  has no project library until `uvr sync` creates it, and `uvr add` (also
  `import` and `update`) installed without creating it first: a source build
  failed with "cannot cd to directory .uvr/library" and a binary install could
  not create its staging directory. The install step now creates the library,
  for every command that uses it.
- **Linux: `uvr r install` points the wrapper's first `R_HOME_DIR` at
  `lib/R`** (#271). The v0.4.7 rewrite used the install root, which is
  R_HOME on macOS but not on Linux, so Positron still failed to start a
  uvr-managed R there. Applies to new installs; refresh an existing version
  with `uvr r uninstall <ver> && uvr r install <ver>`. Thanks @SAY-5.
- **`UVR_USER_ENVIRON=1` restores the user's `~/.Renviron` inside `uvr run`
  and `uvr activate`** (#260). uvr blanks `R_ENVIRON_USER` so a `~/.Renviron`
  setting `R_LIBS_USER` cannot silently override the project library, but that
  defence is aimed at one variable and costs the whole file — API tokens,
  `GITHUB_PAT`, proxy settings, TZ and locale went with it, while
  `R CMD INSTALL` kept them. The opt-out is off by default and leaves the
  *site* Renviron blanked either way.
- **`UVR_USER_PROFILE=1` loads the user's `~/.Rprofile` in a uvr project,
  a headered `uvr run` script, and `R CMD INSTALL`** (#249, #261). R reads
  only one user profile and takes `./.Rprofile` first, so uvr's project block
  hid a personal profile in every project session, and the null-device
  `R_PROFILE_USER` hid it from scripts and installs. With the switch on,
  scripts and installs point `R_PROFILE_USER` at the user's own value or
  `~/.Rprofile` by explicit path, never at the project file. A relative
  `R_PROFILE_USER` is made absolute first, so it reaches the lazy-load and
  byte-compile sessions of an install too, which is where a libomp preload
  for #261 has to run. The project block sources `~/.Rprofile` before it
  adds the project library; `uvr sync` with the switch set adds those lines
  once, and a project nobody opted in for keeps its `.Rprofile`
  byte-identical. Off by default, and an environment variable rather than a
  `uvr.toml` key because the profile belongs to the user, not the project.
  Requested by @AliSajid; thanks @gdevenyi.
- **Linux attaches cached packages with per-file hardlinks instead of a
  directory symlink** (#248). `uvr cache clean` no longer leaves every
  existing project library pointing at deleted targets — a hardlinked file
  outlives the cache entry, so cleaning frees only what nothing else
  references. `.libPaths()`, `find.package()` and anything else walking the
  library now report packages as living in the project rather than in the
  cache. Dedup and attach speed are unchanged; a cache and project on
  different mounts fall back to a copy, as they already did on Windows.
  Existing symlinked libraries migrate one package at a time on their next
  sync, with no separate step.
- **`uvr cache dir`, `uvr cache size`, `uvr r dir` and `uvr r find
  [constraint]`** (#191). Small read-only commands, like `uv cache dir/size`
  and `uv python dir/find`, for scripts, CI, and debugging somebody else's
  setup. Each prints only the path or size on stdout, so `$(uvr r find)`
  works. `cache size` is the download cache plus the extracted packages. `r dir`
  honours `UVR_R_INSTALL_DIR`. `r find` prints the newest working R that
  satisfies the constraint. It ignores a `.r-version` pin here, so the
  printed R always satisfies the constraint. With no constraint it prints the R the project uses (pin, then the
  `uvr.toml` constraint, then the newest R). It exits non-zero when no
  installed R matches.
- **`uvr cache prune`** (#192). Reclaims cache space without the full
  re-download that `uvr cache clean` causes for every project. It removes
  only what no sync can use: partial downloads, `.sha256` sidecars whose
  tarball is gone, and staging directories left by an interrupted install
  or git fetch,
  plus extracted packages built for an R minor version that uvr cannot find
  on this machine. A download without an extract is kept. Leftovers changed
  less than an hour ago are kept and reported, because a sync that is still
  running has the same files. When uvr finds no R at all, it keeps every
  extract. `--dry-run` lists each entry and removes
  nothing; `--ci` (like `uv cache prune --ci`) also removes the raw download
  cache and keeps the extracted packages. The output gives the count and the
  bytes for each category.
- **Depend on a package you develop next to the project: `uvr add ../mypkg`**
  (#188). An argument that starts with `.` or `/` (or is an absolute path)
  is a local source directory; it is recorded as
  `mypkg = { path = "../mypkg" }`, keyed by the DESCRIPTION `Package:` name
  and relative to `uvr.toml` even when typed from a subdirectory. A bare
  `name` or `owner/repo` keeps its old meaning, even if a directory of that
  name exists. The lock records `source = "local:../mypkg"` with the
  DESCRIPTION version, and its `Imports`/`Depends`/`LinkingTo` (and
  `Remotes:`, as for a manifest git dependency) resolve like any other
  package's. Sync builds the directory with `R CMD INSTALL` on every run,
  so edits arrive without a version bump (a new version or a new import
  re-resolves the lock on the next `uvr lock` or `uvr sync`), and never puts it in the global
  package cache or swaps it for a same-named binary. A missing directory or
  one without a DESCRIPTION `Package:` fails with a clear error, and
  `uvr sync --frozen` warns that such a lockfile is not reproducible on
  other machines. `uvr export` writes renv's `Source: Local` record.
- **`uvr sysdeps` reports a project's system dependencies without syncing**
  (#256). The sysreqs machinery ran only inside `uvr sync`, so there was no
  way to ask what a project needs before installing it — the question a
  Dockerfile or a CI setup step actually has. Reads `uvr.lock` and exits
  non-zero when anything is missing, so CI can gate on it. `--all` lists
  every resolved dependency whether or not it is installed here, and exits 0:
  an image being built has none of it yet, so filtering against the current
  host is the wrong question. Linux-only, like the check it wraps.
- **Dependency security updates:** `quinn-udp` 0.5.16 (RUSTSEC-2026-0538),
  `url` 2.5.9 (RUSTSEC-2026-0592) and `rustix` 1.1.6 (RUSTSEC-2026-0486).
- **Distro suite maintenance:** refreshed the RHEL, Rocky, AlmaLinux and
  Oracle Linux 9.9 / 10.3 image versions, and made the code clean under
  Rust 1.100's clippy.
- **Source builds show that they are alive** (#272). Compiler lines from
  `R CMD INSTALL` come on stdout, and uvr read only stderr for progress, so a
  long build of a package such as stringi kept one static line for minutes. The
  install bar now shows each source file as it compiles and a running elapsed
  time. When the P3M index has packages but not the locked version, sync no longer
  says "No binary repo"; it says that the locked version has no binary and that
  the build can take many minutes. This makes the wait visible and does not
  shorten it.
- **README Rationale now notes `ir` and `rpx`** (#126). Each note uses the
  tool's own README and repository data. The last sentence of the `ir` note
  is a comparison with the "Standalone scripts" section of `uvr`'s README.
  The line after the list now names `renv`, `pak`, `rv` and `rig`, not "all
  of the above". The feature matrix does not change.
- **The extended `pak_lockfile` benchmark no longer installs Suggests**
  (#235). It created its lockfile with
  `dependencies = TRUE`, so its one-package jsonlite stage also installed the
  Suggests tree: 65 lockfile entries, not 1. The issue reported ~549s per run
  for that stage; one cold run in the bench image now takes 1.60s, which also
  includes the v0.4.7 mirror fix.
  `BENCH_EXTENDED=1 bash benchmarks/run-in-docker.sh` now reaches the stage;
  the wrapper did not pass the variable to the container.
- **Stop double-normalizing four-part versions already in `uvr.lock`** (#342).
  `locked_to_package_info`, frozen manifest validation (`--frozen` constraints
  and `[override-dependencies]`), and custom binary repository lookups all ran
  `normalize_version` on `LockedPackage::version` even though lockfiles already
  hold normalized semver strings (`1.18.6-4.1`). Each targeted `uvr lock -P` or
  `uvr update <pkg>` therefore inserted another `4.` (`1.18.6-4.4.1`) into
  untouched four-part packages, `--frozen` rejected four-part overrides/exact
  pins, and custom binary repositories missed four-part packages. All four
  paths now use `parse_locked_version`, which keeps already-normalized semver
  as-is and falls back to `normalize_version` only for unnormalized R versions.
- **Debian/Ubuntu sysreqs check recognises virtual `Provides:` packages**
  (#323). On Debian and Ubuntu (such as Ubuntu 24.04 where `libfreetype6-dev`
  is only a `Provides:` of `libfreetype-dev`), `uvr sync` and `uvr sysdeps`
  now query `dpkg-query` for installed packages and their `Provides:` fields
  (matching `rpm -q --whatprovides`) and ignore deinstalled/config-files
  entries, eliminating false missing-package warnings.
- **Four-part versions sort in R's order** (v0.4.8 known issue). uvr stores
  `1.0.8.3` as `1.0.8-4.3`, and semver puts that below `1.0.8`. Once old CRAN
  releases were loaded (lowest resolution, overrides, upper bounds), both were
  candidates, so `Rcpp >= 1.1.0` under `--resolution lowest-direct` locked
  1.1.0.8 instead of 1.1.0, and `> 1.1.0` skipped 1.1.0.8 and 1.1.1 and locked
  1.1.1-1.1. Loading history also dropped a `1.0.8` that sat below a current
  `1.0.8.3`. Versions now sort and match as R orders them
  (`1.0.8 < 1.0.8.3 < 1.0.9`), and a four-part floor such as `>= 1.6.9.27` no
  longer admits 1.6.9.
- **`uvr_deactivate` keeps a venv's `deactivate`** (v0.4.8 known issue). When
  a Python venv was activated after uvr, the venv defined its own
  `deactivate` over uvr's alias, and `uvr_deactivate` then removed it, leaving
  the venv active with no way to leave it. uvr now removes `deactivate` only
  while it is still uvr's (bash, zsh, fish and PowerShell check the function;
  in dash, a changed `VIRTUAL_ENV` shows that a venv took the name).
- **Bioconductor packages install as binaries on Linux.** `uvr sync` built
  every Bioconductor package from source on Linux, because bioconductor.org
  has no Linux binaries. Posit Package Manager's Bioconductor mirror does,
  for the same distros as its CRAN repo, so sync now asks it first. On Ubuntu
  24.04 with R 4.6, `S4Vectors` and its dependencies install as binaries with
  no compiler present. Packages that the mirror hasn't built, such as those
  of older Bioconductor releases, still build from source as before.
- **A spent GitHub rate limit says so.** GitHub answers a spent limit with
  HTTP 403, and uvr reported it as a refusal, advising a token "if the
  repository is private", even for public ones. Locking and syncing now
  report the rate limit, when it resets, and how to raise it: set
  `GITHUB_PAT`, such as with `export GITHUB_PAT=$(gh auth token)`.
- **A package whose installed DESCRIPTION isn't UTF-8 counts as installed**
  (#350). `uvr sync` read DESCRIPTION as UTF-8 to tell whether a locked
  package was already in the library, so a Latin-1 one failed the read and
  the package was reinstalled on every sync. It is now read with a lossy
  decode, like the rest of the DESCRIPTION parsing.
- **The README is short, and the full documentation lives in
  [`docs/guide.md`](docs/guide.md)** (#353).
- **`Rscript` works in an R that uvr installed.** `Rscript` is a compiled
  program that starts the R its build baked in, `/Library/Frameworks/R.framework`
  on macOS or `/opt/R/<version>` in Linux builds from before mid-2026, so in
  uvr's relocated copy it failed with "Rscript execution error: No such file
  or directory". Package configure scripts call it as `${R_HOME}/bin/Rscript`
  (Rhdf5lib and others that use biocmake), so their source builds failed too.
  `uvr sync`, `uvr run` and `uvr activate` now set `RHOME`, which `Rscript`
  reads first.
- **The execute-bit fix reaches packages already in the cache** (#323).
  Binary packages cached by v0.4.8 had lost their execute bits, and a cache
  hit keeps the modes it finds, so processx and callr failed with "Permission
  denied" again after upgrading. Binary cache entries are now versioned, so
  the next sync downloads those packages once more. `uvr cache clean` removes
  the old entries.
- **`uvr sysdeps` reads installed packages' `SystemRequirements`.** On distros
  that Posit's sysreqs API does not serve, such as Alpine, it checked only what
  the lockfile records, which is nothing for CRAN packages, and reported every
  dependency installed. It now reads the installed DESCRIPTION files as
  `uvr sync` does, and says how many packages it could not check.
- **`uvr cache prune` leaves `.sha256` files that are not uvr's.** It took
  any `*.sha256` file at the top of the download cache without a matching
  tarball for a leftover sidecar, so with `UVR_CACHE_DIR` pointing at a shared
  directory it deleted files such as `checksums.sha256`. Only files named the
  way uvr names its downloads, `<8 hex digits>-<file>`, are judged now.

## v0.4.8 (2026-10-22)

Scripts become self-contained: a `# /// script` header can pin versions,
Bioconductor and git packages, and the R version itself, which `uvr run`
installs when it is missing; `uvr add/remove --script` edit the header for
you. Resolution gets uv's controls: test your declared floors with
`--resolution lowest-direct`, reproduce an old analysis with
`--exclude-newer <date>`, force or bound a transitive dependency with
`[override-dependencies]` / `[constraint-dependencies]`, and move one
package with `uvr lock -P`. Also: an opt-in host pin for repository
credentials, `uvr sync` no longer deletes packages it did not install, and
security updates for rustls, webpki and zip.

Three adversarial reviews ran before this tag. They found that a cloned
`uvr.lock` could steer a cache path through its snapshot date, that a date
set with `--exclude-newer` was silently dropped by the next `uvr add`, and
that `uvr run` mixed install output into a script's stdout. All are fixed
here.

Changes that may need action:
- **`pkg = "==1.0.8"` now means exactly 1.0.8.** It used to match a
  four-part release such as 1.0.8.3. uvr now locks 1.0.8 itself (from the
  CRAN archive if needed), or fails if no repository has it.
- **Repository tokens:** set `UVR_REPO_HOST_<NAME>` to your repository's
  host, so a cloned `uvr.toml` that reuses the repository name cannot
  receive the token.
- **Shells activated with v0.4.7 or earlier:** start a new shell before
  activating again with v0.4.8.

Known issues, for v0.4.9: with old CRAN releases loaded (lowest modes,
overrides), a four-part version such as 1.0.8.3 sorts below 1.0.8; and
`uvr_deactivate` removes a Python venv's `deactivate` when the venv was
activated after uvr.

- **Pre-release review fixes.** `uvr run` writes uvr's own status lines
  (install summaries, package-name notes) to stderr, so a script's stdout
  holds only what the script prints. A script header in a file that starts
  with a UTF-8 BOM is read, and `uvr add --script` no longer adds a second
  header below it. Two git or URL header entries whose file names match
  (`.../main.tar.gz`) no longer fail as "requested twice". `uvr add --script`
  refuses `--resolution`, which it would ignore. In the default resolution
  mode, an unreachable crandb no longer hides the resolver's own error. A
  system package name that starts with `-` is never passed to dpkg/rpm/apk.

- **Security updates for dependencies.** rustls 0.23.46, rustls-webpki
  0.103.16, webpki-roots and webpki-root-certs 1.0.10 (distrusted emSign
  intermediates), quinn-proto 0.11.18, and zip 9. uvr extracts zip archives
  entry by entry with its own path checks, so the zip advisories (which
  concern `ZipArchive::extract`) did not reach it.

- **Override or constrain a dependency's version from `uvr.toml`** (#195).
  `[override-dependencies]` sets a package to an exact version and ignores
  what other packages (and `[dependencies]`) require of it; `uvr lock -v`
  shows each requirement that an override ignores. `[constraint-dependencies]`
  adds a version range that a package must satisfy if something pulls it in,
  without adding it to the project. An override can select an archived CRAN
  release. An exact version requirement (`== 1.0.8`) no longer matches a
  four-part release such as 1.0.8.3.

- **Resolve CRAN as of a date, to reproduce an old analysis** (#194).
  `uvr lock --exclude-newer 2024-01-01`, or `[resolution] exclude-newer` in
  `uvr.toml`, resolves CRAN packages from the Posit Package Manager snapshot
  for that day. `uvr.lock` records the date as `resolved_as_of`, and
  `uvr sync` installs the P3M binaries from the same snapshot. A date given
  only on the command line stays in the lock: later `uvr add`, `uvr remove`,
  `uvr lock -P` and `uvr update <pkg>` resolve at the same date until
  `uvr.toml` names one or `uvr lock --upgrade` moves to today's CRAN. Bioconductor,
  custom repositories, and git dependencies have no dated snapshot: uvr warns
  once and resolves them from their current state. Without the option,
  resolution is unchanged.

- **Resolve to the lowest allowed versions, so declared floors get tested**
  (#193). `uvr lock`, `uvr add`, and `uvr update` accept
  `--resolution {highest,lowest,lowest-direct}`, and `uvr.toml` accepts
  `[resolution] strategy`. `lowest` picks the oldest release that every
  constraint allows, for all packages, as uv does. `lowest-direct` lowers
  only the project's own dependencies. CRAN's index lists only current
  releases, so uvr reads older releases from crandb (METACRAN), caches them,
  and locks their CRAN Archive URL. A release that needs a package that has
  left CRAN is skipped. The default (`highest`) is unchanged.

- **`uvr lock --upgrade-package <pkg>` (`-P`) upgrades one package in
  `uvr.lock` and nothing else** (#196). It is the lock-only form of
  `uvr update <pkg>` and uses the same resolution: every other package is
  held at its locked version, and a conflict with a held-back package is an
  error that leaves `uvr.lock` unchanged. It installs nothing, so you can
  review a single bump before `uvr sync`. A second run with nothing newer
  does not write the file and says so. The flag is repeatable and cannot be
  combined with `--upgrade`.

- **`uvr add --script` and `uvr remove --script` edit a script's inline
  header** (#184), like `uv add --script`. `uvr add <pkg…> --script s.R`
  creates the `# /// script` block when there is none (after a shebang line),
  replaces the spec of a package already listed, and writes new entries in
  the header's own spellings (`ggplot2>=3.4`, `DESeq2 (bioc)`,
  `owner/repo@ref`), so `uvr run` reads back exactly what was added. A sorted
  list stays sorted and a hand-ordered one is appended to, so each edit is a
  one-line diff. `uvr remove <pkg…> --script s.R` drops entries and deletes
  the block once nothing is left in it. Only the `dependencies` lines change:
  other keys, comments, CRLF line endings, the file's mode and the rest of the
  script stay as they were. Neither command touches `uvr.toml` or `uvr.lock`
  or installs anything; the next `uvr run` builds the environment.

- **A script header can pin R, and uvr installs it if needed** (#183).
  `# r = "~4.4"` in a `# /// script` header selects the newest installed R
  that satisfies the constraint (the `uvr.toml` `r_version` grammar). If no
  installed R does, `uvr run` installs the newest matching R published for
  the platform, with the same backend and progress lines as `uvr r install`,
  and then runs the script. `UVR_R_DOWNLOADS=never` (default `auto`) turns
  the download off; the error then names the constraint. `--r-version` still
  wins over the header and never downloads. An invalid `r` value is now a
  header error. uvr's log lines (`INFO`/`WARN`) now go to stderr, so they no
  longer mix into a script's stdout or into `uvr activate --emit` output.

- **Script headers take the full `uvr add` spec vocabulary** (#182). A
  `# /// script` entry can now carry a version constraint (`"ggplot2>=3.4"`
  or `"ggplot2@>=3.4"`), a Bioconductor marker (`"DESeq2 (bioc)"`), or a git
  source (`"user/repo@ref"`, `forgejo::…`, `gitlab::…`), so a shared script
  pins what it needs. The ephemeral environment is keyed on the full specs,
  so headers differing only by version get separate environments, while
  plain names keep their existing cache keys and no environment is rebuilt.
  One parser now serves both, so `uvr add` accepts the `pkg>=1.0` and
  `pkg (bioc)` spellings too and rejects a malformed version constraint
  before it touches `uvr.toml`.

- **`UVR_REPO_HOST_<NAME>` binds a repository's credentials to its host.**
  `UVR_REPO_TOKEN_<NAME>` and `UVR_REPO_USER/PASSWORD_<NAME>` are keyed by the
  `[[sources]]` name, which a cloned `uvr.toml` chooses, so a project could
  name your repository and point it at its own URL. With
  `UVR_REPO_HOST_INTERNAL_PPM=ppm.corp.example` set, the variables go only to
  that host (and port, if given); any other URL gets a warning and falls
  through to `~/.netrc`. Without the pin nothing changes.

- **`--unattended` no longer leaves `.uvr/` untracked.** `.uvr/` now holds a
  `.gitignore` with `*`, so the library uvr creates stays out of `git status`
  without editing the project's own `.gitignore`. `uvr activate` under
  `--unattended` no longer writes the activation shims (and their
  `.gitignore` entry); it prints `eval "$(uvr activate --emit sh)"` instead.

- **`uvr add pkg` keeps an existing constraint.** Adding a package that
  `uvr.toml` already lists, without a version, used to reset its constraint
  to `*`. It now stays as written (with its comment), unless the add switches
  the source (`--bioc`, a git spec, a URL). `uvr add --dev` for a runtime
  dependency no longer lists it in both sections, and `uvr add` without
  `--dev` moves a dev dependency to `[dependencies]`.

- **`uvr scan` ignores `box::use(...)` inside strings**, and a `#` inside a
  string no longer hides a `box::use` later on the same line.

- **The OpenMP site profiles are replaced atomically**, so an R session
  started by a concurrent `uvr run` never reads a half-written profile, and
  a rewritten `Rprofile.site` keeps its file mode.

- **`uvr lock` gets the base packages from the active R** (#169). The resolver
  adds the names that `installed.packages(priority = "base")` gives to its
  hardcoded list. Thus a base package that a new R release adds is not sent
  to CRAN, where it fails with `PackageNotFound`. This costs one more R
  start-up per lock, and only when lock finds R. Without R, the hardcoded list
  (the R 4.6 set) applies as before.

- **Failures that uvr used to drop silently are now reported** (#168).
  `uvr cache clean` said "Cache is already empty" when it could not remove
  anything (a permission error, for example), and it counted the package
  cache as cleared without checking; it now counts only what it removed,
  warns for each entry it could not remove, and exits non-zero when nothing
  could be removed. If `uvr upgrade` cannot install the new binary and then
  cannot put the old one back, the error now gives the path of the backup
  and where to move it, instead of leaving no `uvr` and no explanation.
  Failed cleanup of a broken R install, a failed registry cache-meta write,
  a missing working directory during `.r-version` lookup, and an unusable
  `Remotes:` entry (now with the name of the package that declares it) are
  logged as warnings.

- **A source build that fails because the compiler rejects R's `-std=` flag
  now says why** (#231). R's `etc/Makeconf` records the compiler flags of the
  host that built it, and R 4.5.1's musl build asks for `-std=gnu23`, which
  gcc 13 (Alpine 3.20) does not know. R installed fine, then every package
  with C code failed with only gcc's `unrecognized command-line option
  '-std=gnu23'`. uvr now adds a hint that names the flag, says this R was
  built for a newer compiler than the host has (gcc >= 14 or clang >= 18 for
  C23), and suggests a newer compiler or an R build that matches the host.
  The root cause is upstream in rstudio/r-builds.

- **A source tarball served from a binary URL is now built from source
  instead of failing the install** (#225). P3M's Linux repos serve source
  and binary from the same URL, and fall back to source for any package
  version not yet built for that repo, even though the index lists it. uvr
  trusted the index and sent the source tarball down the binary path, so
  `uvr add xml2` failed with "not a built binary package" on repos that had
  not built xml2 1.6.0 yet (openSUSE 15.6 and Debian 12 when reported)
  until a manual `uvr sync --no-binary`. uvr now reads the tarball's
  `DESCRIPTION` first: no `Built:` field means source, so the package goes
  through `R CMD INSTALL`, with the usual system-dependency check.
  Binary-URL archives that do carry a `Built:` field still take the binary
  path.

- **`uvr sync` no longer deletes packages it did not install** (#255). Sync
  removed every package in `.uvr/library/` that was not in `uvr.lock`. The
  library is on `R_LIBS_USER` in an activated shell, so a package installed
  there with `install.packages()`, or by a tool such as carrier, disappeared
  on the next sync. uvr now writes a marker file,
  `Meta/uvr-installed`, into each package it installs, whether it comes
  from a binary, from `R CMD INSTALL`, or from the package cache. Sync
  removes only unlocked packages that have the marker. It keeps the other
  unlocked packages and lists them in one line. `uvr sync --prune-all`
  restores the old behaviour. Existing libraries need no separate
  migration step: each sync marks the installed packages that `uvr.lock`
  lists, so after one sync with this version, `uvr remove` followed by
  `uvr sync` cleans up as before. A package removed from the lockfile
  before that first sync has no marker, so sync keeps it and lists it. A
  package that you reinstall with R also loses the marker, because R
  replaces the whole package directory.

- **Activating a uvr project no longer breaks a Python virtual environment's
  `deactivate`** (#303). A shell has one function namespace, so uvr's
  `deactivate` replaced the venv's, and removing uvr's on the way out left the
  shell with no `deactivate` at all and the venv still active. The work now
  lives in `uvr_deactivate`, which every activation defines. `deactivate` is
  an alias for it, created only when no other tool owns that name; when one
  does, uvr says which name to use instead. Re-sourcing the shim also unwinds
  through `uvr_deactivate`, so it can never tear down a venv. Reported by
  @davidorme.

- **`uvr add` accepts `owner/repo/subdir[@ref]` and `owner/repo:subdir[@ref]`**
  (#312). These are the GitHub package-directory forms of DESCRIPTION
  `Remotes:`. They give the same dependency as `owner/repo[@ref]#subdirectory=subdir`.

## v0.4.7 (2026-10-08)

Private and non-CRAN code becomes a first-class dependency: packages from
authenticated repositories, from any git host, and from a tarball URL, with
one credential resolver (environment variables, then `~/.netrc`) behind all
of them. Lockfiles get stricter in the useful direction: `uvr sync --frozen`
no longer breaks when CRAN publishes something new, git dependencies install
from their locked commit, and `uvr add`/`uvr remove` stop rewriting your
`uvr.toml`. IDE setup is now opt-in, with an explicit unattended mode for CI.

Three adversarial reviews ran before this tag. They found that a git host's
token could reach a lookalike host (and that the all-hosts GitLab/Forgejo
tokens went to any host a project named), that re-locking could silently
accept a changed URL tarball, and that `--frozen` rejected inline git refs.
All are fixed here.

Two changes may need action:
- **Self-hosted GitLab/Forgejo:** use the per-host token variable. The
  all-hosts `UVR_GITLAB_TOKEN` / `UVR_FORGEJO_TOKEN` now go only to
  `gitlab.com` / `codeberg.org`, and a `-` in a host name is now `__` in the
  variable name. uvr warns and prints the variable to set.
- **`r_version = "4.5"` (no operator) now pins R 4.5.x**, as `.r-version`
  and `uvr r use` always did. Write `">=4.5"` for a floor.

- Verify installed and cached generic Git package provenance before reuse, including same-version content or origin changes. Frozen sync validates manifest inputs locally and restores the locked commit without following remote branch changes.

- **A bare `r_version` pins R** (#320). `r_version = "4.5.3"` in `uvr.toml`
  used to be read as the semver caret `^4.5.3`, so `uvr run` picked the
  newest R (4.6.0) and then warned that it didn't match the pin, telling you
  to install a version that was already installed. A bare version now
  means what it means in `.r-version` and `uvr r use`: `"4.5.3"` is exactly
  R 4.5.3, and `"4.5"` is the newest installed 4.5.x. Write `">=4.5"` or
  `"^4.5"` for a range. `uvr run --r-version 4.5.3` follows the same rule,
  and so does the `--frozen` check of the locked R. `uvr import` now writes
  the R from `renv.lock` as a floor (`">=4.2.1"`), because renv records the
  R a lock was made with, not one the project requires.

- **Pre-release review fixes.**
  - `uvr lock` without `--upgrade`, and `uvr add` of another package, now
    refuse a URL tarball whose file changed since `uvr.lock` was written,
    instead of quietly recording the new checksum. Only `uvr lock --upgrade`
    accepts it.
  - `uvr sync --frozen` accepts `git = "git::<url>@<ref>"` written inline. It
    used to reject every such lock as not matching its Git dependency.
  - A `url =` dependency with a `user:password@` part is rejected, because
    the secret would be written into `uvr.toml` and `uvr.lock`.
  - A `[[sources]]` credential is no longer sent over plain `http://`, except
    to `localhost`; uvr warns instead.
  - `UVR_GITLAB_TOKEN*` and `UVR_FORGEJO_TOKEN*` are kept out of
    `R CMD INSTALL`, like the other uvr credentials.
  - **Breaking, for self-hosted GitLab and Forgejo.** A git host's token can
    no longer reach a different host. A `-` in a host name is now `__` in
    its token variable (`my-gitlab.example` → `UVR_GITLAB_TOKEN_MY__GITLAB_EXAMPLE`).
    Before, `-` and `.` were both `_`, so a project that named
    `git-corp.com` received the token set for `git.corp.com`. The all-hosts
    `UVR_GITLAB_TOKEN` and `UVR_FORGEJO_TOKEN` now go only to `gitlab.com`
    and `codeberg.org`; before, they went to any host a dependency named. A
    variable under its old name, or an all-hosts token that a host no
    longer gets, produces a warning with the variable to set instead.
  - The first `uvr add` in a project writes a standard `[dependencies]`
    table, not an inline `dependencies = { … }` above `[project]`.
  - A CRLF `uvr.toml` stays CRLF when `uvr add` or `uvr remove` edits it.

- **Positron settings name the project's R** (#321). `uvr init`, `sync` and
  `import` now bind `.vscode/settings.json` to the R that `uvr run` resolves
  (the `.r-version` pin, then the `uvr.toml` `r_version`) instead of the
  newest installed R. If no installed R satisfies the project, the settings
  are left alone with a hint, rather than pointing at a different R. The
  managed-R check also honours `UVR_R_INSTALL_DIR` now.

- **IDE config is now opt-in; CI mode is explicit** (#176, #206).
  `uvr init`/`sync`/`import` no longer assume an RStudio/Positron workflow:
  `.vscode/settings.json` and IDE-oriented hints are only produced when
  Positron is detected (`POSITRON=1`) or forced with `--ide=positron` (now
  scoped to `init`/`sync`/`import`).
  `--no-ide` suppresses them, `--no-companion` (`UVR_NO_COMPANION=1`) skips
  the injected companion R package, and `--unattended` (`UVR_UNATTENDED=1`)
  disables all of the above *and* every working-tree write (`.Rprofile`,
  `.gitignore`, activation shims) so a checked-out repository stays
  byte-identical. `uvr sync --frozen` runs its staleness check before writing
  any scaffolding, so a stale lockfile fails without dirtying the checkout.
  `uvr init --bare` is the persistent form for interactive
  use: `uvr.toml`, `.uvr/library/`, and a protective `.gitignore`, persisted
  in `[project] bare = true`.

- **`uvr scan` now detects `box::use()` imports.** Package declarations
  (`box::use(dplyr[filter])`, `box::use(gg = ggplot2)`) are discovered;
  local module paths (`box::use(./mod)`, `box::use(prefix/mod)`) are
  ignored.

- **Packages from any git host** (#190). A dependency can now name a git
  repository by its clone URL: `uvr add git::https://git.example.com/team/pkg.git@v1.0`,
  or `pkg = { git = "git::<url>", rev = "v1.0" }` in `uvr.toml`. This covers
  Bitbucket, a self-hosted GitLab or Gitea, and company git servers. uvr runs
  `git` to find and fetch the commit, locks it (`source = "git:<url>"`,
  `checksum = "git:<sha>"`), installs it from source, and keeps it in the
  download cache. `https://`, `ssh://` and `user@host:path` URLs work;
  `http://` and `file://` work with a warning. A private https repository
  takes `UVR_GIT_TOKEN_<HOST>` (with an optional `UVR_GIT_USER_<HOST>`) or a
  `~/.netrc` entry; without one, git uses its own credential helpers or ssh
  keys. `uvr doctor` now shows whether git is installed, and `uvr export`
  writes these packages as renv `git` remotes.

- **One credential path for GitHub, GitLab and Forgejo** (#187). The three
  git hosts now get their tokens from the same resolver as `[[sources]]`
  repositories, with the same variables and order as before. Private GitHub
  dependencies now install: uvr also sends the token with the tarball
  download, not only at lock time. A git host's token now goes only to URLs
  on that host. Before, `uvr sync` could send a GitLab or Forgejo token to a
  P3M or custom-source binary URL for a package with the same name. If a
  host refuses a `~/.netrc` password, uvr shows a warning and continues
  without credentials, so an old entry does not break public repositories.

- **Credentials from `~/.netrc`** (#186). If no `UVR_REPO_*` variable is set
  for a `[[sources]]` repository, uvr uses the `~/.netrc` entry for its host
  (HTTP basic auth). GitHub, GitLab and Forgejo dependencies also use the
  entry's password as their access token when their token variables are
  not set. An environment credential always has precedence. `NETRC` gives a
  different file. On Unix, uvr shows a warning and ignores a netrc file
  that other users can access. uvr never uses a `default` entry. The
  `401`/`403` message now also names the netrc entry to add.

- **Install from authenticated repositories** (#185). A `[[sources]]`
  repository (a private Posit Package Manager, an internal mirror) can now
  require credentials. uvr reads them from the environment, keyed by the
  source name: `UVR_REPO_TOKEN_<NAME>` for a bearer token, or
  `UVR_REPO_USER_<NAME>` and `UVR_REPO_PASSWORD_<NAME>` for HTTP basic auth,
  so `uvr.toml` never holds a secret. uvr sends the credential with the index
  request and with each package download, but only to URLs under that
  repository. A `401`/`403` names the repository and the variables to set.
  Credentials never show in output, `-v` included, and `user:pass@` URLs are
  redacted. `uvr add --source` now refuses a URL that has credentials in it.
- Verify installed and cached URL tarball package provenance before reuse, including same-version content or origin changes. Downloads are verified against the locked checksum; frozen sync checks the declared URL locally.

- **Depend on a source tarball by URL** (#189). `uvr add
  https://…/pkg_1.2.0.tar.gz` records `pkg = { url = "…" }` in `uvr.toml`;
  the lockfile pins the URL and a `sha256` checksum (`source = "url"`), and
  `uvr sync` installs that exact file from source, never a same-named binary.
  If the file changes, sync fails with both checksums and asks you to run
  `uvr lock --upgrade`. A URL that is not an R source package (a web page, a built
  binary, a tarball without one top-level package directory) is rejected
  when you add or lock it. `uvr export` writes these as renv `URL` remotes.

- **Frozen sync checks the manifest locally** (#305). New lockfiles record a
  fingerprint of resolution inputs, so upstream releases cannot make an
  unchanged lock fail in CI. Graph completeness and development flags are also
  checked. Older CRAN/Bioconductor locks get a local dependency check; older
  Git/custom-repository locks need a one-time `uvr lock` migration. Plain
  `uvr lock` reuses the entire resolution when its inputs match; changed inputs
  trigger a fresh resolution. Use `--upgrade` to refresh unchanged inputs.
- **Add and remove preserve comments and other tools' manifest metadata**
  (#306), including `[project] version` and `[tool.*]` tables.
- **Git packages stay tied to their pinned source** (#300). Sync no longer
  substitutes a same-name registry binary for a GitHub, GitLab, or Forgejo
  dependency, and it checks installed and cached packages against the commit.
- **Distro suite maintenance:** refreshed the Alpine 3.21/3.22 image versions.


- **macOS: the OpenMP shim now reaches CRAN's own R, not just uvr-managed
  installs** (#261). uvr skipped the shim for a system R on the assumption
  that CRAN's framework build links `libomp` itself. It does not: `libR.dylib`
  carries no `libomp` load command and `SHLIB_OPENMP_CFLAGS` is empty, so
  P3M binaries built with `-fopenmp` that don't link the runtime by absolute
  path (mgcv 1.9-4 among them, hence anything depending on it) failed with
  `symbol not found in flat namespace '___kmpc_barrier'`, and the
  unconditional `R_PROFILE_USER=/dev/null` at install time removed the
  `.Rprofile` workaround too. Rather than editing an R it does not own, uvr
  now writes its site profile to `~/.uvr/etc/Rprofile.site` and points
  `R_PROFILE` at it per invocation, for `uvr run`, `uvr activate` (restored
  on `deactivate`), and `R CMD INSTALL`'s child sessions. The profile first
  sources the site profile it displaces (`$R_HOME/etc/Rprofile.site`, or a
  user's own `R_PROFILE`, carried in `UVR_SITE_PROFILE_ORIG`), so nothing is
  shadowed. Verified against a shim-less R: P3M's mgcv 1.9-4 fails before and
  loads after, with the chained profile's options still visible. `R --vanilla`
  remains the documented gap. Reported with a full `otool` diagnosis by
  @remlapmot, with @gdevenyi confirming the install-time half from the code.

- **`uvr r install` rewrites the stale build-time `R_HOME_DIR` in the
  `bin/R` wrapper to the installation's real path** (#271). The portable
  builds leave the build machine's path (a `/Library/Frameworks/...`
  framework directory on macOS) on the wrapper's first assignment and only
  recompute it at runtime, so tools that read the wrapper as text resolved
  the interpreter to an R that isn't there — Positron either failed to
  start uvr-managed R or silently launched a different version against the
  project's library. The rewrite is inert for shell execution (the runtime
  override recomputes the same value) and only corrects what static
  readers see. Applies to new installs; refresh an existing version with
  `uvr r uninstall <ver> && uvr r install <ver>`. Reported with a
  verified one-line diagnosis by @Felixmil.

- **GitHub dependencies can select an R package in a repository
  subdirectory, directly or through transitive DESCRIPTION `Remotes:`** (#244).
  Direct declarations use
  `uvr add 'owner/repo[@revision]#subdirectory=path'`; transitive declarations
  accept renv/devtools slash and colon forms. Repository, requested revision,
  exact commit, and package directory remain separate identities through the
  lock and install paths. Remote traversal is source-chained: only packages
  already reached through a manifest Git source may introduce another remote,
  while registry packages cannot inject URLs. Bound aliases and nested targets
  fail closed instead of falling back to CRAN or the repository root. Cache,
  provenance, frozen sync, and renv `RemoteSha`/`RemoteSubdir` handling apply to
  direct and transitive packages alike.
  One deliberate tightening rides along: a GitLab/Forgejo spec with a
  bare trailing `@` (or a `/-/` path segment) is now rejected at parse
  time instead of being read as "no ref" — cross-provider hardening,
  not a regression.
- **Full docs claim audit.** Every checkable factual claim in the README
  and the website was verified against primary sources (the tools' own
  docs and source, our own code and CLI). Fixed beyond the earlier
  Rationale pass: the sysreqs section still credited the r-hub sysreqs
  API (uvr uses the vendored r-system-requirements rules plus Posit's
  sysreqs API, across apt/dnf/zypper/apk); the "From R" install snippet
  was uninstallable as written (uvr-r is not on CRAN — now
  `pak::pak("nbafrank/uvr-r")`); renv's "run scripts" cell was wrong in
  both feature matrices (`renv::run()` exists); the rig admin footnote
  now cites rig's own FAQ (no admin, period — not just Windows); the
  site claimed an ~8 MB binary (it is ~12 MB); the `uvr doctor` example
  was refreshed to current output; `uvr self-update` is documented under
  its canonical name `uvr upgrade`. Verified-as-written and left alone:
  install script behavior, AUR packages, platform table, glibc/musl
  build channels, activation docs, standalone-script docs, all remaining
  matrix cells.

- **Corrected false claims in the docs, flagged by r/rstats.**
  The README's Rationale said renv installs are "slow and require
  compilation on Linux" (mirror-dependent, not true with a binary repo
  like P3M — our own benchmark shows it), said pak has "no lockfile"
  (`pak::lockfile_create()` exists, and our own feature matrix said Y),
  and the website's comparison table still had rv's column from before
  PR #254 (no `rv run`, no sysdeps, no CI mode). All fixed.
- **The website's benchmark numbers were invalid and are replaced.**
  `bench.sh` pointed every R tool at P3M's source-only path
  (`p3m.dev/cran/latest`), so in the Linux container install.packages
  and pak compiled everything from source (865s / 414s for tidyverse)
  while uvr used binaries — that is not a comparison, and the "142x"
  headline built on it was wrong. The script now uses the
  `__linux__/<codename>` binary path plus an R User-Agent on Linux, and
  the site now shows the corrected container run (cold tier: uvr 10.4s
  vs install.packages 29.2s for tidyverse — 2.8x, not 142x; warm runs
  are far faster still). The same fix made the pathological pak and
  warm-sync numbers from #235/#237 disappear, so those were likely the
  mirror bug too.

- **`--install-system-deps` now runs the setup commands the sysreqs rules
  carry**, so it works on distros where the packages do not exist until a
  repository is enabled.
  63 of the 131 vendored rule files have a `pre_install` and 2 have a
  `post_install`, and uvr dropped all of them: on Rocky 9 it tried to
  install `gdal3.4-devel` from repos that were never enabled, and `rJava`
  never got its `R CMD javareconf`.
  `pre_install` now runs before the batched package install and
  `post_install` after, both only when something is actually missing, so a
  fully provisioned machine does not re-enable EPEL on every sync.
  Nothing runs without `--install-system-deps` / `UVR_INSTALL_SYSREQS=1`.

- **The consent block says where each root command comes from and what it
  does.**
  These are shell strings run as root, and two of them are worth reading
  before approving: they arrive either from uvr's vendored
  `r-system-requirements` snapshot or from Posit's API fetched during that
  sync, and some of them fetch and execute remote code, install from a
  URL, disable signature checking, or add a third-party repository.
  Each command is now listed with both, on stderr alongside the prompt and
  unconditionally, so redirecting stdout to a build log cannot separate
  the consent from what it covers.
  The block also states that an unannotated command is one uvr matched no
  pattern in rather than one it vetted.

## v0.4.6 (2026-08-10)

Standalone scripts land: a `.R` file can now declare its own dependencies
in a header comment and run anywhere, with no project, manifest, or
lockfile — the first slice of F1 from the uv-parity roadmap, and the
feature that most distinguishes uvr from the alternatives. Alongside it:
faster warm syncs on every platform (Windows stops copying packages,
Linux source caching works at all for the first time), R installs you can
place where you want, and an install plan you can inspect before it runs.

Two adversarial reviews ran before this tag. One found that two features
in this very batch broke each other — script environments were diverted
by `UVR_LIBRARY` — which is fixed here and covered by a regression test.

- A script's inline-header environment is no longer diverted by
  `UVR_LIBRARY`. The two features collided: the ephemeral environment is
  cache-owned, but the install inherited the override, so a user with
  `UVR_LIBRARY` exported — the people that feature exists for — had the
  script's declared packages installed into their shared library while R
  was pointed at the empty cache directory. The script then failed, and
  nothing pruned the packages left behind. Found by pre-tag review.

- **R package builds no longer fail on HPC clusters with module-provided
  BLAS/LAPACK** (PR #229, @gladkia). `R CMD INSTALL` subprocesses replaced
  `LD_LIBRARY_PATH` with R's own lib dir, discarding the OpenBLAS/MKL/
  FlexiBLAS paths an environment-module system had put there — installs
  succeeded and then `library()` died on `libRlapack.so: cannot open shared
  object file`. The path is now prepended rather than replaced, in
  `R CMD INSTALL` and in the shared environment builder behind `uvr run`
  and `uvr activate`, and `R_LD_LIBRARY_PATH` is set so R's own
  byte-compilation children inherit it too — guarded on `libR.so` actually
  being present, so it can't suppress the `ldpaths` default that portable
  builds rely on to find their own `libR.so`.

- **Windows warm syncs no longer copy every package** (#247): cache hits
  now hardlink each file into the project library instead of copying its
  bytes. macOS has cloned (copy-on-write) and Linux has symlinked since
  v0.3; Windows was paying a full recursive copy on every sync because
  symlinks there need admin rights — hardlinks don't. Falls back to a copy
  when the cache and project sit on different volumes.
- R version detection is memoized per process (#246). A single sync asked
  the same R binary for its version several times over — `find_all`, the
  pin-mismatch check, and the IDE scaffolding each spawned R — and each ask
  is a full R startup, cheap locally but 0.3-0.5s on a container's shared
  I/O. Keyed on path, size and mtime, so an R replaced mid-run is a miss
  rather than a stale hit.
- `uvr sync --install-system-deps` refreshes the package index first on
  managers that need it (apt-get, zypper, pacman, apk), passes zypper
  `--gpg-auto-import-keys`, and sets `DEBIAN_FRONTEND=noninteractive` for
  apt — fresh containers ship no synced metadata, an unimported repo key
  made `--non-interactive` zypper decline, and `-y` doesn't answer debconf.
- **Source-built packages cached on Linux are now found again by later
  syncs** (#237). The cache key hashed the binary-repo flavour into every
  entry it stored, but lookups probe source entries without one — so on
  any Linux host with a binary repo (a flavour), every package that
  installed from source landed in the cache under a key no lookup could
  produce, and was rebuilt from source on every warm sync, forever. The
  flavour is now part of the key only for binary entries, which is the
  rule lookups always assumed. Existing mis-keyed source entries were
  unreachable anyway and are simply superseded (`uvr cache clean` reclaims
  the orphans).
- **`UVR_LIBRARY` now applies to the whole project, not just `uvr sync`**
  (#97). Previously only sync honoured it as an install target, so setting
  it sent packages to a directory that `uvr run`, `uvr activate`, doctor
  and IDE sessions never looked at. All of them — including the `.Rprofile`
  snippet, which refreshes on the next sync — now resolve the library
  through the same rule: `UVR_LIBRARY` when set, else `.uvr/library/`.
  This is the machine-local escape hatch for projects living on slow
  network storage (Azure ML mapped drives and similar), matching
  `UV_PROJECT_ENVIRONMENT` / `RENV_PATHS_LIBRARY` / `RV_LIBRARY_DIR`.
  Pruning still never runs against an override target.
- **A CRAN mac binary failing to load under a non-CRAN R is now diagnosed
  as what it is** (#238). When a package's compiled code cannot load because
  it expects CRAN's R at `/Library/Frameworks/R.framework` (dlopen's
  "Library not loaded"), the hint now explains the CRAN-binary/Homebrew-R
  mismatch and both ways out — use CRAN R, or make the Fortran runtime
  findable to the loader. Previously this failure either got no hint at
  all or the "missing Fortran toolchain" one, which told users who already
  had a working gfortran to go install one.
- **`uvr r install --install-dir <DIR>`** (#89) installs R into a chosen
  r-versions directory for that one invocation, taking precedence over
  `UVR_R_INSTALL_DIR` the way uv's flags beat their env vars. The env var
  remains the way to make every command look there.
- **`uvr sync -v` shows the per-package install plan** (#205). Before
  anything compiles, `-v` expands the aggregate "Installing 83: 80 binary ·
  3 from source" into one row per package — name, version, cached/binary/
  pure-R/source, and the URL it resolved to — and names each binary-capable
  custom source behind the "Using N custom source(s)" line. An unexpected
  source build now explains itself up front instead of being
  reverse-engineered from `uvr.lock` afterwards. Default output is
  unchanged.
- **A script can carry its own dependencies and run anywhere** (#181). An
  `.R` file that opens with a `# /// script` … `# ///` comment block listing
  package names now runs standalone — `uvr run analysis.R` in any directory,
  with no project, no `uvr.toml` and no setup. The packages are provisioned
  into an isolated ephemeral environment, cached and reused across runs of
  the same header, so sending someone the file is enough. This is the R
  analog of Python's PEP 723, and the first slice of it: plain package names
  only. Version constraints, Bioconductor and git sources (#182), an `r`
  version pin (#183), and `uvr add --script` (#184) follow — a header using
  any of them is rejected or reported rather than quietly misread. A file
  may declare only one header block: a second one is a hard error, as in
  PEP 723, never a silent no-op. And because a headered script is by design
  a file you accept from someone else, header text is control-escaped
  before it appears in uvr's own warnings and errors, so a crafted header
  cannot smuggle ANSI sequences that repaint or forge diagnostics.

  Standalone means standalone: a headered script ignores the surrounding
  project's library, its R constraint, any `.r-version` pin walked up from
  the working directory, and the startup profile that would otherwise put
  the project library back on the search path. Without all four the same
  file would resolve differently depending on which directory it was run
  from, which is the one thing it exists to avoid. Scripts with no header
  are untouched.

## v0.4.5 (2026-08-03)

The community release. Four contributors filed thirteen pull requests in
three days, and this ships nearly all of them: shell activation (the first
feature from the uv-parity roadmap), a sysreqs subsystem rebuilt end to
end, binary-repo selection driven by Posit's live catalogue instead of a
table that went stale, and a conformance suite that runs the real release
binary natively on twenty-nine Linux distributions — which promptly found
bugs users had been hitting silently. Three independent adversarial
reviews ran before this tag; the correctness fixes they turned up are
included.

- **Package names containing dots no longer install the wrong package**
  (#222). `[dependencies.shiny.i18n]` is parsed by TOML as package `shiny`
  with a sub-key, so uvr silently installed `shiny` and its 30 dependencies
  instead; `[dependencies.R.utils]` silently installed nothing at all; and
  `org.Hs.eg.db` resolved from CRAN rather than Bioconductor. Every one
  failed silently — the wrong thing installed, with no warning. Unexpected
  sub-keys are now a parse error that reconstructs the full dotted name by
  walking the nested table chain, so multi-segment Bioconductor names
  (`org.Hs.eg.db`, `TxDb.Hsapiens.UCSC.hg38.knownGene`) are quoted and
  suggested correctly rather than truncated to their first two segments.
- **One sysreqs API request per sync instead of one per package**: a
  68-package sync made 68 requests where the batched endpoint answers in
  one. The batched response also names transitive requirements as separate
  entries, which fixes a pre-existing misattribution (everything `gert`
  pulled in was credited to `gert` itself).
- Bioconductor packages whose declared `SystemRequirements` match no
  vendored rule are now reported as unverified. Previously, when the
  sysreqs index fetched successfully, a Bioconductor package that took the
  local-rules path and matched nothing produced no output at all — neither
  missing, nor degraded, nor skipped. A check that never happened read as a
  check that passed.

- uvr no longer tells zypper, pacman and yum-only hosts to run `apt-get`
  (#226). The sysreqs hint probed for `apk` and `dnf` and then *guessed*
  `apt-get`, so on openSUSE the package name was right and the command
  didn't exist — on the one class of host where uvr can't run the install
  itself and the hint is therefore the whole deliverable. Detection now
  covers apk, dnf, microdnf, yum, zypper, pacman and apt-get, and when it
  recognizes none of them it names the packages and says to use the system
  package manager rather than inventing a command. `uvr doctor`'s C-compiler
  advice is fixed the same way — it hardcoded a Debian command *and* a
  Debian package name.
- TLS failures say they are TLS failures (#227). `Network error: error
  sending request for url (...)` was all a user saw when a certificate was
  rejected, because `reqwest::Error`'s own `Display` renders only the
  outermost layer and the real cause sits in the `source()` chain. Network
  errors now include the underlying cause, and a certificate failure adds a
  hint pointing at the system trust store and `SSL_CERT_FILE` instead of
  leaving it indistinguishable from being offline.

- System dependencies are resolved on distributions Posit's sysreqs API
  doesn't cover (#207). `SystemRequirements` was only ever read from the
  resolved repository's `PACKAGES` index, and CRAN's index doesn't publish
  that field — so on Alpine every CRAN package reached the vendored local
  rules with nothing to match, and `uvr sync --install-system-deps` went
  straight into a source build that failed on the missing library (`terra`
  → `gdal-config not found`, `units` → `libudunits2.so was not found`)
  without printing a sysreqs warning either. The check now runs after the
  tarballs are downloaded and reads `SystemRequirements` from each one's
  DESCRIPTION, which is where the field is actually published.

- Binary package repos are chosen from Posit's live platform catalog, and the
  choice now accounts for the host architecture. uvr matched a hardcoded
  slug → repo table with no notion of arch, but only `rhel9`, `rhel10`,
  `noble`, `resolute` and `manylinux_2_28` carry arm64 builds — and P3M
  degrades to *source* when a repo has no build for the caller's architecture.
  An arm64 host on Ubuntu 22.04, Debian 12, RHEL 8 or openSUSE was therefore
  compiling every package while the portable `manylinux_2_28` repo, which does
  build for arm64, sat unused. uvr now reads `GET /__api__/status` (cached
  daily) and picks a repo that actually serves this distro on this
  architecture. The compiled-in table still answers when the endpoint is
  unreachable, and `--distribution` still wins over both.
- Oracle Linux gets binary packages, not just system dependencies (#209
  follow-up). `ID="ol"` was aliased onto RHEL for sysreqs but not for the P3M
  slug, so OL hosts resolved their system libraries correctly and then
  compiled every package from source.

- Rocky/Alma 8 and CentOS Stream 9/10 get authoritative sysreqs answers
  instead of the local-rules fallback. Posit's catalogs serve `rockylinux`
  from 9 on and `centos` only through 8, so those hosts fell back to the
  vendored rules and printed a degraded-check warning for distros Posit does
  cover, under their RHEL name. Catalogs are now asked under a name they
  publish. The
  local rules keep the unaliased name on purpose — they are not
  interchangeable there: `rockylinux` 8 carries `leptonica-devel` where
  `redhat` 8 carries nothing, and `centos` 8 wants `libarchive-devel` where
  `redhat` 8 says `libarchive`.

- Glibc hosts with musl installed get glibc R builds again. `linux_is_musl()`
  answered yes whenever a musl dynamic loader existed anywhere under `/lib`,
  which is true of any glibc machine that has the `musl` package — installing
  Rust's `x86_64-unknown-linux-musl` target pulls it in, so this hit developer
  boxes routinely. Those hosts were handed musllinux R, which dies in the
  loader (`Error relocating /lib/libz.so.1: __snprintf_chk: symbol not found`),
  and were also denied P3M binary packages entirely, since that path skips musl
  hosts. Detection now asks `ldd --version` first — the same question
  `install.sh` asks when it picks which uvr binary the host gets — and glibc
  wins when both loaders are present.

- A freshly installed R is checked before being called installed. The install
  verified that `bin/R` exists but never ran it, so an R that could not start
  was reported as a success and failed later somewhere less obvious. On macOS
  and Linux `uvr r install` now starts the new R and asks it for its version,
  then removes the install and says what likely went wrong if that produces
  nothing. Windows is exempt: `bin/R.exe` there is a front-end that re-spawns
  the real binary, and the probe returns nothing for a freshly unzipped
  install that runs perfectly well.

- `uvr r install devel` and `uvr r install next` work, and say what they are.
  The rolling channels are published for every platform and architecture, but
  uvr rejected them as invalid versions and hid them from `uvr r list --all`.
  They now install under their own name and are labelled `[unstable]` in the
  listing and warned about at install time — they are rebuilt continuously, so
  pinning one is not reproducible.

- Windows can install R 3.6.3 again. Availability was modelled as a single
  floor shared by macOS and Windows (`>= 4.1.0`), but the two platforms differ
  and Windows is not contiguous: the CDN publishes 3.6.3, nothing from 3.6.4
  through 4.0.5, then 4.1.0 onwards. A floor either rejected 3.6.3, which
  exists, or advertised thirty versions that do not, so availability is now a
  per-platform predicate.

- System dependencies are resolved on RHEL and its rebuilds (#209). uvr asked
  both sysreqs catalogs under the raw `/etc/os-release` identity, which neither
  speaks: Posit's API answers `Unsupported system` for `rhel`/`8.10` but
  answers normally for `redhat`/`8`, and every vendored rule is written as
  `redhat` with `versions: ["8"]`. RHEL hosts therefore got nothing from the
  API and nothing from the local fallback either. The `(ID, VERSION_ID)` pair
  is now mapped onto the catalogs' vocabulary — `rhel` → `redhat`,
  `rocky`/`almalinux` → `rockylinux`, `sles` → `sle`, openSUSE variants →
  `opensuse` — with the RHEL family truncated to its major release. Oracle
  Linux (`ol`) joins them: it is a RHEL rebuild that neither catalog knew.
  Coverage still varies behind the mapping — the API serves `rockylinux` 9/10
  but not 8, and rejects `fedora` and `alpine` outright — so the local rules
  remain the backstop for those.

- **Shell activation** (#177–#180): `source .uvr/activate` puts the project's
  managed R and isolated library into the current shell, so a bare `R` or
  `Rscript` uses the project with no `uvr run` prefix; `deactivate` restores
  it. Shims for bash/zsh/sh, fish, and PowerShell are written by `uvr init`
  (or `uvr activate --write-shim`). They hold no paths — each asks uvr to
  recompute the environment as it is sourced, so `uvr r use` / `uvr r pin`
  can never leave a stale activation behind. Optionally prefixes the prompt
  with the project name via `[activate] prompt = true` or
  `UVR_ACTIVATE_PROMPT`; off by default.

## v0.4.4 (2026-07-31)

The biggest release yet, driven by a wave of new users: GitLab-hosted
packages (community PR by @pteridin), correct binaries on Arch/Fedora and
every other distro Posit doesn't publish for (@gdevenyi, fixing a report
by @atsyplenkov), a tar-extraction fix that unblocks P3M binaries bundling
shared libraries (reported with a full root-cause by @cfljam), corporate
TLS support via the OS trust store (@gladkia's reports), a live
R↔Bioconductor mapping that ends a recurring staleness bug, and a batch of
eleven audit fixes. The unreviewed surfaces passed an adversarial review
before tagging, which itself caught two parser-parity bugs fixed here.

- R version comparison now uses R's semantics (#157): `4.5` == `4.5.0`,
  `-` separates components (`1.2-7` == `1.2.7`), and a non-numeric tail
  sorts as a pre-release. The old comparator sorted shorter versions first
  and silently dropped unparseable components.
- The resolver records the Bioconductor release in the lockfile itself
  (#153) instead of relying on every caller to patch it in afterwards — a
  forgotten patch made sync fall back to the literal "release" URL segment.
- `uvr r pin` (no argument) refuses to persist a pin that violates the
  manifest's `[project] r_version` constraint (#137); explicit
  `uvr r pin <version>` remains a deliberate override.
- A serialization failure while writing `.vscode/settings.json` no longer
  truncates the file to a bare newline (#167) — the existing settings are
  left untouched and the error propagates.
- The portable R zip extraction validates entries against path traversal
  (#146), mirroring the guards the package extraction path already had.
- Remaining HOME-less fallbacks that cached into the working directory now
  use the system temp dir (#161): P3M/CRAN registry caches, the sync
  tarball cache, and `uvr run`'s library fallback.
- **The R↔Bioconductor release mapping is now read from Bioconductor**
  (#120): `uvr lock` fetches `bioconductor.org/config.yaml` (cached for a
  week) and picks the newest *released* Bioc paired with the active R,
  excluding the devel branch. The hardcoded table went stale every ~6
  months — that's what shipped R 4.6 users a release built for R 4.5
  (#119). It remains as the offline fallback, so locking without a network
  still works.
- **`uvr r install` no longer buffers the whole R archive in memory**
  (#134): the ~200 MB macOS tarball was held in RAM before extraction,
  OOMing 2 GB CI runners and memory-capped containers. It now streams to a
  temp file next to the install directory, like package downloads already
  did.
- **Concurrent `uvr r install` of the same version no longer fails one
  side** (#135): parallel CI matrix jobs or `make -j` could both see the
  version as missing and both install it. The final rename now arbitrates —
  the process that loses adopts the completed install instead of erroring
  and orphaning its staging directory. A concurrent `r uninstall` of an
  already-removed version is likewise no longer an error.
- **P3M Linux binaries with bundled shared libraries now extract** (#203):
  archives built by R's internal tar record the link target's size on
  symlink headers; the Rust tar crate trusted that field, skipped megabytes
  of phantom data, and failed mid-archive with "numeric field was not a
  number ... when getting cksum" (RcppParallel's TBB libs, and any package
  vendoring `.so` files). uvr now normalizes link-entry sizes before
  parsing, and extracts the symlinks themselves (relative, non-escaping
  targets only) instead of silently dropping them.
- **Binary installs are verified before reporting success** (#203): an
  extracted package must contain `Meta/package.rds` (present in every built
  package, never in a source tree). A source tarball served where a binary
  was expected — or a truncated extraction — previously landed in the
  library as an unloadable package with a green "Installed" line (duckdb);
  it is now a hard error pointing at `--ignore-cache` / `--no-binary`.
- **Corporate/self-signed CAs from the OS trust store are now accepted**
  (#201, #200): all downloads validate TLS against the platform trust store
  in addition to the bundled webpki roots, so TLS-inspecting proxies whose
  CA is installed system-wide (the setup where `curl` works but uvr failed
  with "invalid peer certificate: UnknownIssuer") work without a separate
  native-tls binary. `SSL_CERT_FILE` is honored for CAs not in the store.
- **No more per-package sysreqs warnings for Bioconductor packages** (#202):
  the Posit sysreqs API only covers CRAN and returns HTTP 500 for every
  Bioc name — ~100 WARN lines on a Bioc-heavy sync. Bioc packages now check
  the vendored local rules directly, no API call, no warning.
- The "No .r-version pin — IDE config bound to system R" hint no longer
  prints when a `.r-version` pin exists (#204): pinning to the system R is
  a valid, intentional setup (CI images), and the message was simply false.
- **Unknown Linux distros no longer install incompatible binaries** (#175):
  uvr treated any unrecognized distro as Ubuntu 22.04 and installed P3M's
  jammy binaries. On Arch those link `libxml2.so.2` against a system shipping
  `libxml2.so.16` — the install "succeeded" in seconds and every affected
  package failed at `library()`. An unrecognized distro now reports itself and
  no per-distro repo matches.
- **Portable `manylinux_2_28` binaries on distros Posit doesn't publish for**
  (#175): rather than falling back to source, uvr now uses P3M's portable
  manylinux repo, whose binaries vendor their own shared libraries. Arch,
  Fedora, NixOS and Gentoo get binary installs (~5s) instead of source builds
  (~45s). Requires glibc >= 2.28; musl and older glibc still build from source.
- **New P3M repos**: Ubuntu 26.04 (`resolute`), Debian 13 (`trixie`),
  RHEL/Rocky 10 (`rhel10`), openSUSE 15.6 (`opensuse156`). Users on those
  distros were silently compiling everything from source.
- **`uvr add --no-binary` / `uvr sync --no-binary`** (also `UVR_NO_BINARY=1`):
  build everything from source, ignoring pre-built binaries — an escape hatch
  for a binary that doesn't suit the host, including opting out of the preview
  manylinux repo.
- Binary cache entries now record which repo they came from, so a jammy build
  and a manylinux build of the same package can't collide. Without this, a
  machine that already cached a wrong-distro binary would keep reusing it.
- The system-dependency check and P3M distro detection now share one parse of
  `/etc/os-release`; they previously disagreed on whether `VERSION_ID` was
  required, and a test assumed every Linux has dpkg/rpm/apk (it fails on Arch).
- **GitLab-hosted package support** (#123, PR #174 by @pteridin): `uvr add gitlab::host/group/repo[@ref]` resolves via the GitLab API v4, mirroring the existing `forgejo::` support — self-hosted instances included, nested groups handled via URL-encoded project paths. Flows through lockfile, `uvr export`, and sync.
- Cache filenames derived from download URLs strip query strings/fragments — GitLab archive URLs carry `?sha=...`, and `?` is an illegal filename character on Windows (os error 123). (PR #174)
- `R CMD INSTALL` failure logs now combine stdout and stderr instead of picking one stream — R splits progress and the actual error across both inconsistently. (PR #174)

## v0.4.3 (2026-07-27)

Small, focused batch: `uvr sync` finally delivers on the library-pruning
promise `uvr remove` has printed since inception (found by the new uvr-r
companion test suite), R detection is hardened against enclosing R
sessions, and sync got faster by one R spawn. The pruning change passed
an adversarial review that narrowed it to exactly the safe cases before
tagging.

### Fixes

- `uvr sync` now actually removes unused packages from the library, as
  the hint printed by `uvr remove` has always promised: installed
  packages that are no longer in the lockfile's selected set are pruned
  (the uvr companion package and non-package files are left alone;
  Linux symlinked entries are unlinked, never traversed). Pruning is
  deliberately narrow: only `uvr sync` prunes (`add`/`import`/`update`/
  `run` stay purely additive), only the project's own `.uvr/library/` is
  touched (never `--library`/`UVR_LIBRARY` targets, which may be shared),
  and only after a successful install, so a failed sync leaves the
  library exactly as it was.
- R version detection no longer inherits `R_HOME`/`R_LIBS*` from an
  enclosing R session (RStudio terminal, `system("uvr …")`), where a
  stale `R_HOME` from a different install could break or confuse the
  spawned R (#128; hardens the #99 scenario).
- `uvr sync` detects R exactly once per run — the R-switch check and the
  installer previously each spawned R (~250ms), with a tiny window to
  observe different Rs.
- `uvr cache clean` byte counts no longer follow symlinks (the deletion
  logic never did; this aligns the reported sizes).

## v0.4.2 (2026-07-22)

Round two of @gdevenyi's codebase audit (#127–#172): roughly twenty more
confirmed issues fixed across the resolver, registry caches, package
cache, and macOS binary installs — plus two requests from @B-Nilson
(#85, #92), an automatic Bioconductor fallback for `uvr add`, and a fix
for OpenMP-linked binary packages on uvr-managed macOS R installs. The
batch passed an adversarial review before tagging.

### Features

- `uvr cache clean` gains `--package <name>` and `--r-version <minor>`
  filters (repeatable/comma-separated), so troubleshooting one package or
  retiring one R series no longer costs the whole cache (#92, thanks
  @B-Nilson). Cache entries now record their R version; entries from older
  uvr versions can't be version-filtered and are reported as skipped.
- `uvr add <pkg>` for a package that isn't on CRAN but is on Bioconductor
  now adds it from Bioconductor automatically — with any version
  constraint preserved — instead of asking you to retype the command with
  `--bioc`. This matters most from `uvr::add()` inside an R session,
  where re-running a CLI command isn't an option.

### Fixes

- macOS: uvr-managed R installs now load the bundled OpenMP runtime, so
  P3M binary packages built with `-fopenmp` (Rtsne, mgcv, dotCall64, …)
  load instead of failing with "symbol not found in flat namespace".
  `uvr sync` self-heals installs made by earlier uvr versions, and the
  managed-R checks honor `UVR_R_INSTALL_DIR` for relocated installs.
- Switching a project's active R minor no longer wipes the library on
  every sync: `uvr sync` now re-resolves the lockfile for the new R (the
  old resolution carried per-minor binary URLs and Bioc releases) and the
  wipe fires exactly once per actual switch (#85, thanks @B-Nilson).
- R-style version constraints that semver can't parse directly — 4+
  components (`>= 0.9.100.5.0`), dash forms (`>= 1.2-7.1`), leading zeros
  (`>= 0.03-11`), and `==` — are now normalized and enforced instead of
  being silently treated as unconstrained (#149 follow-up).
- New `UVR_PACKAGES_DIR` env var overrides the installed-package cache
  location (`~/.uvr/packages/`), mirroring `UVR_CACHE_DIR`; the `cargo
  test` suite uses it for isolation and no longer wipes the developer's
  real `~/.uvr` cache (nor the CI runner's on Windows, where
  `HOME`/`USERPROFILE` overrides don't reach `dirs::home_dir()`).
- System-dependency checks distinguish "the sysreqs API was unreachable"
  from "no sysdeps needed": failed lookups now fall back to the vendored
  local rules and `uvr sync` says the check was degraded (#148).
- macOS arch verification of binary packages now recurses into `libs/`
  subdirectories and covers `.dylib` files (#147); `install_name_tool`/
  `otool` failures during library patching are logged instead of silently
  swallowed (#163, #164); a corrupt tar entry no longer aborts binary
  tarball inspection (#139).
- Registry caches no longer record a fresh ETag when the cache data write
  failed, which could make later conditional requests serve stale content
  (part of #168); unparseable dependency constraints and index entries are
  logged when dropped (#149, #150).
- The package cache reports an error instead of silent success when a
  corrupted entry can't be replaced (#141), and cache size stats no longer
  follow symlinks (#142).
- HOME-less environments (sandboxes, some CI) now cache under the system
  temp dir instead of polluting the working directory (#161, main sites).
- 5th+ version components are preserved during normalization instead of
  silently dropped (#130).
- Warnings now fire when the Bioconductor release is derived from a default
  R 4.4 because R couldn't be detected (#154), and when a `.r-version` pin
  contradicts the `uvr.toml` constraint (#156, pin still wins).
- `uvr add gitlab.com/user/repo` explains that the host is unsupported and
  points at #123 instead of claiming an "Invalid GitHub spec" (#145).

## v0.4.1 (2026-07-17)

Fix batch driven by @gdevenyi's codebase audit (#127–#172): 12 confirmed
issues fixed, headlined by partial R version support (`uvr r install 4.5`)
and selective-update lockfile consistency. Every fix was verified against
the audit's claims and the batch passed an adversarial review before
tagging.

### Features

- Partial R versions everywhere: `uvr r install 4.5` installs the newest
  published 4.5.x, and a `4.5` pin in `.r-version` matches the newest
  installed 4.5.x (#136, #170). Ambiguous partial uninstalls list the
  candidates instead of guessing.
- `uvr export renv` pins the Bioconductor release (`Bioconductor.Version` +
  release-pinned BioC repos) when the lockfile contains Bioc packages (#144).

### Fixes

- `uvr update <pkg>` now validates the update against the packages held at
  their locked versions instead of silently writing a lockfile where the
  updated package needs newer deps than the ones locked (#127).
- `uvr r use`/`pin` reject invalid versions (`--`, `4-5-2`) instead of
  writing pins that can never match (#171); noise lines can no longer be
  mistaken for R version output (#159).
- Binary package cache entries are now integrity-checked on every hit via
  sha256 sidecars pinned to the first-seen bytes; missing sidecars are
  backfilled instead of staying permanently unverified (#129, #140).
- `uvr cache clean` actually removes directories (e.g. `with-envs/`) and
  reports only what was really deleted (#143).
- A `Remotes:` override no longer drops the version constraint declared in
  `Imports`/`Depends` (#132).
- Git refs are validated and percent-encoded before landing in GitHub or
  Forgejo API URLs (#152).
- R downloads time out on stalled connections instead of hanging forever;
  slow-but-moving downloads are unaffected (#133).
- Windows: system R is also detected in `ProgramFiles(x86)` and per-user
  `LOCALAPPDATA\Programs\R` installs (#158).
- `uvr run --with` refuses to build an environment when the R version can't
  be determined, instead of silently reusing a version-agnostic cache (#160).

## v0.4.0 (2026-07-10)

Major release: R installation now uses the portable, relocatable builds
published by [rstudio/r-builds](https://github.com/rstudio/r-builds) on all
platforms (#116, thanks @gdevenyi), and P3M binary packages install with the
correct architecture again on Apple Silicon for R ≤ 4.5 (#102, #98).

### Breaking changes

- **Linux now requires glibc ≥ 2.34** for `uvr r install` (the
  `manylinux_2_34` portable-build floor). Ubuntu 20.04, RHEL 8, and Debian 11
  are below it and no longer supported by uvr's R installer — use your
  system package manager's R or build from source. uvr detects an old glibc
  up front and says so instead of failing mid-download. Alpine/musl is
  supported via the `musllinux_1_2` builds.
- **R versions older than 4.1.0 can no longer be installed on macOS and
  Windows** — the portable-build CDN doesn't publish them (Linux has no
  floor). uvr errors clearly on a pre-4.1 request and clamps `uvr r list
  --all` accordingly.
- **`uvr r install --distribution` is deprecated and ignored** (hidden from
  help, warns when used). The portable builds make the distro choice moot.

### Features

- **Portable R installs on every platform** (#116, thanks @gdevenyi):
  extract-and-run archives from `cdn.posit.co/r` replace the CRAN `.pkg`
  flow on macOS and the distro-installer flow on Linux. No more Mach-O
  install-name surgery, `Makeconf` prefix patching, or ad-hoc re-signing —
  R resolves its own `R_HOME` at runtime. Windows installs from a plain
  `.zip`, no admin rights involved. Supersedes #96 and #100.
- **Broken R installs self-heal** (#99, thanks @mvuorre): `uvr r install`
  now validates an existing install by running `R --version` instead of
  trusting file existence; a half-patched or broken tree is removed and
  reinstalled instead of wedging every subsequent command.
- **Atomic R installs**: extraction stages next to the install directory and
  lands with a single rename, so an interrupted install can never leave a
  half-populated R that passes the exists check. Failed installs clean up
  after themselves.

### Fixes

- **P3M served x86_64 binaries to Apple Silicon on R ≤ 4.5** (#102, #98,
  thanks @connormfrench, @mvuorre): CRAN builds arm64 R ≤ 4.5 against the Big
  Sur SDK and R ≥ 4.6 against Sonoma, and each P3M channel silently falls
  back to x86_64 `.tgz` outside its native range. uvr hardcoded the
  `sonoma-arm64` channel, so every R ≤ 4.5 sync got Intel binaries (caught
  by the v0.3.9 wrong-arch guard). Binary URLs now route by R version:
  `big-sur-arm64` for R ≤ 4.5, `sonoma-arm64` for R ≥ 4.6.
- CI: fixed the Rust 1.97 `useless_borrows_in_formatting` lint and the
  RUSTSEC-2026-0204 audit failure (crossbeam-epoch 0.9.20).

## v0.3.14 (2026-07-06)

Small-fix batch: two environment-sensitivity bugs on macOS/Linux and two
output-correctness issues.

### Fixes

- **`uvr r install` on macOS works with Homebrew GNU tar on PATH** (#125,
  thanks @zorbax): CRAN `.pkg` Payloads are gzip-compressed *cpio* archives.
  Apple's `/usr/bin/tar` (bsdtar) reads them; GNU tar does not — so with
  Homebrew's `gnu-tar` first on PATH, every Payload failed to extract and the
  install died with a misleading "Could not find bin/R in any Payload(s)"
  error. The extractor now pins Apple's `/usr/bin/tar` (this code path is
  macOS-only, where that binary is always bsdtar) and surfaces the underlying
  tar error in the message when extraction is the real culprit.

- **`uvr run script.R` no longer echoes the script source** (#117, thanks
  @svraka): script mode passed `--quiet`, which only suppresses the startup
  banner — R still echoed every parsed line back with a `> ` prompt.
  It now passes `--no-echo`, matching what `Rscript` does under the hood,
  so only the script's actual output reaches stdout. Interactive
  `uvr run` (no script) is unchanged.

- **Consistent User-Agent between PPM index fetch and tarball download**
  (#124): the Linux index request sent `R (4.5.0 …)` while the download sent
  `R (4.5 …)`. Both now derive from one normalizer (`X.Y` → `X.Y.0`), closing
  a latent divergence hazard with the UA-keyed download cache introduced for
  #122. First sync after upgrading re-downloads Linux binaries once (cache
  keys change form); no action needed.

- **macOS libR patch failures are no longer silent**: when redirecting a
  binary package's `R.framework` library references to uvr-managed R failed,
  the error was discarded and the package would later fail at `library()`
  with a cryptic `dyld: Library not loaded` error. The install still
  completes (the tree is intact and works where a system R is present), but
  uvr now prints a warning naming the package and the likely load-time
  symptom.

## v0.3.13 (2026-06-24)

A correctness fix for a silent wrong-R-version binary install when projects
on different R minors share the download cache.

### Fixes

- **`uvr sync` no longer installs a binary built for the wrong R version**
  (#122, thanks @svraka): the download cache keyed entries on the URL basename
  alone. On Linux, Posit Package Manager serves a *different* R-version binary
  at the *same URL* (it selects by the R version in the request's User-Agent),
  so two projects on different R minors sharing `~/.uvr/cache/` collided on one
  entry — installing a binary compiled for the other R, which then failed at
  `library()` with a cryptic `dlopen`/`LoadLibrary` "symbol not found" error.
  Cache entries are now keyed on a hash of the URL **and** User-Agent, so the
  two R versions get distinct entries. Windows/macOS were also affected in
  principle (R-minor in the URL path) and are likewise disambiguated.

  > If you already hit this, a one-time `uvr cache clean` clears the
  > already-poisoned extracted-package cache; upgrading alone doesn't repair
  > entries written before the fix.

## v0.3.12 (2026-06-18)

Follow-ups to the v0.3.11 Bioconductor work plus macOS source-build fixes —
together these get the full Bioconductor/flow-cytometry stack (S4Vectors,
flowCore, …) installing on R 4.6 / macOS arm64.

### Fixes

- **Stale Bioconductor pin in the lockfile no longer wins** (#119): a lockfile
  could record a Bioconductor release paired with a different R than the one
  now active — e.g. R 4.6 with `bioc_version = "3.21"`, written by a pre-v0.3.11
  uvr — and resolution reused it verbatim, so the v0.3.11 mapping fix never
  applied and packages kept resolving against the wrong R's API. uvr now reuses
  a locked release only when it matches the release the active R maps to;
  otherwise it re-derives the correct one and warns (the lockfile self-heals on
  that run). Explicit `bioc_version` pins in `uvr.toml` are still honored.
- **macOS source builds find their libraries again** (#121): the CRAN macOS R
  bakes its separately-shipped build-toolchain prefix (`/opt/R/<arch>`) into
  `etc/Makeconf`. uvr doesn't ship that bundle, so source builds of packages
  linking external libraries (e.g. `flowCore` → `libssl`) failed with "library
  not found" even when the library was installed via Homebrew. When the CRAN
  toolchain is absent and Homebrew is present, uvr now redirects those Makeconf
  paths to the Homebrew prefix at install time.
- **`Rscript` is on PATH during source builds** (#121): packages that shell out
  to `Rscript`/`R` from their build (e.g. cytolib/RProtoBufLib for `flowCore`)
  failed with "Rscript: No such file or directory" on macOS/Linux. uvr now adds
  the managed R's `bin` to `PATH` for `R CMD INSTALL` (previously Windows-only).

> Note: the Makeconf fix applies at `uvr r install` time. R versions installed
> before v0.3.12 need a reinstall (`uvr r install <ver>`) to pick it up.

## v0.3.11 (2026-06-17)

Bioconductor and macOS-install reliability: fixes a real breakage for R 4.6
users installing Bioconductor packages, makes wrong-channel `uvr add` errors
actionable, and hardens the source-build and macOS code-signing paths.

### Fixes

- **R 4.6 + Bioconductor now resolves the right release** (#119): uvr's
  R→Bioconductor mapping had no entry for R 4.6 and fell back to the R 4.5
  release (3.21). On R 4.6 that pulled package sources written against the
  R 4.5 C API — e.g. S4Vectors 0.46.0 — which fail to compile against R 4.6
  headers (`PRENV`/`Rf_findVar` errors under the current macOS toolchain).
  R 4.6 now maps to Bioconductor 3.23 (which ships compatible versions and
  prebuilt binaries), and the fallback for unrecognized R versions is the
  newest known release rather than a stale one.
- **`uvr add` gives channel-aware "not found" guidance** (#118): when a
  package isn't found, uvr now checks Bioconductor and, if it's there,
  suggests `--bioc`; a `--bioc` add that isn't in the current Bioconductor
  release is explained as such instead of showing the CRAN-archive hint that
  doesn't apply. Works even offline (never shows the wrong-channel hint).
- **Source builds: kill the whole build process group on timeout** (#113):
  a timed-out build now terminates R *and* its `make`/`cc`/`Rscript`
  grandchildren, which otherwise survived and held the output pipe open —
  a follow-on to the v0.3.10 hang fix (#52). Ctrl+C does the same.
- **macOS install surfaces patch-pipeline failures** (#112, #114): a failed
  `install_name_tool`/`otool` step is now reported instead of silently
  swallowed, and `uvr r install` reports every dylib it couldn't re-sign
  rather than aborting on the first — avoiding installs that look healthy
  but crash on first load.

### Features

- **`uvr add --install-system-deps`** (#115, thanks @pat-s): the
  auto-install of detected system libraries, previously only on `uvr sync`,
  is now available on `uvr add` too (same `UVR_INSTALL_SYSREQS` mechanism).

## v0.3.10 (2026-06-12)

Fixes a long-standing source-build hang on Linux plus a batch of
correctness and robustness cleanups across the install, download, and
git-dependency paths. The headline fix resolves #52 (s2/Matrix/StanHeaders
builds hanging indefinitely); the rest harden code paths added in the
recent Forgejo and macOS-Tahoe work.

### Fixes

- **Source builds no longer hang on verbose packages** (#52 @B-Nilson):
  `uvr add`/`uvr sync` captured a compiling package's stdout and stderr
  but only drained stderr while the build ran. On a verbose build (s2,
  Matrix, StanHeaders) the unread stdout pipe filled its ~64KB kernel
  buffer and the compiler blocked on `write()` forever, deadlocked against
  uvr's own wait — the process sat at 0% CPU and never finished. uvr now
  drains stdout on a dedicated thread concurrently with the progress
  output, so a build of any output volume completes.

- **macOS install aborts loudly on a code-signing failure** (#111): the
  `uvr r install` patch pipeline (`patch_r_executables`, `patch_r_dylibs`,
  and the shared ad-hoc resign) previously swallowed `codesign` failures
  as log lines, producing an install that crashed on first dyld load
  (the #99 family) instead of failing visibly. A signing failure now
  aborts the install with an actionable error.

- **git lockfile resolution is deterministic across sources** (#107):
  when the same package was reachable through two different git specs,
  the winning version depended on dependency-walk order. uvr now keys
  deduplication on the resolved package name and reports an explicit
  error naming both candidate sources when they genuinely diverge,
  rather than silently picking one.

### Internal / hardening

- Consolidated three independent `forgejo::host/owner/repo[@ref]` spec
  parsers (CLI `add`, manifest `Remotes:`, registry resolver) into one
  validated parser, so all three accept and reject identical inputs and
  validate host and owner/repo segments uniformly (#108).
- A host-scoped auth token can no longer be forwarded onto the CRAN
  Archive fallback URL on a download retry (#105).
- The renv-export Forgejo host is now derived from the API path anchor
  so it can't drift if the URL prefix changes, with an empty-host guard
  (#106).
- The macOS entitlements plist is written `0o600` via an exclusive
  create so no other local process can read or replace it before
  `codesign` consumes it (#110).
- Release CI now fails if the Windows binary's embedded manifest declares
  a side-by-side `<dependency>`, guarding against a regression of the
  #74 `ERROR_BAD_EXE_FORMAT` breakage (#104).

## v0.3.9 (2026-06-07)

Three user-reported macOS/Linux install issues fixed: a Tahoe SIGSEGV in
the methods package, opaque "No such file or directory" errors on Linux
.deb installs, and Posit Package Manager serving wrong-arch binaries on
Apple Silicon.

### Fixes

- **macOS Tahoe 26.x: R 4.6.0 no longer segfaults in `methods` init**
  (#99 @mvuorre): Tahoe tightened library-validation enforcement on
  ad-hoc signed binaries; R's `methods` package crashed during
  `initMethodDispatch` the first time it dyld-loaded an S4 method table.
  The ad-hoc resign step in `uvr r install` now embeds an entitlements
  plist with `disable-library-validation`,
  `allow-unsigned-executable-memory`, and
  `allow-dyld-environment-variables`. Verified on Tahoe 26.5.1 arm64:
  fresh install of R 4.6.0 + `library(stats)` loads without segfault.
  Existing uvr-installed R versions on Tahoe need a reinstall (`rm -rf
  ~/.uvr/r-versions/<ver> && uvr r install <ver>`) to pick up the new
  signature.

- **Linux `uvr r install` now reports the failing path** (#54
  @joelostblom): the .deb install pipeline propagated bare
  `std::io::Error` through `?` in several spots, surfacing the opaque
  message `"I/O error: No such file or directory (os error 2)"` with no
  hint at which path was missing. Each io operation in
  `install_r_linux`, `patch_text_files`, `patch_makeconf_libr`, and
  `write_renviron_site` now reports the specific file or directory
  involved. Also added a `mkdir -p etc/` guard since some partial
  extracts leave the `etc/` subtree missing.

- **macOS arm64: wrong-arch packages from P3M are detected and
  rejected** (#102 @connormfrench): Posit Package Manager has been
  observed serving x86_64 tarballs from its `sonoma-arm64` binary
  channel. Previously `uvr sync` installed them blindly and the
  packages failed to load at runtime with arch errors. uvr now reads
  the Mach-O header of every `.so` in `<pkg>/libs/` post-extraction
  and rejects the install if the cpu_type doesn't match the host
  (handles thin 64-bit and universal/fat Mach-O). On rejection the
  partial extract is rolled back and the error names the workaround
  (set `UVR_REPOS` to prefer CRAN). Linux distro channels are
  unaffected.

## v0.3.8 (2026-06-03)

Two-headline release: `uvr import` now scaffolds a complete project layout
(closing the half-migrated-from-renv gap), and uvr learns to resolve
dependencies from Forgejo/Codeberg/codefloe via a new `forgejo::` prefix
(PR #101, @pat-s).

### Features

- **Forgejo remote support** (#101 by @pat-s): a new `forgejo::` prefix in
  `Remotes` and `uvr add` resolves package dependencies hosted on any
  Forgejo instance (Codeberg, codefloe, self-hosted). Resolves via Forgejo's
  list-commits API, walks transitive cross-host `Remotes` (forgejo →
  github → CRAN), and ships a renv-compatible `RemoteType: git2r` export
  path so existing renv tooling can re-import the lockfile. Private
  repositories: set `UVR_FORGEJO_TOKEN_<HOST>` (e.g.
  `UVR_FORGEJO_TOKEN_CODEBERG_ORG`) and the token is host-scoped through
  both API calls and tarball downloads (fallback URLs explicitly drop the
  token so it never leaks to other hosts).

### Fixes

- **`uvr import` now scaffolds a complete uvr project**: previously
  `uvr import renv.lock` wrote `uvr.toml` and `.uvr/library/` but
  skipped everything else `uvr init` does — no `.Rprofile` block,
  no `.gitignore` entry, no Positron config, no companion package.
  R startup would still pick up `renv/activate.R` (if present) and
  reset `.libPaths()` to `renv/library/`, completely bypassing
  uvr's library. Workaround pre-fix was `rm uvr.toml && uvr init &&
  uvr import renv.lock`. Now `uvr import` calls the same idempotent
  scaffolding `uvr init` does.

- **`uvr import` detects leftover renv plumbing and warns**: after
  import, if `renv/` exists or `.Rprofile` still sources
  `renv/activate.R`, uvr prints a warning block listing what's
  left and how to remove it. Pass `--clean-renv` to strip the
  hook line from `.Rprofile` and delete `renv/` automatically.
  Without this, the migration appears to succeed but R startup
  still loads renv and competes with uvr for the library path.

## v0.3.7 (2026-05-24)

Version-string hotfix. v0.3.5 and v0.3.6 binaries were built from a
workspace `Cargo.toml` that still pinned `version = "0.3.4"`, so they
identify themselves as v0.3.4 in `uvr --version` and the welcome screen.
That also traps users in an `uvr upgrade` loop, since the embedded version
keeps comparing as older than the latest GitHub tag.

The code shipped under v0.3.5 / v0.3.6 is functionally correct; only the
reported version was wrong. v0.3.7 contains no other changes — it just
bumps the workspace version so the binary self-identifies correctly and
breaks the upgrade loop.

If you're stuck on a binary that says v0.3.4 but you ran `uvr upgrade`
recently, run `uvr upgrade` again once v0.3.7 is published and it will
settle.

## v0.3.6 (2026-05-24)

Follow-up release to v0.3.5. Lands @pat-s's PR #88 (alpine binaries +
custom binary sources + `extract_tgz` rewrite + `UVR_REPOS`), the #99
broken-install recovery path, and a few small UX fixes.

### Features

- **`UVR_REPOS` env var (pat-s, #31 follow-up)**: inject `[[sources]]`
  entries from the environment at **sync time only**, so the lockfile
  stays reproducible across environments (lock time only sees
  `uvr.toml`'s `[[sources]]`). Comma-separated URLs; source names
  auto-derived from the URL host. Useful for CI workflows that want to
  swap binary mirrors at install time without committing to project
  config:

  ```sh
  UVR_REPOS=https://cran.rpkgs.com/arm64/alpine323/latest uvr sync
  ```

- **Custom binary sources via `[[sources]]` (pat-s)**: any CRAN-like
  repo declared in `[[sources]]` can now supply binaries to uvr.
  Auto-detection: an entry's `Built:` field is matched against the
  running host's triple + R minor. If at least one source has
  host-matching `Built:` entries, P3M is suppressed and custom
  sources are queried in declaration order. Source-only custom repos
  (r-multiverse, r-universe) keep their existing behavior — they
  coexist with P3M as today. The `Path:` field is honored for
  non-default tarball locations, with traversal hardening.

  Example for alpine:

  ```toml
  [[sources]]
  name = "rpkgs"
  url  = "https://cran.rpkgs.com"
  ```

  uvr's User-Agent now matches what real R sends via
  `getOption("HTTPUserAgent")`: `R (<ver> <triple> <arch> <os>-<abi>)`.
  This satisfies PPM's existing gating and gives cran.rpkgs.com the
  triple substring (`linux-musl` vs `linux-gnu`) it needs to route
  requests to the right binary.

### Fixes

- **`uvr r install` detects and replaces broken installs (#99)**: the
  short-circuit on "directory exists" now validates that the binary
  actually responds to `R --version`. If it doesn't (e.g. a
  half-patched macOS install on macOS 26.x left behind), the dir is
  removed and a fresh install proceeds. The "pinned but not installed
  (installed: 4.6.0, 4.6.0)" warning now distinguishes
  broken-from-missing — when the dir exists at the pinned version,
  the message reads "appears installed at X but is broken (no version
  response)" and points at the recovery path.

- **Install summary: 'binary' covers everything that didn't compile (pat-s)**:
  uvr's tarball inspector internally distinguishes truly-binary tarballs
  (host-matching `Built:` line, extracted via the pure-Rust fast path)
  from pure-R packages (`NeedsCompilation: no`, installed via `R CMD
  INSTALL` with no C compilation). User-facing, both are reported as
  "binary" because neither invokes a compiler. Only packages that
  actually fired the C/C++/Fortran compiler are reported as "from
  source". For a typical rcmdcheck install on cran.rpkgs.com, the
  summary reads `79 binary, 4 from source`.

- **Pre-install and "no binary repo" messages reflect actual classification (pat-s)**:
  uvr now runs Task 13's tarball-sniff for every downloaded package
  before printing the pre-install summary. Both the upfront
  "Installing N package(s): X binary, Y from source" line and the
  "No binary repo for X on R Y" hint now use runtime classification
  instead of the lock-time pre-estimate. For cran.rpkgs.com (binaries
  served behind a source-style PACKAGES), the upfront message now
  correctly says "binary" for entries with a host-matching `Built:`
  inside their tarball DESCRIPTION. The "no binary repo" hint only
  fires when no package was reclassified.

- **extract_tgz uses manual file extraction (pat-s)**: replaced
  `tar::Entry::unpack` (which performs metadata preservation, symlink
  validation, and a remove-then-recreate dance) with explicit
  `fs::create_dir_all` + `fs::File::create` + `io::copy`. R packages
  need none of the syscalls tar-rs's unpack tries; sidestepping them
  fixes opaque first-entry extraction failures on Drone CI / overlayfs
  / FUSE filesystems. Error messages now include `io::Error.kind()`
  for future debuggability.

- **Alpine binary install (pat-s)**: `detect_posit_distro_slug()`
  no longer rewrites alpine to `ubuntu-2204`. On alpine, uvr now produces
  the slug `alpine-X.Y` which `ppm_linux_codename` cannot translate, so
  `P3MBinaryIndex` returns empty. Sync falls through to source compile
  (slow but correct) instead of silently downloading wrong-libc binaries
  from P3M's Jammy index. Other unknown distros keep the legacy fallback.

- **Welcome screen surfaces `uvr upgrade`**: the Tooling section now
  includes `uvr upgrade` between `doctor` and `help`. Users on a stale
  build no longer need to dig through `uvr help` to find the
  self-update command.

- **Benchmark Dockerfile bumps Rust 1.83 → 1.86**: transitive deps
  (notably `time` 0.3.47+) require Cargo's stabilised `edition2024`
  feature (Cargo 1.85+). The bench image had been silently failing for
  ~3 weeks before this. Bench-only change; doesn't affect release
  builds.

## v0.3.5 (2026-05-15)

Largest batched release since v0.3.0. Two new commands, one new
contributor PR merged, one critical bug fix for Apple Silicon, plus
roughly a dozen smaller fixes and developer-experience improvements.

### Features

- **`uvr scan` (#82)** — new subcommand that walks `.R`, `.Rmd`, and
  `.Qmd` files in the project (honouring `.gitignore` and a new
  `.uvrignore`) and reports packages used via `library()`, `require()`,
  `requireNamespace()`, `loadNamespace()`, `pkg::fn`, `pkg:::fn`, and
  roxygen2 `@import` / `@importFrom` tags that aren't declared in
  `uvr.toml`. `--all` reports every reference with `(declared)` /
  `(missing)` markers; default mode reports only the missing set with a
  copy-paste `uvr add ...` hint. Base R packages are filtered out.

- **`uvr sync --install-system-deps` / `UVR_INSTALL_SYSREQS=1` (#30)**
  — opt-in flag that runs the platform's package manager
  (`apk add` / `sudo apt-get install` / `sudo dnf install`) to install
  missing system libraries instead of just printing the hint. Effective
  UID checked via `geteuid()`; sudo applied uniformly when not root
  (including on Alpine). Falls back gracefully when sudo is needed but
  missing on PATH (no hard-bail in minimal containers). Interactive
  TTY gets a `[y/N]` confirm with N default; non-TTY runs (CI)
  proceed since the user opted in.

- **`uvr sync --ignore-cache` / `UVR_IGNORE_CACHE=1` (#93)** — force
  re-download instead of cache lookup. Useful for troubleshooting a
  single corrupted cached package without wiping the entire cache.
  Cache is still written on successful install, so subsequent syncs
  benefit again.

- **Environment-variable customisation of paths (#79, contributed by
  @bsirak)** — `UVR_CACHE_DIR`, `UVR_R_INSTALL_DIR`, and
  `UVR_INSTALL_DIR` now override the default `~/.uvr/{cache,r-versions}`
  and standalone-installer target directories. Joins existing
  `UVR_LIBRARY`, `UVR_EXTRA_LIBS`, `UVR_INSTALL_TIMEOUT`,
  `UVR_PROGRESS`. All reads centralised through a new
  `crates/uvr-core/src/env_vars.rs` module with consistent
  whitespace / empty-string handling. `uvr doctor` now reports the
  effective values, with green / red glyphs that validate path
  existence so misconfigured paths flag visibly.

- **`GITHUB_PAT` / `GITHUB_TOKEN` honoured by github API calls (#95)** —
  authenticated rate limit (5000 req/hr) replaces the unauthenticated
  60 req/hr default. Eliminates sporadic 403s on CI runners importing
  `renv.lock` files with several github deps. Reads `GITHUB_PAT` first
  (renv / devtools convention), falls back to `GITHUB_TOKEN` (Actions
  / generic CI). Attached to commit-SHA lookup, DESCRIPTION raw fetch
  in the resolver, and the cheap-path DESCRIPTION fetch in `uvr add`'s
  package-name resolution.

### Fixes

- **Apple Silicon binary architecture mismatch (#72 / #53)** — P3M's
  `macosx/big-sur-arm64` URL was serving x86_64 binaries despite the
  path. Verified by downloading `rlang.tgz` from that URL and running
  `file rlang/libs/rlang.so` → `Mach-O 64-bit … x86_64`. The actual
  arm64 binaries live at `macosx/sonoma-arm64`. `Platform::MacOsArm64`
  now points there. Every Apple Silicon user installing R packages
  via uvr was affected; they would have hit
  "incompatible architecture (have 'x86_64', need 'arm64')" on
  `library()`.

- **Resolver walks transitive `Remotes:` chains (#84)** — when a
  github-sourced package's DESCRIPTION declares another github dep via
  `Remotes:` (e.g. `B-Nilson/airquality` → `B-Nilson/handyr`), the
  resolver previously fell through to CRAN for the sub-dep and bailed
  with "Package not found". `resolve_github_deps` now BFS-walks the
  `Remotes:` field. Manifest-direct specs hard-error on fetch failure;
  transitive specs warn and fall back to the registry chain so a typo
  in a third-party DESCRIPTION doesn't brick the lock. The resolver's
  `pre_resolved` branch now also validates the parent's `Imports:`
  constraint — was bypassed before, allowing silent wrong-version
  installs.

- **Windows binary compatibility (#74)** — v0.3.4 embedded a Win32
  manifest but `embed_manifest::new_manifest()` includes a default
  `<dependency>` on `Microsoft.Windows.Common-Controls v6` (a SxS
  assembly for visual styles in GUI apps). On machines where SxS
  activation fails for any reason — corrupt SxS cache, AppLocker /
  WDAC policy, AV interference — Windows refused to load the binary
  with `ERROR_BAD_EXE_FORMAT`. Strip the dep so the manifest only
  carries `supportedOS` GUIDs, `asInvoker`, long-path-aware, UTF-8
  codepage, and DPI awareness.

- **Release-workflow smoke tests** — `release.yml` now runs
  `./uvr --version` and `./uvr --help` on every native target
  (Windows, Linux x86_64, macOS arm64) after `cargo build` and before
  publishing. Catches regressions where the binary loads but won't
  run.

- **`.Rprofile` r-version mismatch warning (#70 follow-up)** — the
  uvr-managed block now reads `.r-version` at session startup and
  warns if the active R minor doesn't match the pin. CLI already
  refused destructive sync on minor mismatch since v0.2.19; this
  surfaces the same signal to users who open R against the project
  without running sync.

- **`.Rprofile` preserves the user's site library (#17)** — switched
  from `.libPaths(lib)` (which dropped the user's site lib) to
  `.libPaths(unique(c(lib, .libPaths())))`. Project library still
  wins resolution, user's existing paths stay accessible.

- **Wipe-confirm prompt before destructive library rebuild (#85)** —
  on R-version-change detected mismatch, sync now prompts
  "Wipe project library at .uvr/library (N package(s))? [y/N]" with N
  default. CI / non-TTY proceeds without prompting. Avoids silently
  nuking hand-built or pinned packages on a misdetected R version
  change. Combined with the calling-R-session guard from #70 phase 1
  so users always see one clear story instead of two competing
  guards.

- **Sysreqs warning gated on actual SystemRequirements (#30)** —
  binaries-only installs on unsupported distros no longer fire the
  loud "System dependency check skipped" warning. Fires only when at
  least one package in the install set actually declares sysreqs.

- **`uvr-r#9` Windows `r_list(all = TRUE)` archive scraping** — CRAN
  dropped trailing slashes on `/bin/windows/base/old/` index entries.
  Replaced the split-on-slash scraper with a regex
  (`href="<version>"?/?"`) robust to either format. Previously only
  the current release surfaced.

- **`.Rprofile` block now noticeably less verbose (#90)** — design-
  rationale comments stripped from the user-facing snippet. Net −22
  LOC per project's `.Rprofile`.

### Smaller fixes shipped earlier in the v0.3.5 window

- **B-Nilson batch — #75 (init doesn't require an R pin), #76 (`uvr
  add --no-lock` / `--no-install`), #77 (`uvr import --name`), #81
  (`uvr run --quiet` to suppress R session banner), uvr-r#8 (`uvr add
  user/repo` now uses DESCRIPTION's Package: field as manifest key),
  uvr-r#9 (`r_list` no longer surfaces `..` parent-dir as a version).**

### Contributors

@bsirak (env-var customisation, PR #79). Thank you.

### Upgrading

No migration steps. Apple Silicon users running R 4.6+ should
`uvr cache clean` once to drop any cached x86_64 binaries from the
pre-v0.3.5 P3M routing bug.

## v0.3.4 (2026-05-03)

Hotfix for #74: Windows 11 users running the v0.3.3 release artifact saw
"This version of … uvr.exe is not compatible with the version of Windows
you're running." Building from source via cargo worked; the released
artifact didn't.

Diagnosis: PE-header inspection of the v0.3.3 artifact showed no
embedded resource directory and no Win32 application manifest at all.
Recent Windows 11 builds reject naked MSVC binaries — without a
manifest declaring `supportedOS` GUIDs, the OS treats the exe as
"compatibility unknown" and refuses to run it. The default Cargo build
on `windows-latest` (now Win Server 2025 + VS 17.14, linker 14.44)
doesn't embed a manifest by itself.

### Fixes
- **Windows binary now embeds a Win32 application manifest (#74)** via
  the `embed-manifest` build-dep. Manifest declares `supportedOS` GUIDs
  for Windows 7 through Windows 11 and `asInvoker` execution level.
  Build-dep is gated under `[target.'cfg(windows)'.build-dependencies]`
  so non-Windows targets are unaffected.

Per the batched-cadence rule (#69), this tag is allowed under the
install-blocking-bug exception — every Windows user trying to install
v0.3.3 currently has a broken binary.

## v0.3.3 (2026-04-30)

Hotfix for v0.3.2's Linux PPM binaries — the feature was end-to-end
broken in two ways found by post-release code review. Both produced
silent install corruption (no error, just unloadable packages at
`library()` time). Allowed under the cadence rule's install-blocking
exception.

### Fixes
- **Linux PPM package downloads now carry the R-shaped User-Agent.**
  v0.3.2 set the UA on the index fetch (which correctly returned binary
  URLs) but not on the per-package tarball downloads. PPM serves source
  vs. binary at the same URL based on UA — without it on the download,
  every "binary" package was actually a source tarball that
  `install_binary_package` extracted as if it had pre-compiled `.so`
  files. Threaded a `user_agent` field through `DownloadSpec` and
  `download_one`; sync sets it for any URL containing `/__linux__/`.
- **Bioconductor packages on Linux no longer enter the binary path.**
  v0.3.2 fetched `bioconductor.org/packages/<release>/bioc/src/contrib/PACKAGES.gz`
  on Linux and registered those URLs in the binary index — but
  Bioconductor doesn't serve Linux binaries, so the tarballs at those
  URLs are sources. They got installed as binaries → unloadable. Now
  guarded with `!info.is_linux` so Bioc on Linux falls through to
  source install (same path as before #55).
- **Linux UA uses the project's actual R minor instead of a hardcoded
  `4.5.3`.** Future-proof against PPM tightening its UA sniffing.

### Tests
- New `ppm_codename_rhel_centos_naming_discontinuity` pins the
  rhel-7/8 → centos7/8 / rhel-9 → rhel9 mapping (the asymmetry was an
  unsigned cliff in the table).
- New `linux_user_agent_uses_r_minor_not_hardcoded` asserts both arch
  variants (x86_64, aarch64) get the right UA from the wired-through
  `r_minor`.

## v0.3.2 (2026-04-30)

Linux gets pre-built binary packages. The platform-support table no
longer shows "-" for the Linux rows.

### Features
- **Linux PPM binary packages (#55)**: `uvr sync` now fetches pre-compiled
  binary packages from Posit Package Manager on supported Linux distros
  (Ubuntu 20.04 / 22.04 / 24.04, Debian 11 / 12, RHEL/CentOS 7 / 8 / 9,
  openSUSE 15.4 / 15.5). Same `__linux__/<codename>/latest` URL space the
  R `install.packages()` setup wizard recommends; uvr injects the User-Agent
  PPM uses to route binary vs. source. Falls back to source for distros
  not on PPM (Alpine, Arch, NixOS, etc.). `uvr doctor` now reports the
  detected codename instead of the prior "source-only" line, and the
  README platform-support table reflects the new coverage.

## v0.3.1 (2026-04-30)

Hotfix-eligible release: closes the macOS R 4.6 byte-compile bug that
v0.3.0 shipped as a known issue, plus three smaller items that landed
together. Per the batched-cadence rule (#69), this tag is allowed under
the install-blocking-bug exception (R 4.6 source-package installs were
fully broken on macOS in v0.3.0).

### Features
- **`uvr r install --distribution <SLUG>`** — manual override for the
  Posit CDN distro slug (e.g. `ubuntu-2204`, `debian-12`, `rhel-9`).
  Useful on Ubuntu / Debian derivatives that aren't matched by
  `/etc/os-release` autodetection like PopOS or Manjaro (#54).
- **`uvr import -i / --input <FILE>`** — alternative spelling of the
  positional path argument, for symmetry with `uvr export -o <FILE>` (#71).

### Fixes
- **Positron-SSH spinner (#48)**: `UVR_PROGRESS=always` now actually
  shows the spinner on terminals that report not-a-TTY. Indicatif's
  default `ProgressDrawTarget::stderr()` runs its own `is_terminal()`
  check and silently drops draws even when our env-var path approved
  drawing — fix uses `ProgressDrawTarget::term()` to write through
  `console::Term` unconditionally when force-on is requested.
- **macOS R 4.6 source-package installs**: previously the v0.3.0 known-issue
  ("missing value where TRUE/FALSE needed" in `tools::makeLazyLoading`).
  Root cause: CRAN's R 4.6 build records two different framework prefixes
  in `bin/R` — Versions-prefixed for `R_HOME_DIR` and the bare
  `/Library/Frameworks/R.framework/Resources` path for `R_SHARE_DIR` /
  `R_INCLUDE_DIR` / `R_DOC_DIR`. Our `patch_text_files` pass only
  rewrote the prefix it extracted from `R_HOME_DIR`, so `R.home("share")`
  resolved to `/Library/Frameworks/R.framework/Resources/share` (which
  doesn't exist in our copy). `nspackloader.R` lookup returned NA file
  size, the comparison evaluated to NA, and `if (NA) ... else ...`
  bombed. Fix: also patch the bare `/Library/Frameworks/R.framework/Resources`
  prefix when it differs from the extracted `R_HOME_DIR`. Closes the
  v0.3.0 known issue.

## v0.3.0 (2026-04-30)

First batched-cadence release per #69. Wraps everything since v0.2.20: the
B-Nilson UX papercut sweep, the `uvr upgrade` command from v0.2.20, the
Ubuntu / Linux install fixes, and the alpine / Remotes / IDE-config /
companion 0.1.2 batch from this iteration. Companion R package bumps to
**0.1.2**.

### Features
- **`uvr init <name>`** creates a new directory and initializes inside it,
  matching `uv init`'s behavior (#56). `uvr init --here [<name>]` keeps the
  old in-place behavior with optional name override.
- **R companion package 0.1.2** — adds `update_pkgs()` (uvr-r #2), a thin
  wrapper around `lock(upgrade = TRUE)` followed by `sync()`.
- **`.vscode/settings.json` covers more keys** (#62, #50): `positron.r.customRootFolders`
  exposes every uvr-managed R install to Positron's picker; `r.rterm.<os>`
  and `r.rpath.<os>` are written for the vanilla VSCode R extension. When
  there's no `.r-version` pin, settings still bind to whatever R uvr would
  use system-wide instead of leaving the file unwritten.

### Fixes
- **Linux sysreqs (#30, pat-s)**: rule lookup now matches a host's full
  `VERSION_ID` *and* a `major.minor` truncation. Alpine 3.23.4 reports
  `3.23.4` in `/etc/os-release` but rules key on `3.23` — without the
  truncation a 3.23.4 host got zero rule hits despite the rules covering
  3.23.
- **DESCRIPTION Remotes parser (#68, B-Nilson)**: `Remotes: nbafrank/uvr-r`
  paired with a `Suggests: uvr` entry now binds to the `uvr` dev-dep
  instead of inserting a new `uvr-r` runtime dep. URL-derived names are
  tried first; on no match, common R companion suffixes (`-r`, `_r`, `.r`
  and uppercase) are stripped before giving up.
- **Ubuntu / Linux**: `R CMD INSTALL` (used for the companion package and
  source-built dependencies) now skips the user/project `.Rprofile` via
  `R_PROFILE_USER=/dev/null`. Previously a leftover `source("renv/activate.R")`
  in a project's `.Rprofile` would abort R startup and the companion would
  fail to install with a confusing "cannot open the connection" error.
- **Ubuntu / Linux**: `uvr r install` pre-flights `ar` (binutils) and `tar`
  on PATH. Missing tools now produce an actionable "install binutils"
  message instead of the opaque "I/O error: No such file or directory".
- **Ubuntu / Linux**: `uvr r list --all` now returns the current-major
  R 4.x release list. Was scraping `/src/base/` (which lists R-1/R-2/R-3/R-4
  subdirs, not tarballs) and returning an empty list.
- **#70 follow-up**: cross-R-minor wipe guard moved out of the wipe
- **Ubuntu / Linux**: `R CMD INSTALL` (used for the companion package and
  source-built dependencies) now skips the user/project `.Rprofile` via
  `R_PROFILE_USER=/dev/null`. Previously a leftover `source("renv/activate.R")`
  in a project's `.Rprofile` would abort R startup and the companion would
  fail to install with a confusing "cannot open the connection" error.
- **Ubuntu / Linux**: `uvr r install` pre-flights `ar` (binutils) and `tar`
  on PATH. Missing tools now produce an actionable "install binutils"
  message instead of the opaque "I/O error: No such file or directory".
- **Ubuntu / Linux**: `uvr r list --all` now returns the current-major
  R 4.x release list. Was scraping `/src/base/` (which lists R-1/R-2/R-3/R-4
  subdirs, not tarballs) and returning an empty list.
- **#70 follow-up**: cross-R-minor wipe guard moved out of the wipe
  conditional. A library already at the resolved R minor (no wipe) but
  invoked from a calling R session on a different minor was still
  installing packages the calling session couldn't load. Now bails
  unconditionally when calling R minor differs from resolved R minor.
- **#65**: `.gitignore` and `.Rbuildignore` writers compare line-by-line
  (leading-slash insensitive for gitignore) so existing entries don't get
  duplicated.
- **#61**: ASCII fallback for the bullet separator is now `-` instead of
  `.`, so "74 cached - 61 binary" reads as a separator list, not three
  sentences.
- **#60**: drop the "uvr R companion package installed" line from the
  user-facing output (demoted to debug — visible under `-v`).
- **#59**: `.Rprofile` now reports "0 of N package(s) installed, run
  uvr::sync()" when the project library hasn't been created yet but the
  lockfile exists.
- `find_r_binary` validates pin and constraint paths via `query_r_version`
  (not just the no-pin fallback). A broken pinned R install now surfaces
  "install at <path> is broken — reinstall" instead of a cryptic
  downstream error.
- macOS install patch: warn when `otool` or `codesign` are missing instead
  of silently no-op'ing — silent failure on a container with no Xcode CLT
  was leaving users chasing a SIGKILL.
- `find_r_binary`'s broken-install fallback now also kicks in for the
  `[project] r_version` constraint path, in version-descending order.

### Internal
- Document `COMPANION_HASH`'s provenance in `sync.rs` — it's the SHA-256
  of the `/repos/<owner>/<repo>/tarball/<sha>` API output, not the
  `/archive/<sha>.tar.gz` archive.

### Known issues
- **macOS R 4.6 + source package installs**: byte-compile / lazy-load step
  in `R CMD INSTALL` errors with "missing value where TRUE/FALSE needed"
  on the patched 4.6 install. R 4.5.x is unaffected. Likely interaction
  between `patch_r_executables`'s ad-hoc resign and R 4.6's lazy-loader.
  Workaround: pin `.r-version` to 4.5.3 for now, or wait for a follow-up
  release that diagnoses the patch interaction.

## v0.2.10 – v0.2.20 (2026-04-23 → 2026-04-29)

A two-week cluster of releases driven by issue triage. Going forward,
fixes will batch into weekly releases instead of shipping per-commit
(per #69 / @pat-s feedback). This section is the consolidated wrap-up
of that cluster — read this instead of clicking through 11 tags.

### Features
- **`uvr upgrade`** (alias `uvr self-update`) — checks GitHub releases and
  installs the latest binary in place; `--check` reports availability
  without downloading.
- **`uvr.toml` config**: `--timeout <DURATION>` flag on `uvr add` / `uvr sync`
  (also `UVR_INSTALL_TIMEOUT` env), default 30 minutes per package.
- **`UVR_PROGRESS=always`** escape hatch for environments where TTY detection
  is wrong (e.g. Positron-SSH).
- **R companion package 0.1.1** — `update_uvr()` updates both the R package
  and the CLI binary in one call.
- **Clap colored help** — `--help` output now picks up the same palette as
  the rest of uvr's output.

### Fixes — install + R version management
- **macOS Sonoma URL (#51)**: `uvr r install` now uses `sonoma-arm64` /
  `sonoma-x86_64` on Darwin ≥14, with a `big-sur-*` fallback for older R
  versions not yet rebuilt for Sonoma. R 4.6 is sonoma-only; this unblocks
  it for Sonoma users.
- **macOS R 4.6 SIGKILL on startup**: CRAN ships R 4.6 with hardened-runtime
  signing, which silently strips `DYLD_LIBRARY_PATH` and made our managed
  installs unloadable. The installer now patches `bin/exec/R`'s framework
  load commands to point at our `lib/libR.dylib` and re-signs ad-hoc
  (clearing the runtime flag). Existing broken installs auto-repair on the
  next `uvr sync`.
- **Windows registry pollution (#49)**: `uvr r install` passes
  `/MERGETASKS=!recordversion` to the R Inno Setup installer so it no
  longer clobbers RStudio's default-R selection.
- **R-version pin enforcement (#63, #64, #70)**: every library-affecting
  command warns loudly when the active R doesn't match the pin —
  including the case where uvr is invoked from inside an R session
  (`R_HOME` env) whose minor differs from the pin. Sync's wipe-and-rebuild
  refuses to proceed when the calling R can't load the result.
- **R version sentinel in the project library (#66)**: `.uvr/library/.uvr-r-version`
  records the R minor that populated the library. Mismatch on subsequent
  sync triggers a wipe-and-reinstall, catching the "lockfile already
  reflects the new R but library doesn't" case the previous wipe condition
  missed.

### Fixes — install reliability + cancellation
- **Stale `00LOCK-<pkg>/` cleanup (#52)**: every install failure path
  (timeout, non-zero exit, parse error, Ctrl+C) removes the lockdir before
  returning. Wedged installs no longer block subsequent syncs.
- **Per-package install timeout (#52)**: defaults to 30 minutes; override
  via `--timeout <DURATION>` or `UVR_INSTALL_TIMEOUT`. On expiry uvr SIGTERMs
  the `R CMD INSTALL` child and surfaces a clear error.
- **Ctrl+C interrupt (#58)**: SIGINT (or Ctrl+C on Windows) now cleanly
  kills the in-flight `R CMD INSTALL`, removes its 00LOCK dir, and exits
  130. Process-tree-aware on Windows via `taskkill /F /T`.
- **`find_r_binary` validates candidates**: a broken managed R install no
  longer captures every uvr command. We probe via `query_r_version` in
  version-descending order and skip ones that don't respond.
- **Companion package install was unloadable (#43)**: was extracting the
  GitHub tarball directly into the library, producing a source-package
  layout R couldn't load. Now uses `R CMD INSTALL` and verifies
  `Meta/package.rds` exists post-install.
- **Positron R interpreter discovery (#50)**: `init` writes
  `positron.r.customBinaries` so Positron actually finds the uvr-managed
  R, not just `interpreters.default` which silently no-op'd.

### Fixes — error messages / UX
- **R install error on 404 (#51)**: instead of bare 404, scrape the CRAN
  directory listing and tell the user "Latest available for your platform:
  4.5.3."
- **Older package URL fallback (#46)**: `download_one` retries via the CRAN
  Archive when `src/contrib` 404s for an older package version.
- **Softer P3M binary-fallback message**: "no P3M binary for this R minor,
  compiling from source" at info level (was a scary `WARN` for an
  expected-and-fine condition).
- **Quickstart order in README (#42)**: `uvr init` then `cd`, not the
  reverse.

### Internal
- **Sonoma vs Big Sur mirror dispatching** is encapsulated in `macos_arm64_dir()`
  / `macos_x86_64_dir()` with a cached `macos_major_version()` to avoid
  repeated `sw_vers` calls.
- **Process-global SIGINT registry** (`uvr_core::signal`) tracks active
  installs so the Ctrl+C handler can reach into running children even
  across the async/sync boundary.
- **R-pin warning** moved into `commands::util::warn_r_pin_mismatch` and
  dispatched from a single match in `main.rs`.
