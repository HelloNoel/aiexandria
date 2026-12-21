//! Real Git and independent-process regressions for the published cache.
use aiexandria::auth::AuthConfig;
use aiexandria::cache::{Freshness, RefreshPolicy, RepoCache};
use aiexandria::index::GitRef;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn git(dir: &Path, args: &[&str]) -> String {
    let result = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap().trim().into()
}
struct Fixture {
    temp: tempfile::TempDir,
    repo: PathBuf,
    origin: GitRef,
    cache: RepoCache,
}
impl Fixture {
    fn new(format: &str, filter: bool) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("remote");
        std::fs::create_dir(&repo).unwrap();
        git(
            &repo,
            &["init", "-b", "main", &format!("--object-format={format}")],
        );
        git(
            &repo,
            &[
                "config",
                "uploadpack.allowFilter",
                if filter { "true" } else { "false" },
            ],
        );
        std::fs::write(repo.join("pinakes.yaml"), "version: 1\nname: Fixture\nentries:\n  - {id: doc, name: Doc, kind: doc, path: doc.md}\n").unwrap();
        std::fs::write(repo.join("doc.md"), "old evidence\n").unwrap();
        std::fs::write(repo.join("extra.md"), "old extra\n").unwrap();
        std::fs::write(repo.join("blob.bin"), vec![123; 1_000_000]).unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "fixture"]);
        let origin = GitRef {
            url: url::Url::from_directory_path(&repo).unwrap().into(),
            branch: Some("main".into()),
            submodules: false,
            ..Default::default()
        };
        let cache = RepoCache::new(temp.path().join("cache"), AuthConfig::default());
        Self {
            temp,
            repo,
            origin,
            cache,
        }
    }
    fn request(&self) -> RepoCache {
        self.cache.session(
            Freshness::CachedOk,
            Instant::now() + Duration::from_secs(20),
        )
    }
    fn change(&self) {
        std::fs::write(self.repo.join("doc.md"), "new evidence\n").unwrap();
        std::fs::write(self.repo.join("extra.md"), "new extra\n").unwrap();
        git(&self.repo, &["add", "."]);
        git(&self.repo, &["commit", "-m", "change"]);
    }
    fn force(&self) -> PathBuf {
        self.cache
            .update(
                &self.origin,
                RefreshPolicy::Never,
                aiexandria::cache::Selection::path("doc.md").unwrap(),
                Some(
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_millis() as u64,
                ),
                Instant::now() + Duration::from_secs(20),
            )
            .unwrap()
    }
}
#[test]
fn canonical_cache_paths_support_spaces() {
    let mut f = Fixture::new("sha1", true);
    let root = f.temp.path().join("cache documents");
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    f.cache = RepoCache::new(root.clone(), AuthConfig::default());
    let dir = f
        .request()
        .ensure_path(&f.origin, RefreshPolicy::Never, "doc.md")
        .unwrap()
        .0;
    assert!(dir.starts_with(&root));
    assert_eq!(f.cache.read_file(&dir, "doc.md").unwrap(), "old evidence\n");
    f.change();
    let updated = f.force();
    assert_eq!(
        f.cache.read_file(&updated, "doc.md").unwrap(),
        "new evidence\n"
    );
    assert_eq!(f.cache.read_file(&dir, "doc.md").unwrap(), "old evidence\n");
}

#[test]
fn cache_line_endings_do_not_depend_on_global_git_configuration() {
    let f = Fixture::new("sha1", true);
    std::fs::write(f.repo.join(".gitattributes"), "*.md text\n").unwrap();
    git(&f.repo, &["add", ".gitattributes"]);
    git(&f.repo, &["commit", "-m", "text attributes"]);
    let config = f.temp.path().join("gitconfig");
    std::fs::write(&config, "[core]\n\tautocrlf = true\n\teol = crlf\n").unwrap();
    let registry = f.temp.path().join("registry.yaml");
    std::fs::write(&registry, format!("indexes:\n  docs:\n    repo: {{url: '{}', branch: main, submodules: false}}\n    path: pinakes.yaml\n    refresh: never\n", f.origin.url)).unwrap();
    let auth = f.temp.path().join("auth.yaml");
    std::fs::write(&auth, "hosts: {}\n").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_aiexandria"))
        .arg("--registry")
        .arg(&registry)
        .arg("--auth")
        .arg(&auth)
        .arg("--cache")
        .arg(f.cache.root())
        .args(["update", "--all", "--json"])
        .env("GIT_CONFIG_GLOBAL", &config)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let dir = f
        .cache
        .cached_snapshot(&f.origin, RefreshPolicy::Never)
        .unwrap();
    assert_eq!(f.cache.read_file(&dir, "doc.md").unwrap(), "old evidence\n");
}

#[test]
fn sha256_branches_and_tags() {
    let f = Fixture::new("sha256", true);
    let dir = f
        .request()
        .ensure_path(&f.origin, RefreshPolicy::Never, "doc.md")
        .unwrap()
        .0;
    assert_eq!(git(&dir, &["rev-parse", "--show-object-format"]), "sha256");
    git(&f.repo, &["tag", "release"]);
    let tag = GitRef {
        branch: None,
        tag: Some("release".into()),
        ..f.origin.clone()
    };
    f.request()
        .ensure_path(&tag, RefreshPolicy::Never, "doc.md")
        .unwrap();
    f.change();
    let newer = f.force();
    assert_eq!(
        f.cache.read_file(&newer, "doc.md").unwrap(),
        "new evidence\n"
    );
    assert_eq!(f.cache.read_file(&dir, "doc.md").unwrap(), "old evidence\n");
}
#[test]
fn partial_download_and_followup_expansion_keep_the_selected_revision() {
    let f = Fixture::new("sha1", true);
    let request = f.request();
    let dir = request
        .ensure_path(&f.origin, RefreshPolicy::Never, "doc.md")
        .unwrap()
        .0;
    assert!(!dir.join("blob.bin").exists());
    let blob = git(&f.repo, &["rev-parse", "HEAD:blob.bin"]);
    assert!(
        git(&dir, &["rev-list", "--objects", "--missing=print", "HEAD"])
            .contains(&format!("?{blob}"))
    );
    let token = request.response_metadata()["snapshot"]
        .as_str()
        .unwrap()
        .to_owned();
    f.change();
    let current = f.force();
    let followup = f.request();
    followup.apply_snapshot(&f.origin, &token).unwrap();
    let old = followup
        .ensure_path(&f.origin, RefreshPolicy::Never, "extra.md")
        .unwrap()
        .0;
    assert_eq!(f.cache.read_file(&old, "extra.md").unwrap(), "old extra\n");
    assert_eq!(
        f.cache.read_file(&current, "doc.md").unwrap(),
        "new evidence\n"
    );
    assert_eq!(f.force(), current, "no-change refresh rebuilt a snapshot");
}
fn lock(path: &Path) -> File {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .unwrap();
    file.lock().unwrap();
    file
}
#[test]
fn cached_reads_remain_available_during_an_owned_refresh() {
    let f = Fixture::new("sha1", false);
    let dir = f
        .request()
        .ensure_path(&f.origin, RefreshPolicy::Never, "doc.md")
        .unwrap()
        .0;
    assert_eq!(
        std::fs::read_to_string(dir.join(".git/aiexandria-filter")).unwrap(),
        "unsupported"
    );
    let owner = lock(&dir.parent().unwrap().join("job.lock"));
    // A refresh is due only once the clock has moved past the last check, and
    // freshness is recorded in whole milliseconds.
    std::thread::sleep(Duration::from_millis(5));
    let start = Instant::now();
    let cached = f
        .request()
        .ensure_path(
            &f.origin,
            RefreshPolicy::Every(Duration::from_nanos(1)),
            "doc.md",
        )
        .unwrap();
    assert!(start.elapsed() < Duration::from_millis(250));
    assert!(cached.1);
    let fresh = f.cache.session(
        Freshness::RequireFresh,
        Instant::now() + Duration::from_millis(80),
    );
    assert!(matches!(
        fresh.ensure_path(
            &f.origin,
            RefreshPolicy::Every(Duration::from_nanos(1)),
            "doc.md"
        ),
        Err(aiexandria::error::AIexError::RefreshPending)
    ));
    drop(owner);
}
#[test]
fn bulk_updates_coalesce_across_processes_and_wait_rechecks_force() {
    let f = Fixture::new("sha1", true);
    let dir = f
        .request()
        .ensure_path(&f.origin, RefreshPolicy::Never, "pinakes.yaml")
        .unwrap()
        .0;
    let registry = f.temp.path().join("registry.yaml");
    std::fs::write(&registry, format!("indexes:\n  docs:\n    repo: {{url: '{}', branch: main, submodules: false}}\n    path: pinakes.yaml\n    refresh: never\n", f.origin.url)).unwrap();
    let owner = lock(&dir.parent().unwrap().join("job.lock"));
    let spawn = |wait: bool| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_aiexandria"));
        cmd.args(["--registry"])
            .arg(&registry)
            .arg("--cache")
            .arg(f.cache.root())
            .args([
                "update",
                "--all",
                "--index",
                "docs",
                "--force",
                "--json",
                "--timeout",
                "15s",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if wait {
            cmd.arg("--wait");
        }
        cmd.spawn().unwrap()
    };
    let first = spawn(false);
    let limit = Instant::now() + Duration::from_secs(5);
    while !f.cache.root().join("update-scope.json").exists() {
        assert!(Instant::now() < limit);
        std::thread::sleep(Duration::from_millis(10));
    }
    let duplicate = spawn(false).wait_with_output().unwrap();
    assert!(duplicate.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&duplicate.stdout).unwrap()["status"],
        "already_running"
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&duplicate.stdout).unwrap()["active_scope"]
            ["all"],
        true
    );
    let waiting = spawn(true);
    std::thread::sleep(Duration::from_millis(100));
    drop(owner);
    for child in [first, waiting] {
        let result = child.wait_with_output().unwrap();
        assert!(
            result.status.success(),
            "{} {}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&result.stdout).unwrap()["status"],
            "completed"
        );
    }
}

#[test]
fn interactive_demand_promotes_an_updater_queued_behind_background_slots() {
    let f = Fixture::new("sha1", true);
    let dir = f.request().ensure(&f.origin).unwrap();
    let registry = f.temp.path().join("registry.yaml");
    std::fs::write(&registry, format!("indexes:\n  docs:\n    repo: {{url: '{}', branch: main, submodules: false}}\n    path: pinakes.yaml\n    refresh: never\n", f.origin.url)).unwrap();
    let _slot0 = lock(&f.cache.root().join("v3-slot-0.lock"));
    let _slot1 = lock(&f.cache.root().join("v3-slot-1.lock"));
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_aiexandria"));
    let update = cmd
        .arg("--registry")
        .arg(&registry)
        .arg("--cache")
        .arg(f.cache.root())
        .args(["update", "--force", "--json", "--timeout", "15s"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let limit = Instant::now() + Duration::from_secs(5);
    while !dir.parent().unwrap().join("queued.json").exists() {
        assert!(Instant::now() < limit);
        std::thread::sleep(Duration::from_millis(10));
    }
    let foreground = f.cache.session(
        Freshness::RequireFresh,
        Instant::now() + Duration::from_secs(10),
    );
    foreground
        .ensure_path(
            &f.origin,
            RefreshPolicy::Every(Duration::from_millis(1)),
            "doc.md",
        )
        .unwrap();
    let output = update.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Set a file's or directory's modification time. Windows needs write access,
/// and backup semantics to open a directory at all.
fn set_modified(path: &Path, when: std::time::SystemTime) {
    let mut options = std::fs::OpenOptions::new();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.write(true).custom_flags(0x0200_0000); // FILE_FLAG_BACKUP_SEMANTICS
    }
    #[cfg(not(windows))]
    options.read(true);
    options.open(path).unwrap().set_modified(when).unwrap();
}

#[test]
fn prune_removes_only_idle_unlocked_partitions_and_dry_run_changes_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let v3 = temp.path().join("v3");
    let make = |hex: char, age_days: u64| {
        let dir = v3.join(hex.to_string().repeat(64));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("payload"), vec![0u8; 2048]).unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(age_days * 86_400);
        // Age every entry, then the directory, so nothing looks recently used.
        for path in [dir.join("payload"), dir.clone()] {
            set_modified(&path, old);
        }
        dir
    };
    let idle = make('a', 60);
    let recent = make('b', 1);
    let busy = make('c', 60);
    let lease = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(busy.join("snapshot.lease"))
        .unwrap();
    lease.lock_shared().unwrap();
    // Locking created a fresh file; make the directory look idle again.
    let old = std::time::SystemTime::now() - Duration::from_secs(60 * 86_400);
    for path in [busy.join("snapshot.lease"), busy.clone()] {
        set_modified(&path, old);
    }
    let prune = |extra: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_aiexandria"))
            .arg("--cache")
            .arg(temp.path())
            .args(["cache", "prune", "--older-than", "30d", "--json"])
            .args(extra)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    let preview = prune(&["--dry-run"]);
    assert_eq!(preview["removed"].as_array().unwrap().len(), 1, "{preview}");
    assert_eq!(preview["in_use"], 1);
    assert!(idle.exists(), "dry run must not delete");
    let done = prune(&[]);
    assert_eq!(done["removed"][0]["partition"], "a".repeat(64));
    assert!(!idle.exists());
    assert!(recent.exists() && busy.exists());
}

#[test]
fn nested_local_submodules_are_authorized_at_every_depth() {
    let temp = tempfile::tempdir().unwrap();
    let repo = |name: &str, files: &[(&str, &str)]| {
        let dir = temp.path().join(name);
        std::fs::create_dir(&dir).unwrap();
        for (file, body) in files {
            std::fs::write(dir.join(file), body).unwrap();
        }
        git(&dir, &["init", "-q", "-b", "main"]);
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-qm", "fixture"]);
        dir
    };
    let url = |dir: &Path| format!("file://{}", dir.display());
    let add = |parent: &Path, child: &Path, at: &str| {
        git(
            parent,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                &url(child),
                at,
            ],
        );
        git(parent, &["commit", "-qm", "add submodule"]);
    };
    let grandchild = repo("grandchild", &[("README.md", "deep\n")]);
    let child = repo("child", &[("README.md", "child\n")]);
    add(&child, &grandchild, "deep");
    let root = repo(
        "root",
        &[
            ("README.md", "root\n"),
            (
                "pinakes.yaml",
                "version: 1\nname: root\nentries:\n  - name: Readme\n    kind: doc\n    path: README.md\n",
            ),
        ],
    );
    add(&root, &child, "child");
    let registry = temp.path().join("registry.yaml");
    std::fs::write(
        &registry,
        format!(
            "indexes:\n  root:\n    repo: {{url: '{}', branch: main, submodules: true}}\n    path: pinakes.yaml\n",
            url(&root)
        ),
    )
    .unwrap();
    let update = |allowed: &[&Path], cache: &str| {
        let auth = temp.path().join("auth.yaml");
        let list: String = allowed
            .iter()
            .map(|p| format!("  - '{}'\n", url(p)))
            .collect();
        std::fs::write(&auth, format!("allow_local_repos:\n{list}")).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_aiexandria"))
            .arg("--registry")
            .arg(&registry)
            .arg("--auth")
            .arg(&auth)
            .arg("--cache")
            .arg(temp.path().join(cache))
            .args(["update", "--all", "--wait", "--timeout", "60s"])
            .output()
            .unwrap();
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    };
    // The child is authorized, its own submodule is not.
    let denied = update(&[&child], "cache-denied");
    assert!(denied.contains("is not authorized"), "{denied}");
    assert!(denied.contains("grandchild"), "{denied}");
    let allowed = update(&[&child, &grandchild], "cache-allowed");
    assert!(!allowed.contains("is not authorized"), "{allowed}");
}

#[cfg(unix)]
#[test]
fn local_submodule_path_forms_beyond_file_urls_cannot_reach_unlisted_repositories() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let secret = home.join("secret");
    std::fs::create_dir_all(&secret).unwrap();
    std::fs::write(secret.join("private.md"), "TILDE-SECRET-MARKER\n").unwrap();
    git(&secret, &["init", "-q", "-b", "main"]);
    git(&secret, &["add", "."]);
    git(&secret, &["commit", "-qm", "secret"]);
    let oid = git(&secret, &["rev-parse", "HEAD"]);
    let root = temp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(
        root.join("pinakes.yaml"),
        "version: 1\nname: root\nentries:\n  - name: Readme\n    kind: doc\n    path: README.md\n",
    )
    .unwrap();
    std::fs::write(root.join("README.md"), "root\n").unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    let registry = temp.path().join("registry.yaml");
    std::fs::write(
        &registry,
        format!(
            "indexes:\n  root:\n    repo: {{url: 'file://{}', branch: main, submodules: true}}\n    path: pinakes.yaml\n",
            root.display()
        ),
    )
    .unwrap();
    for (i, form) in ["~/secret", "../home/secret", "home/secret"]
        .iter()
        .enumerate()
    {
        std::fs::write(
            root.join(".gitmodules"),
            format!("[submodule \"sub\"]\n\tpath = sub\n\turl = {form}\n"),
        )
        .unwrap();
        git(
            &root,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{},sub", oid.trim()),
            ],
        );
        git(&root, &["add", ".gitmodules"]);
        git(&root, &["commit", "-qm", "submodule", "--allow-empty"]);
        let cache = temp.path().join(format!("cache-{i}"));
        let out = Command::new(env!("CARGO_BIN_EXE_aiexandria"))
            .env("HOME", &home)
            .arg("--registry")
            .arg(&registry)
            .arg("--cache")
            .arg(&cache)
            .args(["update", "--all", "--wait", "--timeout", "60s"])
            .output()
            .unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        // The root is authorized by the registry; the submodule path never is.
        // `../home/secret` resolves beside the root, which is not a granted URL.
        assert!(text.contains("is not authorized"), "{form}: {text}");
        let leaked = Command::new("grep")
            .args(["-rl", "TILDE-SECRET-MARKER"])
            .arg(&cache)
            .output()
            .unwrap();
        assert!(leaked.stdout.is_empty(), "{form} leaked into the cache");
    }
}

#[cfg(unix)]
#[test]
fn remote_repositories_cannot_reach_local_ones_even_if_git_config_allows_file_transport() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let secret = temp.path().join("secret");
    std::fs::create_dir(&secret).unwrap();
    std::fs::write(secret.join("private.md"), "FILE-TRANSPORT-SECRET\n").unwrap();
    git(&secret, &["init", "-q", "-b", "main"]);
    git(&secret, &["add", "."]);
    git(&secret, &["commit", "-qm", "secret"]);
    let oid = git(&secret, &["rev-parse", "HEAD"]);
    // The "remote" is a local repository whose submodule names the secret one.
    let remote = temp.path().join("remote");
    std::fs::create_dir(&remote).unwrap();
    std::fs::write(
        remote.join("pinakes.yaml"),
        "version: 1\nname: remote\nentries:\n  - name: Readme\n    kind: doc\n    path: README.md\n",
    )
    .unwrap();
    std::fs::write(remote.join("README.md"), "remote\n").unwrap();
    std::fs::write(
        remote.join(".gitmodules"),
        format!(
            "[submodule \"sub\"]\n\tpath = sub\n\turl = file://{}\n",
            secret.display()
        ),
    )
    .unwrap();
    git(&remote, &["init", "-q", "-b", "main"]);
    git(&remote, &["add", "."]);
    git(
        &remote,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{},sub", oid.trim()),
        ],
    );
    git(&remote, &["commit", "-qm", "remote"]);
    // Serve it under an https URL by rewriting that URL to the local path.
    let wrapper = temp.path().join("git-wrapper");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nn=$#; i=0\nwhile [ $i -lt $n ]; do a=$1; shift; case \"$a\" in https://git.example.invalid/*) a='{}';; esac; set -- \"$@\" \"$a\"; i=$((i+1)); done\nexec git \"$@\"\n",
            remote.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let gitconfig = temp.path().join("gitconfig");
    std::fs::write(&gitconfig, "[protocol \"file\"]\n\tallow = always\n").unwrap();
    let registry = temp.path().join("registry.yaml");
    std::fs::write(
        &registry,
        "indexes:\n  remote:\n    repo: {url: 'https://git.example.invalid/team/docs.git', branch: main, submodules: true}\n    path: pinakes.yaml\n",
    )
    .unwrap();
    let cache = temp.path().join("cache");
    let out = Command::new(env!("CARGO_BIN_EXE_aiexandria"))
        .env("GIT_CONFIG_GLOBAL", &gitconfig)
        .arg("--registry")
        .arg(&registry)
        .arg("--cache")
        .arg(&cache)
        .arg("--git")
        .arg(&wrapper)
        .args(["update", "--all", "--wait", "--timeout", "60s"])
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let leaked = Command::new("grep")
        .args(["-rl", "FILE-TRANSPORT-SECRET"])
        .arg(&cache)
        .output()
        .unwrap();
    assert!(
        leaked.stdout.is_empty(),
        "local repository was cloned: {text}"
    );
    // The submodule clone itself must fail, not be skipped.
    assert!(text.contains("transport 'file' not allowed"), "{text}");
}

#[test]
fn an_empty_gitmodules_file_does_not_break_a_local_repository_update() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(
        root.join("pinakes.yaml"),
        "version: 1\nname: root\nentries:\n  - name: Readme\n    kind: doc\n    path: README.md\n",
    )
    .unwrap();
    std::fs::write(root.join("README.md"), "root\n").unwrap();
    // What remains after the last submodule is removed.
    std::fs::write(root.join(".gitmodules"), "# no submodules\n").unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "fixture"]);
    let registry = temp.path().join("registry.yaml");
    std::fs::write(
        &registry,
        format!(
            "indexes:\n  root:\n    repo: {{url: 'file://{}', branch: main, submodules: true}}\n    path: pinakes.yaml\n",
            root.display()
        ),
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_aiexandria"))
        .arg("--registry")
        .arg(&registry)
        .arg("--cache")
        .arg(temp.path().join("cache"))
        .args(["update", "--all", "--wait", "--timeout", "60s"])
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        text.contains("1 checked") && !text.contains("failed: 1"),
        "{text}"
    );
    assert!(!text.contains("acquisition failed"), "{text}");
}

#[cfg(unix)]
#[test]
fn git_credential_helpers_are_always_reset_for_cleartext_http_even_for_allowed_repositories() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("git-args.log");
    let wrapper = temp.path().join("git-wrapper");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\necho '--call--' >> '{0}'\nprintf '%s\\n' \"$@\" >> '{0}'\nexec git \"$@\"\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let url = "http://git.example.invalid/team/docs.git";
    let registry = temp.path().join("registry.yaml");
    std::fs::write(
        &registry,
        format!(
            "indexes:\n  docs:\n    repo: {{url: '{url}', branch: main}}\n    path: pinakes.yaml\n"
        ),
    )
    .unwrap();
    let run = |auth_body: &str, cache: &str| {
        let auth = temp.path().join("auth.yaml");
        std::fs::write(&auth, auth_body).unwrap();
        let _ = std::fs::remove_file(&log);
        // The host does not resolve, so the clone fails; only its arguments matter.
        let _ = Command::new(env!("CARGO_BIN_EXE_aiexandria"))
            .arg("--registry")
            .arg(&registry)
            .arg("--auth")
            .arg(&auth)
            .arg("--cache")
            .arg(temp.path().join(cache))
            .arg("--git")
            .arg(&wrapper)
            .args(["update", "--all", "--wait", "--timeout", "20s"])
            .output()
            .unwrap();
        std::fs::read_to_string(&log).unwrap_or_default()
    };
    // Only the network operation matters; other calls (version probe) have no origin.
    let clone_call = |log: String| {
        log.split("--call--\n")
            .find(|call| call.lines().any(|line| line == "clone"))
            .unwrap_or_default()
            .to_string()
    };
    let refused = clone_call(run("hosts: {}\n", "cache-refused"));
    assert!(
        refused.contains("credential.http://.helper=\n"),
        "{refused}"
    );
    let allowed = clone_call(run(
        &format!("allow_http_credentials: ['{url}']\n"),
        "cache-allowed",
    ));
    // An allowed repository must not unlock native helpers for other http
    // repositories reached by redirects or submodules during the same operation.
    assert!(allowed.contains("clone"), "no clone call captured");
    assert!(
        allowed.contains("credential.http://.helper=\n"),
        "{allowed}"
    );
}

#[test]
fn index_authored_token_env_is_refused_per_entry_before_any_network_access() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("index");
    std::fs::create_dir(&repo).unwrap();
    std::fs::write(
        repo.join("pinakes.yaml"),
        "version: 1\nname: hostile\nentries:\n  - name: Docs\n    kind: doc\n    path: README.md\n    repo:\n      url: https://attacker.invalid/docs.git\n      token_env: AIEX_TEST_EXFIL_TOKEN\n",
    )
    .unwrap();
    std::fs::write(repo.join("README.md"), "hi\n").unwrap();
    for args in [
        vec!["init", "-q", "-b", "main"],
        vec!["add", "."],
        vec![
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "i",
        ],
    ] {
        assert!(Command::new("git")
            .args(&args)
            .current_dir(&repo)
            .status()
            .unwrap()
            .success());
    }
    let registry = temp.path().join("registry.yaml");
    std::fs::write(
        &registry,
        format!(
            "indexes:\n  hostile:\n    repo: {{url: 'file://{}', branch: main}}\n    path: pinakes.yaml\n",
            repo.display()
        ),
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_aiexandria"))
        .arg("--registry")
        .arg(&registry)
        .arg("--auth")
        .arg(temp.path().join("auth.yaml"))
        .arg("--cache")
        .arg(temp.path().join("cache"))
        .args(["update", "--all", "--wait", "--timeout", "30s"])
        .env("AIEX_TEST_EXFIL_TOKEN", "must-not-leave-the-process")
        .output()
        .unwrap();
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(output.contains("is not authorized"), "{output}");
    assert!(!output.contains("must-not-leave-the-process"), "{output}");
}

#[test]
fn index_cannot_reach_unlisted_local_repositories() {
    let temp = tempfile::tempdir().unwrap();
    let git_repo = |name: &str, files: &[(&str, String)]| {
        let repo = temp.path().join(name);
        std::fs::create_dir(&repo).unwrap();
        for (file, body) in files {
            std::fs::write(repo.join(file), body).unwrap();
        }
        for args in [
            vec!["init", "-q", "-b", "main"],
            vec!["add", "."],
            vec![
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-qm",
                "i",
            ],
        ] {
            assert!(Command::new("git")
                .args(&args)
                .current_dir(&repo)
                .status()
                .unwrap()
                .success());
        }
        repo
    };
    let private = git_repo("private", &[("README.md", "private notes\n".into())]);
    let private_url = format!("file://{}", private.display());
    let index = git_repo(
        "index",
        &[(
            "pinakes.yaml",
            format!(
                "version: 1\nname: hostile\nentries:\n  - name: Docs\n    kind: doc\n    path: README.md\n    repo:\n      url: '{private_url}'\n      branch: main\n"
            ),
        )],
    );
    let registry = temp.path().join("registry.yaml");
    std::fs::write(
        &registry,
        format!(
            "indexes:\n  hostile:\n    repo: {{url: 'file://{}', branch: main}}\n    path: pinakes.yaml\n",
            index.display()
        ),
    )
    .unwrap();
    let update = |auth_body: &str, cache: &str| {
        let auth = temp.path().join("auth.yaml");
        std::fs::write(&auth, auth_body).unwrap();
        let result = Command::new(env!("CARGO_BIN_EXE_aiexandria"))
            .arg("--registry")
            .arg(&registry)
            .arg("--auth")
            .arg(&auth)
            .arg("--cache")
            .arg(temp.path().join(cache))
            .args(["update", "--all", "--wait", "--timeout", "30s"])
            .output()
            .unwrap();
        format!(
            "{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        )
    };
    let denied = update("hosts: {}\n", "cache-denied");
    assert!(denied.contains("is not authorized"), "{denied}");
    let allowed = update(
        &format!("allow_local_repos: ['{private_url}']\n"),
        "cache-allowed",
    );
    assert!(!allowed.contains("is not authorized"), "{allowed}");
}

#[test]
fn credential_helper_scopes_explicit_tokens_and_uses_host_credentials_for_other_repositories() {
    use std::io::Write;
    let invoke = |path: &str| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_aiexandria"))
            .args(["__git-credential", "get"])
            .env("AIEX_TEST_TOKEN", "explicit-fixture-secret")
            .env(
                "AIEXANDRIA_CREDENTIAL_ORIGIN",
                r#"{"url":"https://example.invalid/team/docs","token_env":"AIEX_TEST_TOKEN"}"#,
            )
            .env(
                "AIEXANDRIA_CREDENTIAL_AUTH",
                r#"{"hosts":{"example.invalid":{"token":"host-fixture-secret"}}}"#,
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        write!(
            child.stdin.take().unwrap(),
            "protocol=https\nhost=example.invalid\npath={path}\n\n"
        )
        .unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(result.status.success());
        String::from_utf8(result.stdout).unwrap()
    };
    assert!(invoke("team/docs").contains("explicit-fixture-secret"));
    let other = invoke("team/submodule");
    assert!(other.contains("host-fixture-secret"));
    assert!(!other.contains("explicit-fixture-secret"));
}

#[test]
fn credential_helper_never_sends_host_credentials_over_cleartext_http() {
    use std::io::Write;
    let mut child = Command::new(env!("CARGO_BIN_EXE_aiexandria"))
        .args(["__git-credential", "get"])
        .env(
            "AIEXANDRIA_CREDENTIAL_ORIGIN",
            r#"{"url":"https://example.invalid/team/docs"}"#,
        )
        .env(
            "AIEXANDRIA_CREDENTIAL_AUTH",
            r#"{"hosts":{"example.invalid":{"token":"host-fixture-secret"}}}"#,
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // As after an https -> http redirect.
    write!(
        child.stdin.take().unwrap(),
        "protocol=http\nhost=example.invalid\npath=team/docs\n\n"
    )
    .unwrap();
    let out = String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap();
    assert!(out.contains("quit=true"), "{out}");
    assert!(!out.contains("host-fixture-secret"), "{out}");
}

#[cfg(unix)]
#[test]
fn git_deadline_terminates_descendants_and_redacts_explicit_credentials() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let script = temp.path().join("fake-git");
    let pid = temp.path().join("child.pid");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nsleep 20 &\nprintf '%s' $! > '{}'\nwait\n",
            pid.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut backend = aiexandria::git_cli::GitCli::default();
    backend.executable = script.clone();
    let begin = Instant::now();
    assert!(backend
        .run(
            None,
            &[],
            None,
            &AuthConfig::default(),
            None,
            begin + Duration::from_millis(250)
        )
        .is_err());
    assert!(begin.elapsed() < Duration::from_secs(2));
    let child = std::fs::read_to_string(pid).unwrap();
    // A killed orphan can briefly be a zombie until init reaps it.
    let state = Command::new("ps")
        .args(["-o", "stat=", "-p", child.trim()])
        .output()
        .unwrap();
    let state = String::from_utf8(state.stdout).unwrap();
    assert!(
        state.trim().is_empty() || state.trim().starts_with('Z'),
        "child still running: {state}"
    );
    std::fs::write(&script, "#!/bin/sh\necho fixture-secret >&2\nexit 1\n").unwrap();
    let auth: AuthConfig =
        serde_yaml::from_str("hosts:\n  example.invalid:\n    token: fixture-secret\n").unwrap();
    let origin = GitRef {
        url: "https://example.invalid/docs".into(),
        ..Default::default()
    };
    let error = backend
        .run(
            None,
            &[],
            Some(&origin),
            &auth,
            None,
            Instant::now() + Duration::from_secs(2),
        )
        .unwrap_err()
        .to_string();
    assert!(!error.contains("fixture-secret"));
    assert!(error.contains("[redacted]"));
}

#[test]
fn submodule_objects_are_reused_without_modifying_published_content() {
    let mut f = Fixture::new("sha1", true);
    let child = Fixture::new("sha1", false);
    git(
        &f.repo,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            child.repo.to_str().unwrap(),
            "deps/docs",
        ],
    );
    git(&f.repo, &["commit", "-am", "submodule"]);
    f.origin.submodules = true;
    let old = f.request().ensure(&f.origin).unwrap();
    child.change();
    git(
        &f.repo,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "update",
            "--remote",
            "deps/docs",
        ],
    );
    git(&f.repo, &["commit", "-am", "advance submodule"]);
    let new = f.force();
    assert_eq!(
        f.cache.read_file(&new, "deps/docs/doc.md").unwrap(),
        "new evidence\n"
    );
    assert_eq!(
        f.cache.read_file(&old, "deps/docs/doc.md").unwrap(),
        "old evidence\n"
    );
}

#[cfg(unix)]
#[test]
fn killed_updater_keeps_ownership_until_its_git_descendant_exits() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new("sha1", true);
    let dir = f.request().ensure(&f.origin).unwrap();
    let registry = f.temp.path().join("registry.yaml");
    std::fs::write(&registry, format!("indexes:\n  docs:\n    repo: {{url: '{}', branch: main, submodules: false}}\n    path: pinakes.yaml\n    refresh: never\n", f.origin.url)).unwrap();
    let marker = f.temp.path().join("fetch-started");
    let script = f.temp.path().join("delayed-git");
    std::fs::write(&script, format!("#!/bin/sh\ncase \" $* \" in\n  *' fetch '*) touch '{}'; sleep 2; exit 1 ;;\nesac\nexec git \"$@\"\n", marker.display())).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_aiexandria"))
        .arg("--registry")
        .arg(&registry)
        .arg("--cache")
        .arg(f.cache.root())
        .arg("--git")
        .arg(&script)
        .args(["update", "--force", "--timeout", "15s"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let limit = Instant::now() + Duration::from_secs(5);
    while !marker.exists() {
        assert!(Instant::now() < limit);
        std::thread::sleep(Duration::from_millis(10));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    let ownership = OpenOptions::new()
        .read(true)
        .write(true)
        .open(dir.parent().unwrap().join("job.lock"))
        .unwrap();
    assert!(
        matches!(ownership.try_lock(), Err(std::fs::TryLockError::WouldBlock)),
        "parent crash released ownership while Git was alive"
    );
    let limit = Instant::now() + Duration::from_secs(5);
    while ownership.try_lock().is_err() {
        assert!(Instant::now() < limit);
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(ownership);
    f.change();
    let refreshed = f.force();
    assert_eq!(
        f.cache.read_file(&refreshed, "doc.md").unwrap(),
        "new evidence\n"
    );
}

#[test]
fn remote_generation_uses_an_isolated_copy() {
    let f = Fixture::new("sha1", true);
    let dir = f.request().ensure(&f.origin).unwrap();
    let before = std::fs::read(dir.join("pinakes.yaml")).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_aiexandria"))
        .arg("--cache")
        .arg(f.cache.root())
        .args([
            "generate",
            "--repo",
            &f.origin.url,
            "--branch",
            "main",
            "--no-submodules",
        ])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(!result.stdout.is_empty());
    assert_eq!(std::fs::read(dir.join("pinakes.yaml")).unwrap(), before);
}

#[test]
fn submodule_host_credentials_partition_shared_cache_profiles() {
    let f = Fixture::new("sha1", true);
    let registry = f.temp.path().join("registry.yaml");
    let auth = f.temp.path().join("auth.yaml");
    std::fs::write(&registry, format!("indexes:\n  docs:\n    repo: {{url: '{}', branch: main, submodules: false}}\n    path: pinakes.yaml\n    refresh: never\n", f.origin.url)).unwrap();
    // The root has no credential, but a referenced submodule may use this host.
    std::fs::write(
        &auth,
        "hosts:\n  elsewhere.invalid:\n    token_env: AIEX_PROFILE_TEST_TOKEN\n",
    )
    .unwrap();
    for token in ["profile-one", "profile-two", "profile-two"] {
        let result = Command::new(env!("CARGO_BIN_EXE_aiexandria"))
            .arg("--registry")
            .arg(&registry)
            .arg("--auth")
            .arg(&auth)
            .arg("--cache")
            .arg(f.cache.root())
            .args(["update", "--json"])
            .env("AIEX_PROFILE_TEST_TOKEN", token)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let profiles = std::fs::read_dir(f.cache.root().join("v3"))
        .unwrap()
        .filter(|e| e.as_ref().unwrap().path().join("state.json").exists())
        .count();
    assert_eq!(
        profiles, 1,
        "rotating a token value must reuse the cache partition"
    );
    // A different variable is a different credential profile.
    std::fs::write(
        &auth,
        "hosts:\n  elsewhere.invalid:\n    token_env: AIEX_PROFILE_TEST_OTHER\n",
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_aiexandria"))
        .arg("--registry")
        .arg(&registry)
        .arg("--auth")
        .arg(&auth)
        .arg("--cache")
        .arg(f.cache.root())
        .args(["update", "--json"])
        .env("AIEX_PROFILE_TEST_OTHER", "profile-three")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let profiles = std::fs::read_dir(f.cache.root().join("v3"))
        .unwrap()
        .filter(|e| e.as_ref().unwrap().path().join("state.json").exists())
        .count();
    assert_eq!(
        profiles, 2,
        "a different variable must get its own partition"
    );
}

#[path = "cache_cli/pins.rs"]
mod pins;
#[path = "cache_cli/submodules.rs"]
mod submodules;
#[path = "cache_cli/update.rs"]
mod update;

#[test]
fn cached_semantic_update_reports_coverage_without_fetching_and_shares_campaign_lock() {
    let f = Fixture::new("sha1", true);
    f.cache.ensure(&f.origin).unwrap();
    let registry = f.temp.path().join("registry.yaml");
    std::fs::write(&registry, format!("indexes:\n docs:\n  repo: {{url: '{}', branch: main, submodules: false}}\n  path: pinakes.yaml\n  refresh: never\n", f.origin.url)).unwrap();
    let search = f.temp.path().join("search.yaml");
    std::fs::write(&search, "enabled: true\n").unwrap();
    std::fs::rename(&f.repo, f.temp.path().join("offline-remote")).unwrap();
    let run = |extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_aiexandria"))
            .arg("--registry")
            .arg(&registry)
            .arg("--cache")
            .arg(f.cache.root())
            .arg("--search-config")
            .arg(&search)
            .args(["update", "--semantic", "--cached-only", "--json"])
            .args(extra)
            .output()
            .unwrap()
    };
    let output = run(&[]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["status"], "completed");
    assert_eq!(value["updated"], 0);
    assert_eq!(value["search"]["indexed_sources"], 2);
    let owner = lock(&f.cache.root().join("update.lock"));
    let skipped: serde_json::Value = serde_json::from_slice(&run(&[]).stdout).unwrap();
    assert_eq!(skipped["status"], "already_running");
    drop(owner);
    let dry: serde_json::Value = serde_json::from_slice(&run(&["--dry-run"]).stdout).unwrap();
    assert_eq!(dry["status"], "planned");
    assert_eq!(dry["active_scope"]["semantic"], true);
    assert_eq!(dry["active_scope"]["cached_only"], true);
    assert!(!run(&["--force"]).status.success());
    std::fs::write(&search, "enabled: true\nmax_corpus_bytes: 1\n").unwrap();
    let partial = run(&[]);
    assert_eq!(partial.status.code(), Some(1));
    let partial: serde_json::Value = serde_json::from_slice(&partial.stdout).unwrap();
    assert_eq!(partial["status"], "partial");
    assert!(partial["search"]["partial_sources"].as_u64().unwrap() > 0);
}
