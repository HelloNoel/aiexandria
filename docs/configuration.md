# Configuration and troubleshooting

AIexandria v0.7.0 requires Git 2.43.7 or newer. Existing registries continue to
work; ranked search is configured separately and is optional.

## Registry selection

AIexandria uses the first applicable registry:

1. --registry PATH, or AIEXANDRIA_REGISTRY when the option is omitted.
2. $XDG_CONFIG_HOME/aiexandria/registry.yaml, otherwise
   ~/.config/aiexandria/registry.yaml.
3. The built-in public collection and help for the installed release.

A missing explicitly requested file, invalid existing file, or broken symlink is
an error. No configuration file is created automatically. Existing custom
registries are never silently combined with the built-in collection.

## Authentication

Public defaults need no token. For private HTTPS repositories, reference an
environment variable in a central auth file:

```yaml
hosts:
  github.com:
    token_env: TEAM_DOCS_TOKEN
    username: git
```

Save it as $XDG_CONFIG_HOME/aiexandria/auth.yaml or
~/.config/aiexandria/auth.yaml, or choose a file with --auth / AIEXANDRIA_AUTH.
Ensure the MCP client passes the variable to the server. Never commit tokens.

A `token_env` on a registry entry's `repo` overrides the host mapping for that
host. A `token_env` written inside a Pinakes index is only a request: it is used
only when the same host and variable are already paired in your registry or
`auth.yaml`. Otherwise that entry fails with an error naming the host and
variable, before any network access. Entries that do not use it still load,
except that a `merge` entry cannot be flattened without its target. This stops
an index from sending an environment variable to a server of its choosing.

Credentials are never sent over unencrypted `http://`, except to loopback
addresses. This covers Git's own credential helpers (keychain, credential
manager) as well as AIexandria's, and also redirects and submodules that use
`http://`; `https://` keeps using your helpers. To allow one repository, list
its exact URL in `auth.yaml`; an index cannot set this. For an allowed
repository, only AIexandria's own credentials (`token_env` or the `auth.yaml`
host mapping) are sent, never those from Git's helpers:

```yaml
allow_http_credentials:
  - http://git.internal.example/team/docs.git
```

This guarantee covers credentials from AIexandria's configuration and from Git's
credential helpers. It does not cover credentials you configure elsewhere for
Git or curl, such as `~/.netrc` entries or an `http.extraHeader` that is not
limited to specific hosts. Scope those to the hosts that need them.

An index can reference a `file://` repository on this machine only if it is a
`file://` root in your registry or its exact URL is listed in `auth.yaml`. This
stops a remote index from reading other local repositories, including their
history. The same check applies to local submodules of a `file://` repository,
at every nesting depth, before each is cloned:

```yaml
allow_local_repos:
  - file:///home/me/notes.git
```

Repository URLs must not embed a password (`https://user:token@host/...`); use
`token_env` or the host mapping instead. Document and file reads never expose a
checkout's Git metadata: any path with a `.git` component is refused, including
through a symlink, because it can hold remote URLs and configuration.

Git CLI handles repository access. SSH uses the identity selected by your SSH
configuration. HTTPS uses a repository's explicit token, then the central host
mapping, then normal Git credential helpers. Missing explicit credentials remain
errors even when content is cached. Prompts are disabled; scheduled jobs need
noninteractive credentials. AIexandria does not change global Git configuration.

## Cache and refresh

Choose a cache with --cache PATH or AIEXANDRIA_CACHE. Defaults:

| System  | Directory                                                             |
| ------- | --------------------------------------------------------------------- |
| Linux   | $XDG_CACHE_HOME/aiexandria/repos, otherwise ~/.cache/aiexandria/repos |
| macOS   | ~/Library/Caches/aiexandria/repos                                     |
| Windows | %LOCALAPPDATA%/aiexandria/repos                                       |

Repositories are cloned lazily. Discovery acquires repositories containing index
metadata, but not those referenced only by documents or commands. The first read
or deep search can still need a large clone.

Set refresh: 1h, 24h, or never on a registry entry. It overrides --refresh /
AIEXANDRIA_REFRESH, whose default is never. Public defaults refresh after 24h;
release help uses never. Commit pins are immutable. Refresh happens when next
needed after the interval, not by periodic background polling.

## Submodule documentation

Submodule downloads are disabled by default. If documentation lives in nested
Git repositories, enable them in the relevant index entry or registry root:

```yaml
repo:
  url: https://github.com/YOUR-TEAM/docs.git
  branch: main
  submodules: true
```

This initializes submodules recursively and can download additional
repositories. It also applies when preparing a custom-command source or running
`update --all`. Entries without their own `repo:` use their enclosing index's
repository settings.

When upgrading from an earlier default, add explicit `submodules: true` to
sources that rely on nested documentation. Explicit `false` remains useful when
sharing an index with older consumers. Existing caches keep their recorded
options; a reference whose effective setting changes uses a separate cache.

## Common problems

**Git reports a submodule without a URL:** the upstream repository contains a
gitlink that has no matching URL in `.gitmodules`. Fix that repository, or set
`submodules: false` in its Pinakes `repo:` blocks if the documentation you need
is stored in the parent repository. This excludes all submodule content for
those references; AIexandria does not silently skip required submodules. An
update reports the affected source as failed while still indexing other
available sources when time remains.

**`token_env ... is not authorized`:** an index named an environment variable
for a host that your registry entry or `auth.yaml` does not pair with it. If you
trust that index, add `hosts: <host>: token_env: <VAR>` to `auth.yaml`.

**`local repository ... is not authorized`:** an index references a `file://`
repository that is not a registry root. List its exact URL under
`allow_local_repos` in `auth.yaml`. Local submodule URLs written as `~/...`, a
bare relative path or `x::y` are always refused; use `file://`, an absolute path
or `./` and `../` forms.

**`refusing to send credentials ... over unencrypted http`:** switch the
repository to `https://`, or list its exact URL under `allow_http_credentials`
in `auth.yaml`.

**`index traversal limit reached`:** merge or index chains deeper than 64
levels, or more than 512 index loads in one walk, are refused. Flatten the chain
or split the collection.

**Server not found:** use an absolute executable path and check it with
--version. Restart the client after configuration changes or replacing the
executable.

**Discovery incomplete:** retry after catalog acquisition finishes. Check
reported failures before interpreting an empty response as absence of
documentation.

**Search returns update_required:** the existing index is missing content or
embeddings for the requested source. Call `update_source` using the returned
arguments if current coverage is needed, then repeat the search. Repeating
ranked search alone does not start indexing. For the whole collection, use
[aiexandria update](updating.md).

**Search returns preparing:** a provider is starting or an explicit acquisition
is still active. Follow the indicated action and retry delay a bounded number of
times. Reads and custom-command searches can use cached snapshots while due
refreshes run in the background. Ranked searches are read-only. refresh_wait_ms
accepts 1–30000 milliseconds (default 5000 for search); command execution has a
separate timeout.

Failed acquisitions return explicit tool errors. Cached content remains usable
after a refresh failure, with freshness metadata. Pending preparation is not an
empty search.

**Search finds nothing:** ranked search covers indexed cached documents. Check
coverage and prepare the intended source before changing the query. For legacy
substring search over listed current-level documents, use `deep: true`. Custom
commands can use other query languages; follow their descriptions.

**Embedding provider failed:** semantic and hybrid requests fail explicitly.
Check the reported diagnostics and `aiexandria embedding status`. With a startup
command configured, `aiexandria embedding start` starts or reuses the provider.
Request `fallback: keyword` only when degraded keyword results are acceptable.

**Git missing or too old:** install Git 2.43.7 or newer and make it available on
the MCP process's PATH, or set --git /absolute/path/to/git / AIEXANDRIA_GIT. A
GUI client's PATH may differ from your terminal's. 2.43.7 is the minimum
compatible version, not a security guarantee: use a currently supported Git
release with your vendor's security updates. AIexandria does not check Git
against known vulnerabilities.

**SHA-256 repository fails:** check that AIexandria reports v0.4.0 or newer and
that the MCP process uses Git 2.43.7 or newer. Use a full 64-character SHA-256
commit ID or an unambiguous hexadecimal prefix of at least seven characters.
SHA-1 IDs remain 40 characters, with the same minimum prefix length. A pin must
identify a commit in that repository; branches or tags with hexadecimal names do
not override it. Prefer full IDs when sharing indexes.

Set RUST_LOG=aiexandria=debug for diagnostic logs on stderr. Review logs for
private repository information before sharing them.

Explicit document and index paths use selective checkout and partial clone when
supported by the server. Required submodules and command searches receive
complete checkouts. Hooks and checkout filters, including Git LFS smudging, are
disabled; LFS pointers are not expanded. Commands run in temporary copies so
writes cannot corrupt shared snapshots.

The new cache layout preserves older caches for rollback. Current and previous
snapshots, active reads, and unexpired follow-up tokens are retained; older
unused generations are cleaned during publication. Do not edit cache checkouts
by hand. See [repository updates](updating.md) for prewarming and scheduling.

For ranked searches, also check `mode_used` and corpus coverage. A global search
only covers indexed cached documentation; use discovery and a scoped update to
prepare missing sources. See [semantic search](semantic-search.md) for provider
errors, fallback behavior and work limits.

## Optional ranked search

Use a separate search.yaml configuration for keyword, semantic and hybrid
passage retrieval. It is disabled unless explicitly enabled. See
[semantic search](semantic-search.md) for local providers, corpus filters,
limits and incremental updates. This configuration does not change the Pinakes
format.
