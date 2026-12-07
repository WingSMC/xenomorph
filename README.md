# Xenomorph (eXtensible ENtity & Object MOdel Relation PHrocessor)

## What is this?

Xenomorph aims to be a universal schema descriptor. It is a front end for
plugins. Plugins generate validators, serializers, ORMs, and other code for
data shapes and relations, independent of language or framework.

## Language Documentation

- [Examples](docs/EXAMPLES.md)
- [Grammar](docs/GRAMMAR.md)

## Plugin Documentation

- [Plugin API, ownership, and reload](docs/PLUGINS.md)
- [Java generator](plugins/java/README.md)
- [Pydantic generator](plugins/pydantic/README.md)

## Config (`xenomorph.toml`)

Xenomorph discovers `xenomorph.toml` from the current directory upward. A
reusable schema project can mark its local config as abstract:

```toml
# /shared-schemas/xenomorph.toml
#:schema ./.xenomorph/xenomorph.schema.json

abstract = true

[formatter]
indent_kind = "space"
indent_width = 4
line_ending = "lf"

[debug]
loglevel = "info"
# tokens = true
# ast = true
# plugins = true
```

`abstract = true` makes discovery continue upward.

```toml
# consuming-repository/xenomorph.toml from ui project
#:schema ./shared-schemas/.xenomorph/xenomorph.schema.json

extends = "./reusable-project/xenomorph.toml"

[parser]
entry = "reusable-project/ui"

[plugins]
path = "./node_modules"
plugins = ["xenomorph_typescript"]
```

Tables merge recursively from the extended config into the consuming config.
The consuming config replaces colliding scalar and array values. It keeps
non-colliding keys and subkeys. Explicit relative paths used at runtime resolve
from the authoritative consuming config's directory. `xeno schema` writes
`.xenomorph/xenomorph.schema.json` beside the deepest extended config. If the
authoritative config does not extend another file, `xeno schema` writes the
file beside that config instead.

If `plugins.path` is omitted or empty, plugin libraries are loaded from the same
folder as the host executable (`xeno` or `xenomorph_lsp`). A non-empty relative
path overrides this location relative to the workspace root; an absolute path
is used as-is. Set `path = "."` to load plugins from the workspace root.

The host reports unknown annotations in the selected plugin visibility scope
as warnings. A TypeScript-only view can therefore tolerate Java-only
annotations such as `@java::Data`. Unknown types remain errors.

Use `xeno config --inspect` to print the deeply merged TOML configuration to
standard output. The output omits the consumed `abstract` and `extends` keys.

## Parser

`xeno` parses the configured workspace. For editor and tooling integrations,
`xeno inspect` reads standalone Xenomorph source from standard input. It emits
structured JSON containing the lexer token stream, syntax AST, and parser
diagnostics. Standalone inspection does not resolve imports or run workspace
semantic analysis.

`xeno graph` prints the configured workspace's module graph in a readable
`importer -> imported` format. Use `xeno graph --json` for the versioned JSON
representation consumed by editor and other tooling integrations.

## Docker

The CLI image runs `xeno` directly. Mount your workspace at `/workspace` with
its `xenomorph.toml` files, sources, and imported schemas. Generated files
written in the mount appear on the host. These commands work in Bash and
PowerShell.

```sh
docker run --rm ghcr.io/wingsmc/xenomorph:0.3.0 --version
docker run --rm --mount "type=bind,source=${PWD},target=/workspace" ghcr.io/wingsmc/xenomorph:0.3.0 generate
```

Set `--workdir /workspace/<subdirectory>` before the image name to run from a
subdirectory. For stdin commands such as `inspect`, use `docker run --rm -i`.
To bundle a project into its own image, use the CLI image as the base and
`COPY` the workspace into `/workspace`.
On Linux, add `--user "$(id -u):$(id -g)"` to create generated files as your
host user and let Git use a workspace owned by that user.

Both images include the Java, JSON Schema, Pydantic, and TypeScript plugins
in `/bin`. Omit `plugins.path` or set it to `/bin` to use them.
From the repository root, build and load both images with npm.

```sh
npm run build:docker
npm run build:docker -- --set "*.args.NAME=value"
```

The script tags `xeno` and `xenomorph-lsp` with the workspace version and
exports the Linux binaries to `target/docker-linux`. It forwards
`HTTP_PROXY`, `HTTPS_PROXY`, and `NO_PROXY` from the environment as build
arguments. Use proxy URLs reachable from the builder VM.

## LSP

The VS Code extension can launch `xenomorph_lsp` when the executable is
available on `PATH`. `xenomorph_lsp` communicates over standard input/output.
It provides:

- Rust-derived semantic tokens for context-aware syntax highlighting
- Diagnostics
- Completion
- Hover
- Document and selection formatting.
- Navigation
- Rename support

Configuration changes reload the workspace and plugins in process.
The VS Code **Reload Plugins** command reloads rebuilt libraries without restarting the LSP.
The host releases generator-only libraries after it copies their semantic metadata.

To run the language server in Docker, set `xenomorph.lsp.host` to `docker` in
VS Code User Settings and reload the window. The extension uses the
`ghcr.io/wingsmc/xenomorph-lsp` image tagged for its own version. Set
`xenomorph.lsp.dockerImage` to use another image, such as a local
`xenomorph-lsp:0.3.0`. The VS Code extension host uses Docker's active context.
The extension mounts the first workspace folder at `/workspace` read-only and
translates file URIs for files in that folder. Open a folder that includes any
extended configs and imported schemas needed by the project.

## Development

- Install [Rust through rustup](https://rust-lang.org/tools/install/). The workspace selects the pinned nightly toolchain in `rust-toolchain.toml`, including rustfmt and Clippy.
Nightly does not yet provide a stable native Rust ABI. Plugins must use the C ABI for compatibility.
- Install [Node.js](https://nodejs.org/en/download) (Recommended 24.11)

- Run `npm run install:once` or install these manually:
    - Install [pnpm](https://pnpm.io/). It is nicer than npm
    - Install [@antfu/ni](https://github.com/antfu-collective/ni) to make `npm run` scripts work

- Run `nr install:deps` to install some dependencies
- Run `nr build` to compile and build all sub-projects and extensions.

## Versions and CI

Run `pnpm run update-versions 1.2.3` from the workspace to set all `package.json`
and Cargo package versions, including the test fixture, and synchronize local
package entries in Cargo lockfiles. Dependency versions are preserved. The
script requires Node.js and accepts a SemVer version without a `v` prefix.
Use `pnpm run check-versions 1.2.3` to validate versions without changing files.

Testing and linting run on pull requests (opened, updated, reopened, or marked
ready for review), branch pushes, and manual workflow dispatches. Testing
includes the Rust workspace and plugin ABI/lifecycle tests on Windows and Linux,
plus the workspace script and VS Code extension tests. To run macOS tests,
manually dispatch Testing with **Include macOS tests** enabled (off by default).
Linting checks Rust formatting, Clippy warnings, and extension TypeScript types.

To build release artifacts, commit the updated manifests and lockfile, then
push an exact version tag such as `1.2.3`. The build workflow rejects tags that
do not match every package version. Successful builds upload these artifacts
to the workflow run:

- A `.tar.gz` for each of Windows x64 and Linux x64 containing
  `xeno`, `xenomorph_lsp`, and the Java, JSON Schema, Pydantic, and TypeScript plugin
  libraries (`.dll` or `.so`). Archives preserve executable permissions.
- The platform-independent `xenomorph-<version>.vsix` VS Code extension.

The Linux archive comes from the same Docker build as the two Linux x64
images. The workflow publishes versioned CLI and LSP images to GHCR as
`ghcr.io/wingsmc/xenomorph` and `ghcr.io/wingsmc/xenomorph-lsp`.

macOS jobs run only after a manual trigger. To build macOS ARM64 programs and
plugins, dispatch **Build macOS release artifacts (manual)** with an existing
release tag. It validates the tagged package versions on Linux before starting
the macOS runner and uploads the macOS `.tar.gz` to that workflow run.
