# First steps

```sh
# Create a new project
mkdir my-project && cd my-project
uvr init --r-version ">=4.3.0"

# Add packages (CRAN, Bioconductor, GitHub)
uvr add ggplot2 dplyr
uvr add DESeq2 --bioc
uvr add tidymodels@>=1.0.0
uvr add user/repo@main
uvr add 'user/monorepo@main#subdirectory=packages/nestedPkg'
uvr add user/monorepo/packages/nestedPkg@main   # same as the line above
uvr add git::https://git.example.com/team/anyPkg.git@v1.0   # any git host
uvr add https://example.org/builds/mypkg_1.2.0.tar.gz
uvr add ../mypkg              # a package directory next to the project

# Install everything from the lockfile
uvr sync

# Run a script in the isolated environment
uvr run analysis.R -- --input data.csv

# See what you have
uvr tree
```

`uvr add` accepts a GitHub package directory in three forms:
`owner/repo[@ref]#subdirectory=subdir`, `owner/repo/subdir[@ref]` and
`owner/repo:subdir[@ref]`. The ref always goes last, so `owner/repo@feat/x` is
the branch `feat/x`, not a directory. GitHub package directories also propagate
through supported DESCRIPTION `Remotes:` entries, including
`owner/repo/subdir@ref` and `owner/repo:subdir@ref`. This traversal follows the source chain: only a
package already selected from a manifest Git or path source can introduce another
remote source; ordinary registry packages cannot inject remote URLs. Bound
aliases and subdirectory targets fail rather than falling back to a registry
or to the repository root.
