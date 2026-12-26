# npm platform packages (U13, R21/KD1)

`@oh-my-ticket/<platform>-<arch>` packages are the DSH adapter's INTERNAL
fallback channel for `omt-daemon`: they carry the same binaries as the GitHub
Release archives, laid out for `require.resolve('@oh-my-ticket/<triple>/bin/omt-daemon')`
(see `packages/client-ts/src/daemon-resolve.ts`, KTD7 precedence level 4).
They are NOT a primary product channel — brew tap and install.sh are (KD1).

## Directory ↔ triple map

| directory      | Rust target triple            | os      | cpu    |
| -------------- | ----------------------------- | ------- | ------ |
| darwin-arm64   | aarch64-apple-darwin          | darwin  | arm64  |
| darwin-x64     | x86_64-apple-darwin           | darwin  | x64    |
| linux-arm64    | aarch64-unknown-linux-gnu     | linux   | arm64  |
| linux-x64      | x86_64-unknown-linux-gnu      | linux   | x64    |

## Fill contract (release.yml job `npm-platform-packages`)

On a stable release tag, the workflow uses the `darwin-arm64` template.

1. Download `release-binaries-<tag>` and verify `SHA256SUMS`.
2. Extract `omt-aarch64-apple-darwin-<tag>.tar.gz`.
3. Copy both executables from the archive into the platform package.

   ```
   npm/platform-packages/darwin-arm64/
   ├── package.json   (template)
   ├── bin/
   │   ├── omt-daemon
   │   └── omt
   ```

4. Set the package version from the tag with `npm version`.
   The template version stays `0.0.0-semantically-released` in Git.
5. Pack once with lifecycle scripts disabled. Compare both packed executables
   byte for byte with the originals.
6. Use npm trusted publishing from `rqwj/oh-my-ticket` and `release.yml`.
   Configure both npm packages for direct publishing from this workflow.
   The plugin job follows verification of the platform package. A rerun
   accepts an existing package only when its version and integrity match.

## Template invariants

- `name` MUST equal `@oh-my-ticket/<directory name>` (the resolver derives it
  from `process.platform`/`process.arch`).
- `os`/`cpu` arrays MUST match the triple table above — they gate installation
  on foreign platforms at npm-install time.
- `bin` MUST map both `omt-daemon` and `omt` to `bin/<name>`; the resolver only
  consumes `bin/omt-daemon`, but both binaries ship so `npx omt doctor` works.
- NO `exports` field: deep-file resolution
  (`@oh-my-ticket/<dir>/bin/omt-daemon`) must stay reachable.
- The release job currently fills only `darwin-arm64`. Other directories
  are templates. Extend the archive matrix and the workflow together.

The published `dsh-oh-my-ticket` manifest declares
`@oh-my-ticket/darwin-arm64` as an optional dependency. The platform
package is published first. A workspace-only pnpm override excludes it
from source installations so a new version can build with a frozen
lockfile before it is published. The override does not enter the npm
tarball. Check the packed manifest and run `node scripts/pack-smoke.mjs`
before publishing.
