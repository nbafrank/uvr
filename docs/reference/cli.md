# Commands

| Command | Description |
|---------|-------------|
| `uvr init` | Create `uvr.toml` and `.uvr/library/` in the current directory |
| `uvr init <name>` | Create a `<name>/` directory and initialize the project inside it |
| `uvr init --here <name>` | Initialize in the current directory, with `<name>` as the project name |
| `uvr init --ide=positron` | Also write `.vscode/settings.json` for Positron |
| `uvr init --no-ide` | Skip IDE config even when an IDE is detected |
| `uvr init --bare` | Create `uvr.toml` + `.uvr/library/` + `.gitignore` (use via `uvr run`) |
| `uvr add <pkg...>` | Add packages, update manifest + lockfile, install |
| `uvr remove <pkg...>` | Remove packages from manifest and re-lock |
| `uvr sync` | Install all packages from the lockfile |
| `uvr sync -v` | Show the resolved install plan first — each package's source and whether it installs from binary or source |
| `uvr sync --frozen` | Like `sync`, but fail if the lockfile is stale (CI mode) |
| `uvr sync --no-binary` | Build everything from source, ignoring pre-built binaries |
| `uvr sync --no-companion` | Skip the uvr companion R package install |
| `uvr sync --unattended` | CI mode: skip IDE config, companion, and working-tree writes |
| `uvr sysdeps` | Report missing system dependencies without installing anything |
| `uvr sysdeps --all` | List every system dependency, installed or not |
| `uvr sync --prune-all` | Also remove packages that are not in `uvr.lock` and that uvr did not install (by default, `sync` keeps packages that `install.packages()` or other tools put into the project library) |
| `uvr update [pkg...]` | Upgrade packages to latest allowed versions |
| `uvr update --dry-run` | Show what would change without installing |
| `uvr lock` | Re-resolve all deps and update `uvr.lock` without installing |
| `uvr lock --upgrade` | Upgrade all packages to their latest allowed versions |
| `uvr lock --upgrade-package <pkg>` | Upgrade only `<pkg>` in `uvr.lock` (repeatable, short `-P`), holding every other package at its locked version; installs nothing |
| `uvr lock --resolution lowest` | Resolve to the oldest versions the constraints allow, to test declared floors (also on `add` and `update`; see [`[resolution]`](../concepts/resolution.md#resolution-strategy)) |
| `uvr lock --exclude-newer 2024-01-01` | Resolve CRAN packages as they were on a date (see [Resolve as of a date](../concepts/resolution.md#resolve-as-of-a-date)) |
| `uvr tree` | Show the dependency tree |
| `uvr tree --depth 1` | Show only direct dependencies |
| `uvr run [script.R]` | Run a script (or interactive R) with the project library active |
| `uvr run --with pkg` | Run with extra packages available (not added to manifest) |
| `uvr run script.R` | Run a standalone script from its inline `# /// script` dependency header — outside any project |
| `uvr add <pkg...> --script script.R` | Add packages to a script's inline header, creating it if needed (installs nothing) |
| `uvr remove <pkg...> --script script.R` | Remove packages from a script's inline header, dropping it once empty |
| `uvr activate` | Print how to activate the project in your shell (`source .uvr/activate`) |
| `uvr r install <ver>` | Download and install a specific R version to `~/.uvr/r-versions/` (override the location with `--install-dir`) |
| `uvr r install devel` | Install a rolling channel — `devel` or `next`, rebuilt continuously and marked `[unstable]` (not reproducible; don't pin one) |
| `uvr r list` | Show installed R versions |
| `uvr r list --all` | Show all available R versions (fetched from the portable build index) |
| `uvr r use <ver>` | Set R version constraint in `uvr.toml` |
| `uvr r pin <ver>` | Write exact version to `.r-version` |
| `uvr r dir` | Print the managed R install directory (`~/.uvr/r-versions/`, or `UVR_R_INSTALL_DIR`) |
| `uvr r find [constraint]` | Print the path to the newest R that satisfies the constraint; with no constraint, the R the project uses. Exits non-zero if none matches |
| `uvr export` | Export lockfile to renv.lock format |
| `uvr export -o renv.lock` | Export to a file |
| `uvr import` | Import packages from an renv.lock file |
| `uvr import --lock` | Import and immediately resolve + install |
| `uvr upgrade` | Update uvr itself to the latest GitHub release (alias: `uvr self-update`) |
| `uvr doctor` | Diagnose environment issues (R, build tools, project status) |
| `uvr completions <shell>` | Generate shell completions (bash, zsh, fish, powershell) |
| `uvr cache clean` | Remove all cached package downloads |
| `uvr cache clean --package <name>` | Remove cache entries for specific packages (repeatable, comma-separated) |
| `uvr cache clean --r-version <minor>` | Remove extracted-package entries built for an R minor version (e.g. `4.5`) |
| `uvr cache dir` | Print the download cache directory (`~/.uvr/cache/`, or `UVR_CACHE_DIR`) |
| `uvr cache size` | Print the total size of the download and extracted-package caches |
| `uvr cache prune` | Remove only unused entries: leftovers of interrupted installs, and extracted packages for R minor versions that uvr cannot find on this machine (load an R module first if uvr cannot see that R). `--dry-run` lists them; `--ci` also removes the raw downloads and keeps the extracted packages |
