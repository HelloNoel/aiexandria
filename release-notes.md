# AIexandria v0.7.0

A security release. Credentials are now sent only where you authorized them,
local repositories can be reached only if you listed them, and a new
`aiexandria cache prune` command reclaims disk space. Several changes affect
existing setups; read the upgrade notes below.

## Highlights

- **`token_env` is a request, not a grant:** an environment variable named by a
  Pinakes index is sent only to a host that your registry entry or `auth.yaml`
  host mapping pairs with that variable. Otherwise the entry fails with a clear
  error before any network access. Previously a remotely fetched index could
  send any variable's value to a server it named.
- **No credentials over plain `http://`:** AIexandria and Git's own credential
  helpers are blocked for `http://`, including after redirects and in
  submodules. Loopback is exempt. Allow one repository by exact URL under
  `allow_http_credentials` in `auth.yaml`.
- **Local repositories need your permission:** an index may reference a
  `file://` repository, including local submodules at every depth, only if it is
  a registered root or listed under `allow_local_repos`. Remote repositories can
  no longer reach local ones through the file transport, whatever your Git
  configuration says.
- **Git metadata is not readable:** `.git/...` paths are refused, including
  through symlinks. Repository URLs with an embedded password are rejected.
- **Bounded index traversal and safer commands:** merge and index chains deeper
  than 64 levels, or more than 512 index loads in one walk, fail with a
  traversal-limit error. A command whose executable contains `{query}` is
  refused.
- **Reclaim disk space:**
  `aiexandria cache prune [--older-than 30d] [--dry-run] [--json]` removes
  repositories unused for a while and skips any in use. It is manual; nothing is
  deleted automatically.
- **Pinakes revision 2026-12-21:** `aiexandria --version` reports the new draft
  revision. Slug derivation, `ssh://` authentication and the security rules
  above are specified in the
  [Pinakes changelog](https://github.com/HelloNoel/pinakes/blob/main/CHANGELOG.md).
- **Fixes:** the Git credential helper no longer drops an explicit `token_env`
  credential for URLs with a username, an encoded path or an explicit default
  port, and updating a local repository with an empty `.gitmodules` works.

## Install

On Apple Silicon macOS or Linux with Homebrew:

```sh
brew install HelloNoel/tap/aiexandria
```

To upgrade an existing Homebrew installation:

```sh
brew update
brew upgrade HelloNoel/tap/aiexandria
```

Homebrew installs Git as a dependency. Ripgrep is optional; install it
separately for custom sources that invoke `rg`. For Intel Macs and Windows, use
a release archive. Intel Homebrew installations can build Git's dependencies
from source.

Manual installations require **Git 2.43.7 or newer** on the MCP client's PATH,
or selected with `--git` / `AIEXANDRIA_GIT`.

| Platform              | Asset                                              |
| --------------------- | -------------------------------------------------- |
| macOS (Apple Silicon) | aiexandria-v0.7.0-aarch64-apple-darwin.tar.gz      |
| macOS (Intel)         | aiexandria-v0.7.0-x86_64-apple-darwin.tar.gz       |
| Linux (ARM64)         | aiexandria-v0.7.0-aarch64-unknown-linux-gnu.tar.gz |
| Linux (x86-64)        | aiexandria-v0.7.0-x86_64-unknown-linux-gnu.tar.gz  |
| Windows (x86-64)      | aiexandria-v0.7.0-x86_64-pc-windows-gnu.zip        |

Verify the archive against `SHA256SUMS` before extracting it. See the
[installation guide](https://hellonoel.github.io/aiexandria/installation.html)
for platform-specific instructions and MCP client setup.

## Upgrade from v0.6.0

Restart every MCP client after replacing the binary. Existing registries and
search configuration keep working, with these changes:

- **Caches are downloaded again once.** Cache partitions are now keyed on the
  credential profile (host and variable name, never the token value), so each
  repository is fetched once more under its new key. Old partitions are never
  used again; after a few weeks run `aiexandria cache prune --dry-run`, then
  `aiexandria cache prune`, or use a shorter `--older-than`. Rotating a token no
  longer re-downloads anything.
- **Index-authored `token_env` needs authorization.** Add the host and variable
  to `auth.yaml` (`hosts: <host>: token_env: <VAR>`) or to a registry entry if a
  cross-repository `repo:` reference for a private repository relies on it.
- **Local `file://` references need listing.** Add repositories other than
  registered roots to `allow_local_repos` in `auth.yaml`.
- **`http://` with credentials now fails.** A host mapped in `auth.yaml` whose
  repositories use `http://` reports an error naming `allow_http_credentials`.
  Prefer `https://`. For an allowed repository only AIexandria's own credentials
  are sent, not those from Git's credential helpers. Credentials from `~/.netrc`
  or an unscoped `http.extraHeader` are outside this protection; scope them to
  the hosts that need them.
- **Embedded passwords are rejected.** Move `https://user:token@host/...` tokens
  to `token_env` or `auth.yaml`.
- **Keep Git patched.** Git 2.43.7 is the minimum compatible version, not a
  security guarantee. Use a currently supported Git release with your vendor's
  security updates.
- **Library users** constructing `RepoCache` themselves should call
  `AuthConfig::grant_registry` with their registry; `AuthConfig` can no longer
  be built with a struct literal.

For setup and troubleshooting, see the
[configuration guide](https://hellonoel.github.io/aiexandria/configuration.html)
and [repository updates](https://hellonoel.github.io/aiexandria/updating.html).
