# Using uvr in CI

```yaml
# GitHub Actions example
- name: Install uvr
  run: |
    curl -fsSL https://github.com/nbafrank/uvr/releases/latest/download/uvr-x86_64-unknown-linux-gnu.tar.gz | tar xz
    sudo mv uvr /usr/local/bin/

- name: Install R
  run: uvr r install 4.4.2

- name: Install packages (frozen = fail if lockfile is stale)
  run: uvr sync --frozen

- name: Run tests
  run: uvr run tests/run_tests.R
```

A `--frozen` sync validates the lockfile before writing any project
scaffolding, so a stale lockfile fails without dirtying the checkout; add
`--unattended` to also skip the scaffolding writes on success.

## IDE integration and CI mode

By default `uvr init` / `uvr sync` write a `.Rprofile` block so any R session
started from the project root links `.uvr/library/`. IDE-specific config is
opt-in: uvr detects Positron (`POSITRON=1`) from its integrated terminal and
writes `.vscode/settings.json`. Override detection with `--ide=positron` or
`--no-ide`. `--ide` is the extension point for other editors, which can be
added once there is config worth writing.

For CI/automation, `--unattended` (or `UVR_UNATTENDED=1`) disables IDE config,
the companion R package, and every working-tree write (`.Rprofile`,
`.gitignore`, activation shims) in one switch — so a checked-out repository
stays byte-identical and the library is reached through `uvr run` or
`R_LIBS_USER`. `--no-companion` (`UVR_NO_COMPANION=1`) skips just the
companion. `uvr init --bare` is the persistent, interactive form of the same
minimal project: `uvr.toml`, `.uvr/library/`, and a protective `.gitignore`
only — reach it through `uvr run`.
