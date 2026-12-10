# Migrating from renv

uvr reads and writes `renv.lock` files, so you can move an renv project to uvr or share a lockfile with renv users.

## Import an renv project

In the project directory:

```console
$ uvr import --lock
```

`uvr import` reads `./renv.lock` (or the file you name, also as `-i <FILE>`) and writes the packages to `uvr.toml`. With `--lock`, uvr also resolves them into `uvr.lock` and installs them. The project name defaults to the directory name; set another with `--name`.

uvr leaves the renv files in place and warns about them. To remove the `renv/` directory and the `source("renv/activate.R")` line in `.Rprofile` once the import succeeds, add `--clean-renv`:

```console
$ uvr import --lock --clean-renv
```

## Export to renv

To give renv users a lockfile:

```console
$ uvr export -o renv.lock
```

Without `-o`, the lockfile is printed to standard output.

See the [command reference](../reference/cli.md) for the other options.
