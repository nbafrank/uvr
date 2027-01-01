# Rationale

R has several package management tools — `renv`, `pak`, `rv`, `rig` — each solving a different slice of the problem. After 10+ years of R development, the workflow I kept wanting was the one `uv` brought to Python: **a single tool that handles the full lifecycle**, from installing R itself to adding packages to reproducible installs in CI, with no configuration sprawl.

Here is how existing tools compare and where the gaps are:

- **renv** — the de-facto standard for reproducibility. It snapshots an existing library into a lockfile, but it does not pin R versions ("renv tracks, but doesn't help with, the version of R used") and it works library-first: the lockfile records what your library already has rather than driving what gets installed. Install speed is a property of your mirror, not of renv — pointed at a binary repo like P3M it is fast (see [Benchmarks](benchmarks.md)).
- **pak** — fast parallel installs and good system dependency detection. It does have lockfiles (`pak::lockfile_create()` / `pak::lockfile_install()`, aimed at CI), but no R version management, and it is an installer rather than a project workflow — in practice paired with renv, not a replacement for it.
- **rv** — the closest prior art: Rust-based, declarative, fast, with P3M binaries, `rv run`, `rv sysdeps`, and `rv sync --locked` for CI. It selects among the R versions already installed on the machine — including ones `rig` put there — but does not install R itself, which is the gap `uvr` closes.
- **rig** — excellent R version manager. No package management or lockfile. Per its own FAQ it cannot install R without admin permissions.
- **pixi** — conda-based multi-language environment manager. Supports R via conda-forge, but packages come from conda-forge rather than CRAN/Bioconductor/P3M natively. Language-agnostic by design; not R-first.
- **rix** — Nix-based, with extreme reproducibility including system-level dependencies. Right tool if you need bit-for-bit reproducibility across machines. Requires Nix; a different philosophy than a fast pragmatic workflow.
- **ir** (`r-lib/ir`) — runs self-describing R scripts: packages, R version and an `exclude-newer` date go in the script's frontmatter. It also renders Quarto documents. Per its own README (October 2026), it needs `rig` to select R by version and it does not ask you to manage a project directory. The closest overlap is `uvr`'s standalone scripts, not its projects.
- **rpx** (`rrepo-org/rpx`) — Rust-based package manager that keeps dependencies in `DESCRIPTION` and locks them in `rpx.lock`. It reads version metadata from the rrepo repository API, which hosts a CRAN mirror, and also supports other repositories and Git sources. Per its own README (October 2026), R version management is planned and it uses the R on `PATH` for now.

`uvr` brings the slices that `renv`, `pak`, `rv` and `rig` solve into one tool, with a single config file (`uvr.toml`) and a single lockfile (`uvr.lock`). The design goals are:

1. **One tool, one config** — no juggling renv + rig + pak. `uvr.toml` declares both the R version and package dependencies.
2. **Lockfile-first** — `uvr.lock` is the source of truth. `uvr sync` is always reproducible and idempotent.
3. **Fast by default** — P3M pre-built binaries on macOS, Windows, and Linux; source fallback only when needed.
4. **R version management built in** — `uvr r install`, `uvr r use`, `uvr r pin` work the same way `uv python` does, because needing a separate tool for this is friction.
5. **CI-native** — `uvr sync --frozen` is a first-class command, not an afterthought.

If you are happy with renv + rig, that is a perfectly good setup. `uvr` is for people who want the `uv` experience in R.

## Feature matrix

|                                | uvr | renv | pak | rv  | rig | pixi |
|--------------------------------|-----|------|-----|-----|-----|------|
| Declarative manifest           | Y   | Y†   | Y†  | Y   | -   | Y    |
| Lockfile                       | Y   | Y    | Y   | Y   | -   | Y    |
| R version selection / pinning  | Y   | -    | -   | Y   | Y   | Y    |
| Installs R itself              | Y   | -    | -   | -   | Y   | Y    |
| Run scripts in isolated env    | Y   | Y    | -   | Y   | -   | Y    |
| CRAN packages                  | Y   | Y    | Y   | Y   | -   | Y*   |
| Bioconductor packages          | Y   | Y    | Y   | Y   | -   | Y*   |
| GitHub packages                | Y   | Y    | Y   | Y   | -   | -    |
| Pre-built binaries (P3M)       | Y   | -    | Y   | Y   | -   | -    |
| System dep detection (Linux)   | Y   | -    | Y   | Y‡  | -   | Y    |
| CI mode (fail on stale lock)   | Y   | Y    | -   | Y   | -   | Y    |
| No admin rights required       | Y   | Y    | Y   | Y   | -** | Y    |
| Standalone CLI (no R required) | Y   | -    | -   | Y   | Y   | Y    |
| Windows support                | Y   | Y    | Y   | Y   | Y   | Y    |

\* pixi installs R packages from conda-forge, not CRAN/Bioconductor directly.
\** Per rig's own FAQ, rig cannot install R without admin permissions.
† Via DESCRIPTION-based workflow, not a dedicated manifest format.
‡ Per `rv sysdeps`' own help, coverage is currently Ubuntu/Debian.
