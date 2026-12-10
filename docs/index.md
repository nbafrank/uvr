# uvr

A fast R package and project manager, written in Rust.

uvr brings uv-style project management to R: a `uvr.toml` manifest, a reproducible `uvr.lock` lockfile, and a per-project isolated library. Packages install from pre-built [P3M](https://packagemanager.posit.co/) binaries by default, with fallback to CRAN source. R versions are managed per project, with no `sudo` required.

```console
$ uvr init my-analysis
$ cd my-analysis
$ uvr add ggplot2 dplyr tidymodels
$ uvr sync
$ uvr run analysis.R
```

## Highlights

- **Fast**: parallel downloads, native binary extraction, no R process overhead.
- **Reproducible**: `uvr.lock` is the source of truth; `uvr sync` is idempotent.
- **Project-isolated**: every project gets its own `.uvr/library/`, never touching system R.
- **R version management**: `uvr r install 4.4.2`, `uvr r use ">=4.3"`, `uvr r pin 4.4.2`.
- **CRAN, Bioconductor and git**: `uvr add DESeq2 --bioc`, `uvr add user/repo@main`.
- **Standalone scripts**: dependencies in a `# /// script` header, `uvr run script.R` anywhere.
- **CI-ready**: `uvr sync --frozen` fails fast when the lockfile is stale.
- **Cross-platform**: macOS, Linux and Windows.

## Where to go next

- [Install uvr](getting-started/installation.md) and take the [first steps](getting-started/first-steps.md).
- Read the [guides](guides/scripts.md) for scripts, CI and moving from renv.
- Look up commands, settings and environment variables in the [reference](reference/cli.md).
- See [why uvr exists](rationale.md) and how it compares to renv, pak, rv and rig.
