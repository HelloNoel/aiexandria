# AIexandria v0.6.0

Ranked searches now use the existing document index without starting background
indexing. Prepare one source with the new MCP `update_source` tool, or run
`aiexandria update` to prepare the collection, including configured embeddings.

## Highlights

- **Explicit document indexing:** starting MCP, reading documents and running
  ranked searches no longer start collection-wide document indexing. Searches
  report stale or missing coverage with actionable update hints.
- **Scoped MCP updates:** `update_source` prepares one browse or cached
  repository source using its `source_id` or `index` and `path`. It leaves child
  and sibling sources untouched and never executes custom commands. Calls are
  bounded and resumable; completed embeddings are reused.
- **Complete CLI updates:** `aiexandria update` now includes enabled keyword
  indexing and configured document embeddings by default. Use `--no-semantic`
  for repository-only updates, or `--cached-only` to index cached content
  without Git work. `--semantic` remains available to require an enabled search
  config.
- **Reuse unchanged work:** unchanged, fully indexed sources avoid index
  rewrites and document embedding requests. Search still validates source
  membership and revisions, excludes obsolete content, and preserves usable
  global hits with coverage warnings where possible.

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
| macOS (Apple Silicon) | aiexandria-v0.6.0-aarch64-apple-darwin.tar.gz      |
| macOS (Intel)         | aiexandria-v0.6.0-x86_64-apple-darwin.tar.gz       |
| Linux (ARM64)         | aiexandria-v0.6.0-aarch64-unknown-linux-gnu.tar.gz |
| Linux (x86-64)        | aiexandria-v0.6.0-x86_64-unknown-linux-gnu.tar.gz  |
| Windows (x86-64)      | aiexandria-v0.6.0-x86_64-pc-windows-gnu.zip        |

Verify the archive against `SHA256SUMS` before extracting it. See the
[installation guide](https://hellonoel.github.io/aiexandria/installation.html)
for platform-specific instructions and MCP client setup.

## Upgrade from v0.5.0

Restart every MCP client after replacing the binary so it sees `update_source`
and the updated search guidance. Existing registries, Pinakes indexes, search
configuration and custom-command query languages remain compatible. Existing
document and vector caches are reused.

- **Handle update hints:** when ranked search reports `update_required`, call
  `update_source` with the returned arguments if current coverage is needed,
  then repeat the search. Repeat the update call if it returns `preparing`.
  Repeating search alone does not repair missing indexes or embeddings. Global
  search can return usable hits with warnings about other stale or missing
  sources.
- **Prepare collections explicitly:** run
  `aiexandria update --wait --timeout 30m` using the same registry, cache and
  search configuration as MCP. Add `--all` to include uncached repositories;
  ordinary updates retain their existing repository scope. Ranked search still
  requires an enabled `search.yaml`.
- **Review scheduled commands:** updates now include configured indexing and
  embedding work. Add `--no-semantic` if a scheduled command should only refresh
  repositories. `--cached-only` requires enabled search but no longer requires
  `--semantic`; it cannot be combined with `--force`, `--all` or
  `--no-semantic`.
- **Provider use continues for retrieval:** semantic/hybrid searches still embed
  their queries, and discovery still prepares its separate metadata embeddings
  as needed. These operations can start a configured local provider. No provider
  or model is installed automatically.

For setup and troubleshooting, see
[repository updates](https://hellonoel.github.io/aiexandria/updating.html),
[ranked search](https://hellonoel.github.io/aiexandria/semantic-search.html) and
[source discovery](https://hellonoel.github.io/aiexandria/source-discovery.html).
