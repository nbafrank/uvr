# Projects

```
my-project/
├── uvr.toml          # manifest (commit this)
├── uvr.lock          # lockfile (commit this)
├── .r-version        # optional exact R pin (commit this)
└── .uvr/
    └── library/      # isolated package library (.gitignore this)
```

## `uvr.toml`

```toml
[project]
name = "my-project"
r_version = ">=4.3.0"

[dependencies]
ggplot2 = ">=3.0.0"
dplyr = "*"
DESeq2 = { bioc = true }
myPkg = { git = "user/repo", rev = "main" }
nestedPkg = { git = "user/monorepo", rev = "main", subdirectory = "packages/nestedPkg" }
anyPkg = { git = "git::https://git.example.com/team/anyPkg.git", rev = "v1.0" }
tarPkg = { url = "https://example.org/builds/tarPkg_1.2.0.tar.gz" }
mypkg = { path = "../mypkg" }

[dev-dependencies]
testthat = "*"
```

`system_requirements` (optional, under `[project]`) lists the project's own
system libraries in the format of a DESCRIPTION `SystemRequirements` field,
for example `system_requirements = "GDAL (>= 2.2.3), PROJ, GEOS"`. See
[System dependencies](system-dependencies.md).

`r_version` takes a requirement (`">=4.3.0"`, `"^4.5"`, `"==4.5.3"`) or a bare
version, which pins R like `.r-version` does: `"4.5.3"` selects exactly R
4.5.3, and `"4.5"` selects the newest installed 4.5.x.

A `url` dependency is a source package tarball (`.tar.gz` or `.tgz`) at a fixed
URL, such as an internal build artifact or an archived release. `uvr lock`
downloads it, checks that it is an R source package (not a built binary), and
records its `sha256` in `uvr.lock`. If the file at that URL changes later,
`uvr sync` stops with a checksum error; run `uvr lock` to accept the change.
After re-locking, sync reinstalls changed content even if `Version:` is unchanged.
Installed packages and cached builds are reused only when their URL and checksum
match the lock; older unmarked installs are rebuilt once. `sync --frozen` rejects
a changed checksum without updating the lock.
The entry name must match the tarball's DESCRIPTION `Package:` field. uvr sends
no credentials for these downloads.

A `path` is relative to `uvr.toml` (or absolute). `uvr add` needs explicit
path syntax (`./x`, `../x`, `/x`), so a bare name stays a CRAN or GitHub spec.
`uvr sync` rebuilds a path package from its directory on every run, so edits
arrive without a version bump. The lockfile records only the path and the
DESCRIPTION version, so it installs only where that directory exists, and
`uvr sync --frozen` warns about it.

Generated or imported git entries may also carry `exact = true`, which preserves an explicit DESCRIPTION `PackageName=` alias and requires the fetched DESCRIPTION `Package:` field to match the manifest dependency name.

## Packages from any git host

`git::` names a package by the clone URL of its repository, so it works for any git host: Bitbucket, a self-hosted GitLab or Gitea, or a company git server. uvr runs the `git` program for these packages. `uvr doctor` shows whether git is installed.

```sh
uvr add git::https://git.example.com/team/anyPkg.git@v1.0   # a tag, a branch, or a full commit SHA
uvr add git::git@bitbucket.org:team/anyPkg.git              # ssh; no ref = the default branch
```

- uvr accepts `https://`, `ssh://` and `user@host:path` URLs. It also accepts `http://` and `file://` URLs, with a warning: `http` has no transport security, and a `file` path works only on your machine. A URL must not contain credentials (see [Authentication](authentication.md#git-repositories)).
- `uvr lock` records the commit (`checksum = "git:<sha>"`). `uvr sync` installs that commit from source, and never a binary package of the same name. The commit stays in the download cache, so uvr fetches it only once.
- To pin a commit, give its full SHA. The host lists branches and tags, so uvr cannot find an abbreviated SHA.
- The host must let git fetch a commit by its SHA (git protocol v2). GitHub, GitLab, Bitbucket and Codeberg do.
- Not supported yet: a package in a subdirectory (`#subdirectory=`), and `git::` entries in the `Remotes:` field of a package.

For `git::` dependencies, installed packages and cached builds must match the
locked clone URL and commit, even when the package version is unchanged. Older
unmarked installs are rebuilt once. `sync --frozen` rejects a changed commit
without updating the lock.
