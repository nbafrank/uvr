# System dependencies

On Linux, `uvr sync` automatically checks for missing system libraries and
prints the install command for your distro's package manager (`apt-get`,
`dnf`, `zypper`, or `apk`):

```
! Missing system dependencies for 2 package(s):
  textshaping requires: libharfbuzz-dev, libfribidi-dev
  ragg requires: libfreetype6-dev, libpng-dev

  Install with: sudo apt-get install -y libharfbuzz-dev libfribidi-dev libfreetype6-dev libpng-dev
```

To ask the question without syncing — writing a Dockerfile, adding a CI
setup step, or just checking before you commit to an install:

```sh
uvr sysdeps        # what is missing here; exits 1 when anything is
uvr sysdeps --all  # everything the project needs, installed or not; exits 0
```

`uvr sysdeps` reads `uvr.lock`, so run `uvr lock` first. Use `--all` when
building an image: the image has nothing installed yet, so "what is missing
on this host" is the wrong question.

Pass `--install-system-deps` (or set `UVR_INSTALL_SYSREQS=1`) and uvr runs
the commands itself, showing each one and where it came from before
anything executes as root. Requirements are resolved from the
[r-system-requirements](https://github.com/rstudio/r-system-requirements)
rules vendored into uvr, cross-checked against Posit's sysreqs API when
reachable. With the flag, packages already in the library are checked too,
so a fresh container that mounts an existing library gets the system
libraries those packages load.

A package project's own `SystemRequirements` are included too: set
`system_requirements` under `[project]` in `uvr.toml`, or let `uvr init` copy
it from DESCRIPTION. A project without `uvr.toml` reads it from DESCRIPTION.
