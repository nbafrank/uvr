# Authentication

## Package repositories

A `[[sources]]` entry adds a CRAN-like repository (for example, a private Posit Package Manager or an internal mirror). `uvr.toml` names the repository. It never holds the secret: uvr reads the credential from the environment, keyed by the repository name.

```toml
[[sources]]
name = "internal-ppm"
url = "https://ppm.corp.example/cran/latest"
```

```sh
export UVR_REPO_TOKEN_INTERNAL_PPM=...        # sent as "Authorization: Bearer ..."
# or HTTP basic auth:
export UVR_REPO_USER_INTERNAL_PPM=alice
export UVR_REPO_PASSWORD_INTERNAL_PPM=...
```

- `<NAME>` is the source `name` with any `:port` suffix removed, in upper case, and with each character that is not a letter or digit changed to `_` (`internal-ppm` → `INTERNAL_PPM`). For `uvr add --source <url>` and `UVR_REPOS`, the name is the URL host (`ppm.corp.example:8443` → `PPM_CORP_EXAMPLE`).
- If the token is set, uvr uses it and ignores the user and password. uvr removes spaces at the start and end of each value. An empty value counts as not set.
- **Pin the host.** The variables are keyed by the repository name, and a project you clone chooses its own names and URLs. Set `UVR_REPO_HOST_<NAME>` to the repository's host, and uvr sends the variables only to URLs on that host:

  ```sh
  export UVR_REPO_HOST_INTERNAL_PPM=ppm.corp.example   # or ppm.corp.example:8443 to pin the port too
  ```

  A `uvr.toml` that points `internal-ppm` at another host then gets nothing from these variables, and uvr warns. Without the pin, any project that uses the name `internal-ppm` gets the credential. `~/.netrc` entries are keyed by host already.
- uvr sends the credential with the index (`PACKAGES.gz`) request and with each package download, but only to URLs under the source `url`. When a redirect goes to a different host or port, uvr does not send it. uvr never shows it in output (`-v` included), and does not pass it to `R CMD INSTALL`.
- If none of these variables is set, uvr uses the `~/.netrc` entry for the repository host, with HTTP basic auth:

  ```
  machine ppm.corp.example
    login alice
    password ...
  ```

  - uvr reads the file in `NETRC` if it is set. On Windows, uvr reads `%USERPROFILE%\_netrc` when there is no `.netrc`.
  - `machine` is the host name only. It never includes a port, so an entry applies to all ports on that host.
  - uvr does not use a `default` entry, because it would send the same credential to every repository and git host.
  - On Unix, if the file gives any access to users other than you (for example, mode `644` or `640`), uvr shows a warning and does not use the file. The run continues. To fix this, run `chmod 600 ~/.netrc`.
  - Git hosts also use `~/.netrc`. See [Git repositories](#git-repositories).
- A `401` or `403` response gives an error that names the repository and the variables or netrc entry to set.
- Credentials written into the URL (`https://user:pass@host/...`) still work, and uvr hides them in its output. But they are also saved in `uvr.lock`, so use the variables. `uvr add --source` does not accept such a URL.

## Git repositories

For git dependencies, uvr uses the first of these variables that is set as the access token:

| Host | Variables, in order |
|---|---|
| GitHub | `GITHUB_PAT`, `GITHUB_TOKEN` |
| GitLab | `UVR_GITLAB_TOKEN_<HOST>`, then `UVR_GITLAB_TOKEN` for `gitlab.com` only |
| Forgejo | `UVR_FORGEJO_TOKEN_<HOST>`, then `UVR_FORGEJO_TOKEN` for `codeberg.org` only |
| Any other host (`git::`) | `UVR_GIT_TOKEN_<HOST>` |

- `<HOST>` is the host name without its port, in capitals, with each `.` written as `_` and each `-` written as `__`: `git.local:3000` → `GIT_LOCAL`, `my-gitlab.example` → `MY__GITLAB_EXAMPLE`. One variable name matches exactly one host, so a project that names a lookalike host (`git-corp.com` for `git.corp.com`) cannot get your token. A host name with other characters (an IPv6 address, `_`) has no variable; use `~/.netrc`.
- `UVR_GITLAB_TOKEN` and `UVR_FORGEJO_TOKEN` go only to `gitlab.com` and `codeberg.org`. Every other host is named by the dependency, so a cloned project could otherwise collect the token by naming a host of its own. For a self-hosted instance, set its own `<HOST>` variable. uvr warns when one of these variables is set but not used for a host.
- If none of these variables is set, uvr uses the `password` of the `~/.netrc` entry for the host (for GitHub, `machine github.com`). The password must be an access token, not your account password.
- uvr sends the token with the API requests, the `DESCRIPTION` request and the tarball download (GitHub and GitLab: `Authorization: Bearer`, Forgejo: `Authorization: token`). uvr sends it only to that host: for GitHub, `api.github.com` and `raw.githubusercontent.com`. uvr never sends it to CRAN, P3M, a `[[sources]]` repository, or a different git host.
- If a host refuses a netrc password (`401`, or `404` from `raw.githubusercontent.com`), uvr shows a warning and does not use that entry again in the same run. uvr then continues without credentials, so public repositories still work. uvr never ignores a token from a variable: if the host refuses it, uvr stops with an error.
- For a `git::` dependency, git servers take HTTP basic auth, so uvr sends the token as the password. The user name is `UVR_GIT_USER_<HOST>`, or `x-token-auth` if that is not set (Bitbucket Cloud access tokens need that name; GitLab accepts any name). From `~/.netrc`, uvr uses the `login` and `password` of the entry. uvr gives the header to git in `GIT_CONFIG_*` environment variables, which need git 2.31 or later, and never on the command line. git sends it only to the `https://` origin of the URL. There is no variable for all `git::` hosts, because it would send one token to every host that a dependency names.
- If uvr has no token for a `git::` host, git uses its own credential helpers. For `ssh://` and `user@host:path` URLs, git uses your ssh keys and agent, and uvr sends nothing. uvr turns off the terminal prompts of git, so a private repository without credentials fails instead of waiting for input.
