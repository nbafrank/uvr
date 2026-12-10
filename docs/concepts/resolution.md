# Resolution

## Resolution strategy

```toml
[resolution]
strategy = "lowest-direct"   # "highest" (default), "lowest", or "lowest-direct"
```

The strategy selects which end of each allowed version range uvr uses:

- `highest` (the default) uses the newest release.
- `lowest` uses the oldest release that each constraint allows, for all
  packages. Thus `ggplot2 = ">=3.4.0"` resolves to ggplot2 3.4.0, and you can
  test that floor. A package that no constraint limits resolves to its first
  CRAN release, which frequently does not build on a current R.
- `lowest-direct` uses the oldest release for the dependencies in `uvr.toml`,
  and the newest release for the packages that they pull in. Use this mode to
  check your own floors in CI.

`--resolution <strategy>` on `uvr lock`, `uvr add`, and `uvr update` overrides
the setting for one run. uvr does not store the override. The next resolution
(after a change to `uvr.toml`, such as `uvr add`, or with `uvr lock --upgrade`)
uses the `uvr.toml` setting again. Thus, to keep a strategy, write it in
`uvr.toml`. `uvr sync --frozen` compares the lockfile with `uvr.toml`, so a
change of the setting there makes the lockfile stale.

CRAN's package index lists only current releases. For the older releases,
uvr gets the metadata from [crandb](https://crandb.r-pkg.org) (METACRAN),
keeps it in `~/.uvr/cache/cran-history/`, and downloads the tarballs from the
CRAN archive. There are no P3M binaries for old releases, thus `uvr sync`
builds them from source. uvr does not use a release that needs a package that
is no longer on CRAN. Bioconductor packages and custom repositories resolve
from their index without change (a Bioconductor release has one version of
each package). Git dependencies stay at the commit that they name.

## Resolve as of a date

```toml
[resolution]
exclude-newer = "2024-01-01"   # YYYY-MM-DD
```

`exclude-newer` resolves CRAN packages as they were on that date, so that you
can reproduce an analysis as it was then. uvr reads the CRAN index from the
[Posit Package Manager](https://packagemanager.posit.co) snapshot for that day
(`https://packagemanager.posit.co/cran/<DATE>`), and records the date in
`uvr.lock` as `resolved_as_of`. `uvr sync` downloads the source tarballs and
the P3M binaries from the same snapshot. The first snapshot is 2017-10-10, and
a date in the future is an error.

- The snapshot shows CRAN as Package Manager copied it on that day. Package
  Manager can be some days behind CRAN, thus a release that CRAN published a
  short time before the date can be absent.
- `--exclude-newer <DATE>` on `uvr lock` sets the date without editing
  `uvr.toml`. The date is kept in `uvr.lock`: later `uvr add`, `uvr remove`,
  `uvr lock -P` and `uvr update <pkg>` runs resolve at the same date, until
  `uvr.toml` names a date or `uvr lock --upgrade` resolves against today's
  CRAN. To share the date with collaborators, write it in `uvr.toml`. When
  `uvr.toml` names a date, `uvr sync --frozen` fails if `uvr.lock` was
  resolved at another one.
- With `--resolution lowest`, releases that are older than the snapshot's
  release download from the CRAN archive, where their MD5 checksum applies.
- Bioconductor packages, `[[sources]]` repositories, and git dependencies have
  no dated snapshot. uvr shows one warning that names them, and resolves them
  from their current state.
- `UVR_REPOS` has no effect on the date: lock time does not read it, and at
  sync time a mirror supplies only a binary of the exact locked version.

## Overrides and constraints

```toml
[override-dependencies]
rlang = "1.0.6"       # use this version, whatever a package requires

[constraint-dependencies]
cli = "<3.6.6"        # applies only if a dependency pulls in cli
```

An override is an exact version, in R's form (`"1.6-5"` is correct). It
replaces every requirement on that package, including the requirement in
`[dependencies]`. Use it when a package requires a version that you cannot
use. `uvr lock -v` shows the version that each override selects and each
requirement that it ignores:

```
DEBUG override rlang = "1.0.6" selects rlang 1.0.6
DEBUG override rlang = "1.0.6" ignores lifecycle 1.0.5's requirement rlang (>=1.1.0)
```

R also checks the versions of imports when it loads a package, so a package
can fail to load with an overridden dependency.

A constraint is a version range that a package must also satisfy. It does
not add the package to the project: a constraint on a package that nothing
pulls in has no effect. If no version satisfies both the constraint and the
requirements, the lock fails and shows the combined range.

Both tables work with all resolution strategies, and an override can select
an old CRAN release (uvr gets it as described above). They apply to CRAN,
Bioconductor, and custom-repository packages. A Bioconductor release has one
version of each package, thus an override there can only select that
version. An override on a git
dependency is an error: pin a git dependency with `rev`. A constraint on a git
dependency is checked like any other requirement.
