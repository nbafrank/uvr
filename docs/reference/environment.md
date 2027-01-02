# Environment variables

Boolean switches accept `1`, `true` or `yes`. An empty value counts as not set.

## Installation and storage

| Variable | Description |
|---|---|
| `UVR_INSTALL_DIR` | Where the standalone installer puts the `uvr` binary. Defaults to `~/.local/bin`. |
| `UVR_VERSION` | Version the standalone installer installs. Defaults to the latest release. |
| `UVR_CACHE_DIR` | Download cache directory. Defaults to `~/.uvr/cache/`. |
| `UVR_PACKAGES_DIR` | Cache of extracted, installed packages. Defaults to `~/.uvr/packages/`. |
| `UVR_R_INSTALL_DIR` | Where `uvr r install` puts R versions. Defaults to `~/.uvr/r-versions/`. |
| `UVR_LIBRARY` | Project library to use in place of `.uvr/library/`, for installs and for every command that reads the library. The `--library` option takes precedence. |

## Installing packages

| Variable | Description |
|---|---|
| `UVR_REPOS` | Comma-separated CRAN-like repository URLs, used before any `[[sources]]` in `uvr.toml`. Each is named after its host. |
| `UVR_NO_BINARY` | Build every package from source. Same as `--no-binary`. |
| `UVR_IGNORE_CACHE` | Download again instead of using the cache. Same as `--ignore-cache`. |
| `UVR_INSTALL_TIMEOUT` | Time limit for installing one package, such as `30m`, `2h`, `90s` or a number of seconds. Defaults to 30 minutes. |
| `UVR_INSTALL_SYSREQS` | On Linux, install missing system dependencies. Same as `--install-system-deps`. See [System dependencies](../concepts/system-dependencies.md). |
| `UVR_SYSREQS_OVERRIDES` | Path to a TOML file of installed alternatives for system packages, for distributions where the catalog's package name does not apply. |
| `UVR_NO_COMPANION` | Do not install the uvr companion R package. Same as `--no-companion`. |
| `UVR_UNATTENDED` | CI mode: skip the companion package, IDE config and every write to the working tree. Same as `--unattended`. See [Using uvr in CI](../guides/ci.md). |
| `UVR_R_DOWNLOADS` | `auto` (default) or `never`. With `never`, `uvr run` fails instead of downloading the R a script header asks for. |

## Running R

| Variable | Description |
|---|---|
| `UVR_EXTRA_LIBS` | Extra R library paths for `uvr run` and activation, appended to the search path. Separated by `:` (`;` on Windows). |
| `UVR_USER_ENVIRON` | Read `~/.Renviron` in `uvr run` and activated shells. See [The user's `.Renviron`](../concepts/activation.md#the-users-renviron). |
| `UVR_USER_PROFILE` | Read `~/.Rprofile` (or `R_PROFILE_USER`) where uvr would skip it. See [The user's `.Rprofile`](../concepts/activation.md#the-users-rprofile). |
| `UVR_ACTIVATE_PROMPT` | `1` or `0`: show the project name in the prompt of an activated shell. Overrides `[activate] prompt`. |
| `UVR_PROJECT` | Set by uvr in an activated shell. Not read from the environment. |

## Authentication

See [Authentication](../concepts/authentication.md) for how names are formed and where credentials are sent.

| Variable | Description |
|---|---|
| `UVR_REPO_TOKEN_<NAME>` | Bearer token for the `[[sources]]` repository `<NAME>`. |
| `UVR_REPO_USER_<NAME>`, `UVR_REPO_PASSWORD_<NAME>` | HTTP basic auth for the repository `<NAME>`. |
| `UVR_REPO_HOST_<NAME>` | Host that the repository `<NAME>` credentials may be sent to. |
| `GITHUB_PAT`, `GITHUB_TOKEN` | GitHub token, in that order. |
| `UVR_GITLAB_TOKEN_<HOST>`, `UVR_GITLAB_TOKEN` | GitLab token; the second only for `gitlab.com`. |
| `UVR_FORGEJO_TOKEN_<HOST>`, `UVR_FORGEJO_TOKEN` | Forgejo token; the second only for `codeberg.org`. |
| `UVR_GIT_TOKEN_<HOST>`, `UVR_GIT_USER_<HOST>` | Token and user name for a `git::` host. |
| `NETRC` | Path of the netrc file. Defaults to `~/.netrc`. |

## Output

| Variable | Description |
|---|---|
| `UVR_PROGRESS` | `always` (or `1`, `true`) draws progress bars even without a terminal; `never` (or `0`, `false`) hides them. Detects a terminal by default. |
| `UVR_ASCII` | Set to any value to use ASCII instead of Unicode for status symbols, progress bars and trees. Already the default when stderr is not a terminal or color is off. |
| `NO_COLOR` | Turn off colored output. |
