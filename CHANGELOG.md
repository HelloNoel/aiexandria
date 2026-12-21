# Changelog

## 0.7.0 — 2026-12-21

- Adopt Pinakes revision 2026-12-21 (reported by `aiexandria --version`): the
  security requirements below on `token_env`, cleartext credentials, local
  repositories and Git metadata, plus the editorial clarifications for
  slugification and `ssh://` authentication.
- Security: a `token_env` inside a Pinakes index no longer selects which
  environment variable is sent to which host. It is honored only for a (host,
  variable) pair already authorized by a registry entry or an `auth.yaml` host
  mapping; otherwise the entry fails with `token_env ... is not authorized`.
  Previously a remotely fetched index could send any environment variable's
  value to a server it named.
- Security: refuse to send credentials over unencrypted `http://`, including
  after a redirect from `https://`. Loopback addresses are exempt. Allow a
  specific repository with its exact URL under `allow_http_credentials` in
  `auth.yaml`. Git's own credential helpers are also always reset for `http://`
  requests (including redirects and submodules, and for allowed repositories,
  which receive only AIexandria's configured credentials); `https://` is
  unaffected. Allowed URLs are matched structurally, so a URL containing
  percent-encoded characters (`my%20docs.git`) now matches Git's decoded
  request. Credentials from `~/.netrc` or an unscoped `http.extraHeader` are
  outside this protection. Anonymous reads over `http://` are unchanged.
- Security: an index may reference a `file://` repository only if it is a
  registered root or listed in `allow_local_repos` in `auth.yaml`; otherwise the
  entry fails with `local repository ... is not authorized`. Local submodules of
  a `file://` repository are checked the same way at every depth, before each is
  cloned. Local submodule URL forms that cannot be resolved reliably (`~/...`,
  bare relative paths, `x::y` remote helpers, drive letters, or paths containing
  `%`, `\`, `?` or `#`) are refused. Submodules of remote repositories can no
  longer use the file transport even when your Git configuration allows it.
- Security: refuse reads of Git metadata (`.git/...`) from cached checkouts,
  including through symlinks. Reject repository URLs that embed a password; use
  `token_env` or the `auth.yaml` host mapping instead.
- Fix the Git credential helper dropping an explicit `token_env` credential when
  the repository URL had a username, a percent-encoded path, or an explicit
  default port. Matching is now structural.
- Bound index traversal for every caller: merge and index chains deeper than 64
  levels, or more than 512 index loads in one walk, fail with a traversal-limit
  error. `read_url` repository lookup uses the same bounds.
- Refuse to run a command whose executable contains `{query}`.
- `cache prune` takes an exclusive partition lock that lives outside the
  partition directory. Readers and background jobs hold it shared (readers for
  the life of their lease), so a partition in use is skipped, and a reader that
  arrives during removal waits for it and then starts from an empty partition.
  Per-file locks are still honored for older versions that lack the partition
  lock.
- Fix updating a local (`file://`) repository whose `.gitmodules` is empty or
  contains only comments, as is left after removing the last submodule.
- Key cache partitions on the credential profile (host and variable name), not
  the token value, so rotating a token no longer re-downloads every repository.
  A different variable still gets its own partition.
- Add `aiexandria cache prune [--older-than 30d] [--dry-run] [--json]` to delete
  repositories unused for a while, skipping any in use. Use is tracked with a
  `last-used` marker refreshed at most hourly.
- Library users constructing `RepoCache` themselves should call
  `AuthConfig::grant_registry` with their registry. `AuthConfig` can no longer
  be built with a struct literal.

### Upgrade notes

- Cache partition keys changed, so each repository is downloaded once more under
  its new key. Old partitions are never used again and age out; run
  `aiexandria cache prune --dry-run` after a few weeks, or use a shorter
  `--older-than` to reclaim the space sooner.
- Registry or index URLs with an embedded password (`https://user:token@host/…`)
  are now rejected. Move the token to `token_env` or `auth.yaml`.
- Indexes that reference local `file://` repositories other than registered
  roots now need those URLs under `allow_local_repos`. Library users that never
  call `AuthConfig::grant_registry` are not restricted.
- A host mapped in `auth.yaml` whose repositories use `http://` URLs now fails
  with an error naming `allow_http_credentials`. Prefer switching the URL to
  `https://`.
- Indexes that use `token_env` on cross-repository `repo:` references for
  private repositories will fail until you add that host and variable to
  `auth.yaml` (`hosts: <host>: token_env: <VAR>`) or to a registry entry.

## 0.6.0 — 2026-11-30

- Make ranked document searches read-only. Remove periodic/background corpus
  indexing; stale or missing indexes and embeddings return explicit update hints
  instead of starting collection-wide work.
- Add the MCP `update_source` tool for bounded, resumable preparation of one
  browse or cached repository source. Reuse unchanged content and embeddings,
  preserve source authorization, and leave unrelated sources untouched.
- Include enabled ranked search and configured embeddings in `aiexandria update`
  by default. Add `--no-semantic` for repository-only updates; retain
  `--semantic` as an explicit configuration requirement. `--cached-only` no
  longer needs it.

### Upgrade notes

- Restart MCP clients to load the new `update_source` tool. When ranked search
  returns `update_required`, follow its scoped update hint if current coverage
  is needed, then repeat the search. Repeating search alone no longer builds
  document indexes or embeddings. Global results can retain usable hits while
  warning about excluded stale or missing sources.
- Existing search caches are reused. Prepare a collection with
  `aiexandria update --wait --timeout 30m`; add `--all` to include uncached
  repositories. Use the same registry, cache and search configuration as MCP.
- Scheduled updates now include configured indexing and embedding work. Add
  `--no-semantic` to retain repository-only behavior. Query embeddings and
  discovery metadata embeddings still use the configured provider as needed;
  this change removes automatic document indexing.
- Registries, Pinakes indexes, custom commands and search configuration remain
  compatible. No embedding provider or model is installed automatically.

## 0.5.0 — 2026-11-24

- Prefer ranked natural-language search: omitted mode selects auto (hybrid with
  a configured provider, otherwise keyword), and omitting a source selects
  global cached search. Preserve explicit custom-command routes and legacy deep
  search. Discovery recommends ranked alternatives and exposes repository routes
  before their content is cached.
- Make semantic and hybrid searches strict by default. Provider failures return
  MCP tool errors with actionable diagnostics; incomplete embeddings return
  preparing. Explicit `fallback: keyword` returns degraded keyword results with
  a warning. Text and structured responses share the same contract.
- Add optional local `embedding.startup` configuration and `embedding start`,
  `status` and `stop` commands. Cross-process admission and lifetime locks
  prevent duplicate models, reuse healthy external providers, and avoid
  signalling stale PIDs. Managed providers outlive individual clients and have
  bounded logs.
- Support native Windows provider startup and crash cleanup. Allow for delayed
  connection refusals, prevent supervisors from retaining client output pipes,
  and preserve model warmup time while the CLI checks and starts the provider.
- Add semantic/hybrid source discovery over separately cached metadata vectors.
  Default auto prefers hybrid with a configured provider; keyword is an opt-out.
  Reuse unchanged vectors across clients and refreshes, share preparation with
  cross-process locks, preserve cursor rankings, and expose strict failures or
  explicit keyword fallback in both MCP response formats.
- Add `update --discovery --wait` to prepare source metadata without indexing
  document bodies or acquiring content-only repositories.
- Preserve document/vector caches when startup or discovery defaults change.
  Listing and keyword search/discovery do not start a model; successful provider
  recovery can clear cached connection failures immediately.

### Upgrade notes

- Clients relying on metadata substring search should use `list_docs`, or
  `deep: true` for legacy substring/document search. Ranked requests require an
  enabled `search.yaml`; explicit custom commands still work without it.
- Clients relying on automatic hybrid fallback must request `fallback: keyword`
  and handle `status: degraded`. Check MCP `isError` for provider failures and
  respect retry guidance for `preparing` responses.
- Startup commands are optional and read only from local search configuration.
  Install the provider and model separately; no model downloads are automatic.
- Discovery now uses embeddings when a provider is configured and can start its
  configured local provider. Set `discovery.default_mode: keyword` in
  `search.yaml`, or request `mode: keyword`, to retain lexical discovery.
  Discovery mode describes metadata ranking; it does not change source command
  syntax or imply document evidence.

## 0.4.0 — 2026-11-05

- Include document, listing, and legacy search output in structured MCP
  responses so clients receive content alongside status metadata. Preserve error
  messages in structured failures.
- Accept Git version strings with Apple and Windows vendor labels while
  retaining the Git 2.43.7 minimum.
- Convert canonical Windows cache paths for Git when cloning repositories.
- Keep cache line endings independent of the caller's Git configuration.

- Recognize `.markdown` files, including uppercase extensions, in automatic
  search indexing and generated indexes.

- Adopt Pinakes revision 2026-11-02: omitted `repo.submodules` now defaults to
  `false` in indexes and registries. Preserve explicit options in old cache
  records. Remote generation now requires `--submodules` to initialize nested
  repositories.

- Continue indexing available sources after a repository acquisition fails, and
  identify the affected source in update errors.

- Add `update --all` to prepare uncached sources across configured indexes or a
  selected subtree, optionally with `--semantic`; ordinary updates retain their
  existing scope.

- Add global ranked search across indexed cached documentation, with
  index/source filters, deduplicated passages, per-hit source routes, explicit
  coverage and bounded work.

- Add opt-in ranked passage search over cached documentation: SQLite keyword
  search, local embedding providers, semantic and hybrid modes, bounded results
  and revision-bound reads.
- Discover generated cached repository sources and index available documentation
  in the background or with update --semantic [--cached-only]; preserve custom
  commands and legacy searches.

- Use the Git CLI (2.43.7 or newer) for repository access; support SHA-1 and
  SHA-256 branches, tags, and commit pins.
- Resolve commit pins as object IDs, reject non-commit objects, and retain
  resolved pins during forced updates and selective hydration. See the
  [Pinakes changelog](https://github.com/HelloNoel/pinakes/blob/main/CHANGELOG.md)
  for format compatibility.
- Keep cached searches and reads available while refreshes run in the
  background. Return normal preparing responses for cold acquisitions and
  snapshot tokens for consistent follow-up reads.
- Add aiexandria update with shared process locks, bounded acquisition
  concurrency, interactive priority, and manual/scheduled prewarming.
- Fetch and materialize explicit document paths selectively. Preserve full
  command/submodule checkouts and run commands in independent copies.

### Upgrade notes

- Add explicit `submodules: true` to indexes and registries that rely on nested
  documentation before upgrading. Producers targeting older consumers should
  continue to emit an explicit boolean.

- Install Git 2.43.7 or newer and make it available to the MCP process, or
  select it with --git / AIEXANDRIA_GIT. Release binaries now use the Git CLI
  instead of libgit2.
- Existing registries and custom-command query languages are preserved. Ranked
  search requires an enabled search.yaml; no model or embedding service is
  installed automatically.
- The cache layout changes. Frequently used sources can be prepared with
  aiexandria update; older caches remain available for rollback.
- Global ranked search covers indexed cached documentation only. Missing
  metadata, pending embeddings and work limits are reported explicitly.

## 0.3.0 — 2026-10-29

- Add global metadata discovery with bounded results and explicit coverage
  status.
- Bound search preparation with a refresh deadline and retryable pending status.
- Provide a 20-topic public starter collection and release-specific help when no
  registry is configured.
- Preserve explicit and existing registry precedence; report invalid
  configurations.
- Rewrite user guides and move CI, releases, and Pages to GitHub.
- Preserve and re-sign converted SHA-1 history for GitHub compatibility.

Existing custom registries are unchanged. SHA-256 repositories remain
unsupported.

## 0.2.0 — 2026-10-27

### Added

- Read files directly from supported repository web URLs with the MCP read_url
  tool.
- Page document and file reads with offset and limit.
- Enable SSH Git transport support.
- Provide a Linux ARM64 release binary alongside macOS ARM64/Intel, Linux
  x86-64, and Windows x86-64.

### Fixed

- Prevent search queries from being interpreted as ripgrep options.
- Preserve command restrictions and refresh settings across merges and nested
  indexes.
- Detect index cycles across lazy navigation and mixed index/merge paths.
- Separate repository caches by exact Git reference and checkout options;
  publish clones only after successful initialization.
- Resolve historical and abbreviated commit pins, and verify cached pinned
  checkouts.
- Avoid libgit2's unsafe cleanup path when a submodule clone fails; handle
  relative local submodule URLs correctly.
- Report missing configured credentials instead of silently falling back.
- Keep command deadlines active while collecting output, manage descendant
  processes, and bound stdout/stderr without splitting UTF-8 characters.
- Prevent index generation through symlinks and generate unique entry IDs.
- Align runtime validation with the Pinakes specification and schemas.
- Generate a valid Windows file URL in the repository-discovery test fixture.

### Upgrade notes

- Repository caches now use a versioned layout. The first access clones
  repositories again; old cache directories are retained.
- Validation rejects malformed indexes and registries, including unknown fields,
  explicit nulls, empty required values, conflicting Git refs, and invalid
  command settings. Existing files that relied on permissive parsing may need
  updates.
- Command allow patterns match expanded arguments joined with single spaces, as
  specified by Pinakes. Patterns that expected shell quoting may need updates.
- Command policies control execution but do not provide OS isolation. Register
  command-bearing indexes only when you trust their authors and updates, or
  supply your own OS sandbox.
- Windows builds were exercised under Wine; native Windows verification is still
  outstanding. SHA-256 Git repositories remain unsupported.
