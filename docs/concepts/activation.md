# Shell activation

Prefer working in a plain R console over prefixing everything with `uvr run`?
Activate the project and a bare `R` or `Rscript` uses it:

```sh
source .uvr/activate      # bash, zsh, sh
source .uvr/activate.fish # fish
. .uvr/activate.ps1       # PowerShell

R                         # uses the project's R and .uvr/library/
deactivate                # restore your shell
```

If another tool already owns the name `deactivate` — a Python virtual
environment, for example — uvr leaves that function alone and says so when you
activate. Use `uvr_deactivate` there; it always works, whichever shell you use,
and it restores only what uvr changed.

`uvr init` writes these files (`uvr activate --write-shim` recreates them).
They contain **no paths**: each one asks uvr to recompute the environment as
it is sourced, so changing the project's R version with `uvr r use` or
`uvr r pin` never leaves a stale activation behind.

To show the project name in your prompt while activated — off by default:

```toml
# uvr.toml
[activate]
prompt = true
```

or per-shell, which overrides the manifest either way:

```sh
export UVR_ACTIVATE_PROMPT=1   # or 0 to opt out of a project that opts in
```

## The user's `.Renviron`

`uvr run` and a sourced activation both shadow `~/.Renviron`, so a
`~/.Renviron` that sets `R_LIBS_USER` cannot silently replace the project
library. That also hides everything else the file holds — API tokens,
`GITHUB_PAT`, proxy settings, locale. To read it again:

```sh
export UVR_USER_ENVIRON=1
```

The site-wide `Renviron.site` stays shadowed either way. With the opt-out on,
a `~/.Renviron` that sets `R_LIBS_USER` does override the project library —
that is the trade the switch makes. `R CMD INSTALL` has always read the user
file, so `uvr add` and `uvr sync` are unaffected by this setting.

## The user's `.Rprofile`

R reads only one user profile, and it takes `./.Rprofile` over
`~/.Rprofile`. Inside a uvr project that is uvr's own `.Rprofile`, so your
personal profile (prompt, options, helper functions) does not load. A
headered script and `R CMD INSTALL` (`uvr add`, `uvr sync`) skip both. To
load `~/.Rprofile` in all of these:

```sh
export UVR_USER_PROFILE=1
```

A script or an install then reads `R_PROFILE_USER` if you set it, else
`~/.Rprofile`, and never the project's `.Rprofile`. A session in the project
sources `~/.Rprofile` from uvr's block, before the block adds the project
library. uvr adds those lines to the block the first time `uvr init` or
`uvr sync` runs with the switch set, so run one of them once that way. A
project nobody opted in for keeps its `.Rprofile` unchanged, and a teammate
without the switch keeps the lines (they do nothing in a session without it).
For an IDE session that does not start from your shell, put
`UVR_USER_PROFILE=1` in `~/.Renviron` too. (`uvr` itself does not read
`~/.Renviron`, so headered scripts, `R CMD INSTALL`, and the opt-in
`uvr sync` still need `UVR_USER_PROFILE=1` in the shell, and `uvr run` /
`uvr activate` hide `~/.Renviron` unless `UVR_USER_ENVIRON=1` is also set.)

With the switch on, a `~/.Rprofile` that changes `.libPaths()` also changes
the library a headered script sees. That is the trade the switch makes.

Installs stay reproducible by default: without the switch, `R CMD INSTALL`
reads no user or project profile. With the switch, the profile runs in every
R session of the install, including the lazy-load and byte-compile sessions.
You can use this for a startup fix that a package build needs, for example a
libomp preload (#261). Put the fix in `~/.Rprofile`, or in its own file:

```sh
export UVR_USER_PROFILE=1
export R_PROFILE_USER=~/.config/R/install-fix.Rprofile
```

uvr makes a relative `R_PROFILE_USER` absolute against the directory where
you run uvr. Do not point it at the project's `.Rprofile`: that file is uvr's
block, and the install sessions run it from a temporary directory.

## Shell completions

Generate and install completions for your shell:

```sh
# Zsh
uvr completions zsh > ~/.zfunc/_uvr

# Bash
uvr completions bash > /etc/bash_completion.d/uvr

# Fish
uvr completions fish > ~/.config/fish/completions/uvr.fish

# PowerShell
uvr completions powershell > $HOME\Documents\PowerShell\Completions\uvr.ps1
```
