# uvr <img src="r-package/man/figures/logo.png" align="right" height="139" alt="uvr hex logo" />

[![CI](https://github.com/nbafrank/uvr/actions/workflows/ci.yml/badge.svg)](https://github.com/nbafrank/uvr/actions)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)
[![Built with Rust](https://img.shields.io/badge/built%20with-Rust-orange.svg)](https://www.rust-lang.org/)

A fast R package and project manager, written in Rust.

<!-- BENCH:START - auto-updated by benchmarks/update-readme.sh -->
Install wall time (empty library, index caches warm). All tools use P3M as CRAN mirror. Median of 5 runs on Apple Silicon (arm64), R 4.6.0, uvr 0.4.6. pak was not installed on the bench machine for this run; container numbers including pak are on the [website](https://nbafrank.github.io/uvr/).

| Scenario | Packages | uvr sync | renv | install.packages |
|----------|----------|----------|------|------------------|
| jsonlite  | 1        | **0.52s**  | 0.56s  | 2.95s              |
| ggplot2   | 17       | **0.51s**  | 0.61s  | 5.1s               |
| tidyverse | 100      | **0.57s**  | 0.81s  | 14.92s             |
<!-- BENCH:END -->

_uvr pre-resolves dependencies into a lockfile; only `uvr sync` is timed. See [Benchmarks](docs/guide.md#benchmarks) to reproduce._

## Highlights

- A single tool for the whole R workflow: a `uvr.toml` manifest, a reproducible `uvr.lock` lockfile, and a per-project isolated library.
- **Fast**: parallel downloads and pre-built [P3M](https://packagemanager.posit.co/) binaries, with fallback to CRAN source.
- Packages from [CRAN, Bioconductor, GitHub and any git host](#projects).
- [Runs scripts](#scripts) that declare their own dependencies in a `# /// script` header, outside any project.
- [Installs and manages](#r-versions) R versions per project, with no `sudo` or admin rights.
- [Imports and exports](#renv-interoperability) `renv.lock` files.
- CI-ready: `uvr sync --frozen` fails fast when the lockfile is stale.
- Single static binary, installable without R, Python or Rust.
- Supports macOS, Linux and Windows.

## Installation

Install uvr with the standalone installers:

```sh
# On macOS and Linux.
curl -fsSL https://raw.githubusercontent.com/nbafrank/uvr/main/install.sh | sh
```

```powershell
# On Windows.
irm https://raw.githubusercontent.com/nbafrank/uvr/main/install.ps1 | iex
```

The installer verifies the SHA256 checksum and installs to `~/.local/bin` (override with `UVR_INSTALL_DIR`).

From R, with the companion package:

```r
pak::pak("nbafrank/uvr-r")
uvr::install_uvr()
```

Update uvr to the latest release:

```sh
uvr upgrade
```

See the [guide](docs/guide.md#installation) for manual downloads, the Arch Linux (AUR) packages, and building from source.

## Documentation

The [uvr guide](docs/guide.md) covers every command and configuration option. The project website is at [nbafrank.github.io/uvr](https://nbafrank.github.io/uvr/).

Additionally, the command line reference documentation can be viewed with `uvr help`.

## Features

### Projects

uvr manages project dependencies and R versions, with a lockfile and an isolated library:

```console
$ mkdir my-analysis && cd my-analysis
$ uvr init --r-version ">=4.3.0"

$ uvr add ggplot2 dplyr
$ uvr add DESeq2 --bioc
$ uvr add user/repo@main

$ uvr sync          # installs from the lockfile, idempotent
$ uvr run analysis.R
$ uvr tree
```

See the [project layout](docs/guide.md#project-layout) and the [`uvr.toml` reference](docs/guide.md#uvrtoml) to get started.

### Scripts

uvr runs single-file scripts that declare their dependencies inline. Given an `analysis.R` that calls `cat(praise::praise(), "\n")`:

```console
$ uvr add jsonlite praise --script analysis.R
$ uvr run analysis.R
> Installing 2 package(s): 2 binary
v Installed 2 package(s) in 1.75s
You are epic!
```

See the [standalone scripts](docs/guide.md#standalone-scripts) section of the guide.

### R versions

uvr installs portable R builds and selects one per project:

```console
$ uvr r install 4.4.2
$ uvr r list --all
$ uvr r use ">=4.3.0"   # constraint in uvr.toml
$ uvr r pin 4.4.2       # exact version in .r-version
```

See [R version management](docs/guide.md#r-version-management).

### The R companion package

Prefer the R console? The [`uvr` R package](https://github.com/nbafrank/uvr-r) wraps the CLI for R, RStudio and Positron:

```r
library(uvr)
init()                # uvr init
add("ggplot2")        # uvr add ggplot2
sync()                # uvr sync
run("analysis.R")     # uvr run analysis.R
```

### renv interoperability

uvr reads and writes `renv.lock` files, to move an existing project or share with renv users:

```console
$ uvr import --lock          # renv.lock -> uvr.toml + uvr.lock, then install
$ uvr export -o renv.lock    # uvr.lock -> renv.lock
```

See the [command reference](docs/guide.md#commands).

## Contributing

Bug reports, feature requests and pull requests are welcome on the [issue tracker](https://github.com/nbafrank/uvr/issues).

## FAQ

### How does uvr compare to renv, pak, rv and rig?

uvr combines what those tools do separately (lockfiles, fast binary installs, R version management) in one tool with one config file. See the [rationale and feature matrix](docs/guide.md#rationale).

### What platforms does uvr support?

macOS (Apple Silicon and Intel), Linux (x86-64 and ARM64, glibc 2.34+ or musl) and Windows x86-64. See [platform support](docs/guide.md#platform-support).

### Does uvr need admin rights?

No. uvr installs to your home directory, and R versions go to `~/.uvr/r-versions/` from relocatable builds.

## Acknowledgements

uvr follows the design of [uv](https://github.com/astral-sh/uv). It installs packages from [Posit Package Manager](https://packagemanager.posit.co/), R from [rstudio/r-builds](https://github.com/rstudio/r-builds), and resolves system requirements with [r-system-requirements](https://github.com/rstudio/r-system-requirements).

uvr is shaped by the people who use it and report back. Special thanks to:

- [@B-Nilson](https://github.com/B-Nilson) — a steady stream of field
  reports and requests that became core behavior: cache-preserving R
  switches (#85), filtered cache cleaning (#92), and more.
- [@bsirak](https://github.com/bsirak) — the trampoline and symlink
  integration RFC (#109).
- [@gdevenyi](https://github.com/gdevenyi) — a systematic 46-issue audit of
  the entire codebase (#127–#172), with file-and-line precision, that drove
  the v0.4.1 and v0.4.2 fix batches (and a code contribution on top).
- [@pat-s](https://github.com/pat-s) — the Alpine/musl system-requirements
  groundwork, and candid feedback that improved how this project is run.
- [@hongyuanjia](https://github.com/hongyuanjia) — suggested building on
  Posit's r-builds (#96), which became the foundation of the current R
  install backend.
- [@zorbax](https://github.com/zorbax) — the precise diagnosis of the macOS
  GNU-tar install failure (#125).

And to everyone who has filed an issue, tested a fix, or suggested a
direction — thank you; the last several releases were built from your
reports.

If uvr saves you time, you can support its development on [Ko-fi](https://ko-fi.com/nbafrank).

## License

uvr is licensed under the MIT license ([LICENSE](LICENSE)).
