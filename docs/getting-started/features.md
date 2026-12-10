# Features

uvr covers the whole R workflow, from installing R to reproducible installs in CI.

## Projects

Declare dependencies in `uvr.toml`, lock them in `uvr.lock`, and install them into an isolated library per project: `uvr init`, `uvr add`, `uvr sync`, `uvr run`.

See [Projects](../concepts/projects.md) and [Resolution](../concepts/resolution.md).

## Scripts

Declare a script's dependencies in a `# /// script` header and run it anywhere with `uvr run`, no project needed.

See [Running scripts](../guides/scripts.md).

## R versions

Install portable R builds without admin rights, and select one per project: `uvr r install`, `uvr r use`, `uvr r pin`.

See [R versions](../concepts/r-versions.md).

## Package sources

CRAN, Bioconductor, GitHub, GitLab, Forgejo, any git host, source tarballs at a URL, local directories, and private CRAN-like repositories.

See [Projects](../concepts/projects.md) and [Authentication](../concepts/authentication.md).

## CI

`uvr sync --frozen` fails when the lockfile is stale, and `--unattended` leaves the checkout untouched.

See [Using uvr in CI](../guides/ci.md).

## Shell integration

Activate a project so a plain `R` uses it, and generate shell completions.

See [Shell activation](../concepts/activation.md).

## renv interoperability

Import `renv.lock` files and export to them.

See [Migrating from renv](../guides/migrating-from-renv.md).
