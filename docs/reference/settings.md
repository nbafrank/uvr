# Settings

Every key uvr reads from `uvr.toml`. For a worked example, see [Projects](../concepts/projects.md#uvrtoml).

## `[project]`

| Key | Type | Description |
|---|---|---|
| `name` | string | Project name. Required. |
| `r_version` | string | R version requirement, such as `">=4.3.0"`, `"^4.5"` or `"==4.5.3"`. A bare version pins R: `"4.5.3"` selects exactly that release and `"4.5"` the newest installed 4.5.x. See [R versions](../concepts/r-versions.md). |
| `bioc_version` | string | Bioconductor release, such as `"3.18"`. When omitted, uvr picks the release that matches the active R version. |
| `description` | string | Free-text description. |
| `system_requirements` | string | The project's own system libraries, in the format of a DESCRIPTION `SystemRequirements` field, such as `"GDAL (>= 2.2.3), PROJ, GEOS"`. `uvr sync` and `uvr sysdeps` include them. `uvr init` copies the field from DESCRIPTION. See [System dependencies](../concepts/system-dependencies.md). |
| `bare` | boolean | Set by `uvr init --bare`. uvr then writes only `uvr.toml`, `.uvr/library/` and a `.gitignore`, and skips the `.Rprofile` block, activation scripts, IDE config and the companion package. Defaults to `false`. |

## `[dependencies]` and `[dev-dependencies]`

Each entry maps a package name to either a version requirement or a table.

```toml
[dependencies]
dplyr = "*"
ggplot2 = ">=3.0.0"
DESeq2 = { bioc = true }
myPkg = { git = "user/repo", rev = "main" }
```

| Key | Type | Description |
|---|---|---|
| `version` | string | Version requirement, as in the short form. |
| `bioc` | boolean | Install from Bioconductor. |
| `git` | string | Git source: `"user/repo"` (GitHub), `"gitlab::host/group/repo"`, `"forgejo::host/owner/repo"`, or `"git::<clone URL>"` for any git host. See [Packages from any git host](../concepts/projects.md#packages-from-any-git-host). |
| `rev` | string | Branch, tag or commit SHA of a `git` source. |
| `subdirectory` | string | Package directory inside a `git` repository. |
| `exact` | boolean | Require the fetched DESCRIPTION `Package:` field to match the entry name. Written by uvr for aliased `Remotes:` entries. |
| `url` | string | Source package tarball (`.tar.gz` or `.tgz`) at a fixed URL. Its sha256 is recorded in `uvr.lock`. |
| `path` | string | Local package directory, relative to `uvr.toml` or absolute. Rebuilt on every `uvr sync`. |

`[dev-dependencies]` takes the same forms.

## `[[sources]]`

Extra CRAN-like repositories. Credentials come from the environment, never from this file; see [Authentication](../concepts/authentication.md).

| Key | Type | Description |
|---|---|---|
| `name` | string | Repository name. Also names the credential variables, such as `UVR_REPO_TOKEN_<NAME>`. |
| `url` | string | Repository URL. |

## `[resolution]`

| Key | Type | Description |
|---|---|---|
| `strategy` | string | `"highest"` (default), `"lowest"` or `"lowest-direct"`. See [Resolution strategy](../concepts/resolution.md#resolution-strategy). |
| `exclude-newer` | string | Resolve CRAN packages as they were on this date (`YYYY-MM-DD`). See [Resolve as of a date](../concepts/resolution.md#resolve-as-of-a-date). |

## `[override-dependencies]`

Package name to exact version. The version replaces every requirement on that package. See [Overrides and constraints](../concepts/resolution.md#overrides-and-constraints).

## `[constraint-dependencies]`

Package name to version range that the package must also satisfy, if something pulls it in. Adds no dependency.

## `[activate]`

| Key | Type | Description |
|---|---|---|
| `prompt` | boolean | Show the project name in the shell prompt while activated. Defaults to `false`. `UVR_ACTIVATE_PROMPT` overrides it. See [Shell activation](../concepts/activation.md). |
