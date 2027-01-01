# Running scripts

A script can declare its own dependencies in a header comment and run
anywhere — no project, no `uvr.toml`, no lockfile:

```r
# /// script
# dependencies = [
#   "jsonlite",
#   "praise",
# ]
# ///

cat(praise::praise(), "\n")
```

```console
$ cd /anywhere && uvr run analysis.R
> Installing 2 package(s): 2 binary
v Installed 2 package(s) in 1.75s
You are epic!
```

Each entry takes the same specs as `uvr add`, so a shared script can pin
what it needs:

```r
# /// script
# dependencies = [
#   "ggplot2>=3.4",                        # version constraint (or ggplot2@>=3.4)
#   "DESeq2 (bioc)",                       # Bioconductor — the header's --bioc
#   "rladies/praise@v1.0.0",               # GitHub, optional @ref
#   "forgejo::codeberg.org/owner/pkg",     # Forgejo
#   "gitlab::gitlab.com/group/pkg@main",   # GitLab
# ]
# ///
```

You can keep the header up to date from the command line, as with
`uv add --script`:

```console
$ uvr add jsonlite 'ggplot2>=3.4' --script analysis.R
$ uvr add DESeq2 --bioc --script analysis.R
$ uvr remove ggplot2 --script analysis.R
```

`uvr add --script` creates the header if the file has none (after the shebang
line, if there is one). It replaces the spec of a package that is already
listed, adds new entries in the spellings shown above, and keeps a sorted list
sorted. Only the `dependencies` lines change: other keys, comments, line
endings and the rest of the file stay as they are. `uvr remove --script`
deletes the header when nothing is left in it. Neither command reads or writes
`uvr.toml` or `uvr.lock`, and neither installs anything: the next `uvr run`
builds the environment. `--bioc` applies as usual; the project-only flags
(`--dev`, `--source`, `--no-lock`, `--no-install` and the install options)
are refused.

The dependencies install into a cached environment keyed by the R version
and the full specs, so the second run of that script — or any other script
wanting the same packages — starts immediately, while two headers that differ
only by a version or ref get separate environments. Nothing is written next
to the script.

The header is the R analogue of Python's [PEP 723](https://peps.python.org/pep-0723/)
inline script metadata, which `uv run` uses. It must start at column zero and
may follow a shebang or banner comment. A malformed or duplicated header, or
an entry `uvr add` would refuse, is an error naming the file and the problem,
never silently ignored.

Scripts run isolated from any project you happen to be standing in: the
project library, its `.r-version` pin, and its `.Rprofile` are all bypassed,
so a script behaves the same wherever it is invoked from.

A header can also say which R the script needs:

```r
# /// script
# r = "~4.4"
# dependencies = ["jsonlite"]
# ///
```

`r` takes the same constraint grammar as `r_version` in `uvr.toml`. uvr runs
the script with the newest installed R that satisfies it. If none does, uvr
installs the newest matching R that is published for your platform (the same
download as `uvr r install`, with its progress on stderr) and continues. As in
`uvr.toml`, a bare version is a pin: `r = "4.4"` means any 4.4.x and
`r = "4.4.3"` means that release. Write `>=4.4` (or `^4.4`) to accept newer
minors. `uvr run --r-version <constraint>` overrides the header, and never
installs anything.

To stop uvr from downloading R, for example on a locked-down machine, set
`UVR_R_DOWNLOADS=never` (the default is `auto`). A script whose `r` no
installed R satisfies then fails with an error that names the constraint.

A script can also carry a shebang and run as a plain executable:

```r
#!/usr/bin/env -S uvr run
# /// script
# dependencies = ["praise"]
# ///

cat(praise::praise(), "\n")
```

```console
$ chmod +x hooray
$ ./hooray
You are wondrous!
```

The `-S` flag needs GNU coreutils 8.30+ on Linux; macOS and the BSDs have
supported it for years. Windows has no shebang mechanism, so the line is
inert there and the script runs as `uvr run hooray`.
